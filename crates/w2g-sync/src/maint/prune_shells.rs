//! Remove superseded Google Photos album shells that `state.sqlite3` no longer references.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;
use w2g_core::config_profiles::parse_csv_values;
use w2g_core::datetime::{format_album_shard_title, parse_album_shard_title};
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, ReadOnlyDb};
use w2g_gphotos::retry_mutation_rpc;
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::maint::error::{MaintError, split_non_auth_rpc};

/// Which recorded album a remote title belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellKind {
    Primary,
    Shard,
}

/// One Google Photos album whose title belongs to an album but whose id is not in `state.sqlite3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleAlbumShell {
    /// Logical album owning the title.
    pub album_name: String,
    /// Google Photos title: the album name or a year-shard title.
    pub title: String,
    pub album_id: String,
    pub kind: ShellKind,
    /// True when `state.sqlite3` records an id for this title (a proven mismatch); false when only
    /// the shard-title shape matches, which could also be a hand-made album.
    pub recorded: bool,
}

/// Outcome of [`prune_album_shells`] and [`prune_album_shells_with_client`].
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct PruneShellsSummary {
    /// Remote albums read from the Google Photos library.
    pub scanned: usize,
    /// Titles of remote albums that match a recorded id.
    pub kept: Vec<String>,
    /// Remote albums that match a title but not its recorded id.
    pub stale: Vec<StaleAlbumShell>,
    /// Stale albums actually deleted (empty on a preview run).
    pub removed: Vec<StaleAlbumShell>,
    /// Stale albums that were not deleted, as `title (id): reason`.
    pub failed: Vec<String>,
}

impl PruneShellsSummary {
    /// Return `true` when any stale album could not be deleted.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        !self.failed.is_empty()
    }
}

/// Titles `state.sqlite3` currently claims, for classifying remote album shells.
struct OwnedTitles {
    albums: HashSet<String>,
    recorded_ids: HashSet<String>,
    primary_ids: HashMap<String, String>,
    shard_ids: HashMap<String, String>,
}

/// Classification of one remote album against [`OwnedTitles`].
enum ShellVerdict<'a> {
    NotOurs,
    Keep,
    Stale {
        album_name: &'a str,
        kind: ShellKind,
        recorded: bool,
    },
}

impl OwnedTitles {
    /// Return the album owning `title` and the kind of shell the title names.
    fn owner<'a>(&self, title: &'a str) -> Option<(&'a str, ShellKind)> {
        if self.albums.contains(title) {
            return Some((title, ShellKind::Primary));
        }
        let (parent, _) = parse_album_shard_title(title)?;
        self.albums
            .contains(parent)
            .then_some((parent, ShellKind::Shard))
    }

    fn recorded_id(&self, title: &str, kind: ShellKind) -> Option<&String> {
        match kind {
            ShellKind::Primary => self.primary_ids.get(title),
            ShellKind::Shard => self.shard_ids.get(title),
        }
    }

    /// Decide whether one remote album is a recorded album, a stale shell, or neither.
    fn classify<'a>(&self, title: &'a str, album_id: &str) -> ShellVerdict<'a> {
        let album_id = album_id.trim();
        let Some((album_name, kind)) = self.owner(title) else {
            return ShellVerdict::NotOurs;
        };
        // One title can name an album and a shard of another album; a recorded id always wins.
        if self.recorded_ids.contains(album_id) {
            return ShellVerdict::Keep;
        }
        let recorded = self.recorded_id(title, kind);
        let keep = match (kind, recorded) {
            // Without a recorded id the main album cannot be judged, so it is kept.
            (ShellKind::Primary, None) => true,
            (_, Some(id)) if id.is_empty() => true,
            (_, Some(id)) => id == album_id,
            // A canonical shard title that the database no longer records is a leftover shell.
            (ShellKind::Shard, None) => false,
        };
        if keep {
            ShellVerdict::Keep
        } else {
            ShellVerdict::Stale {
                album_name,
                kind,
                recorded: recorded.is_some_and(|id| !id.is_empty()),
            }
        }
    }
}

fn owned_titles(db: &ReadOnlyDb, album_filters: &[String]) -> Result<OwnedTitles, MaintError> {
    let wanted = parse_csv_values(album_filters);
    if !album_filters.is_empty() && wanted.is_empty() {
        return Err(MaintError::InvalidInput(
            "--album must name at least one album.".to_owned(),
        ));
    }
    let configured = db.list_configured_albums()?;
    if !wanted.is_empty() {
        let missing: Vec<String> = wanted
            .iter()
            .filter(|w| !configured.iter().any(|a| a.name == **w))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(MaintError::InvalidInput(format!(
                "Unknown album(s): {}",
                missing.join(", ")
            )));
        }
    }

    let mut owned = OwnedTitles {
        albums: HashSet::new(),
        recorded_ids: HashSet::new(),
        primary_ids: HashMap::new(),
        shard_ids: HashMap::new(),
    };
    for album in configured {
        let selected = wanted.is_empty() || wanted.contains(&album.name);
        let primary = db
            .get_album_id(&album.name)?
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        if let Some(ref id) = primary {
            // Global safety net: an id recorded by any album is never deleted, even when the
            // album is outside the `--album` filter.
            owned.recorded_ids.insert(id.clone());
        }
        if selected && let Some(id) = primary {
            owned.primary_ids.insert(album.name.clone(), id);
        }
        for shard in db.get_album_shards(&album.name)? {
            let id = shard.album_id.trim().to_owned();
            if !id.is_empty() {
                owned.recorded_ids.insert(id.clone());
            }
            if selected {
                // Keep empty ids too: a recorded title with an unusable id must not be judged stale.
                let title = format_album_shard_title(&album.name, shard.start_year, shard.end_year);
                owned.shard_ids.insert(title, id);
            }
        }
        if selected {
            owned.albums.insert(album.name);
        }
    }
    Ok(owned)
}

/// Preview (`apply = false`) or delete superseded album shells using `GP_AUTH_DATA`.
pub fn prune_album_shells(
    gp_auth_data: &str,
    db_path: &Path,
    album_filters: &[String],
    apply: bool,
    stop_event: Option<&StopEvent>,
) -> Result<PruneShellsSummary, MaintError> {
    prune_album_shells_with_client(
        db_path,
        album_filters,
        apply,
        None,
        gp_auth_data,
        stop_event,
    )
}

/// [`prune_album_shells`] with an optional injected [`GPhotosClient`] (for tests).
pub fn prune_album_shells_with_client(
    db_path: &Path,
    album_filters: &[String],
    apply: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    stop_event: Option<&StopEvent>,
) -> Result<PruneShellsSummary, MaintError> {
    let db = DbAccess::open_existing(db_path, true)?;
    let owned = owned_titles(db.reader(), album_filters)?;

    let owned_client;
    let client = if let Some(c) = gp_client {
        c
    } else {
        owned_client = GPhotosClient::new(gp_auth_data, "", "", None)?;
        &owned_client
    };

    let remote = client.list_albums().map_err(MaintError::from_gphotos)?;
    let mut summary = PruneShellsSummary {
        scanned: remote.len(),
        ..PruneShellsSummary::default()
    };
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(remote.len());
    for item in remote {
        if !seen_ids.insert(item.album_id.clone()) {
            continue;
        }
        match owned.classify(&item.title, &item.album_id) {
            ShellVerdict::NotOurs => {}
            ShellVerdict::Keep => summary.kept.push(item.title),
            ShellVerdict::Stale {
                album_name,
                kind,
                recorded,
            } => {
                if db
                    .reader()
                    .conflicting_album_binding(&item.album_id, None)?
                    .is_some()
                {
                    summary.kept.push(item.title);
                } else {
                    summary.stale.push(StaleAlbumShell {
                        album_name: album_name.to_owned(),
                        title: item.title,
                        album_id: item.album_id,
                        kind,
                        recorded,
                    });
                }
            }
        }
    }

    if apply {
        let mut pending = summary.stale.clone().into_iter();
        while let Some(shell) = pending.next() {
            if stop_event.is_some_and(StopEvent::is_set) {
                let mut stopped = vec![shell];
                stopped.extend(pending);
                summary.failed.extend(
                    stopped
                        .into_iter()
                        .map(|s| format!("{} ({}): not removed after stop", s.title, s.album_id)),
                );
                break;
            }
            let label = format!(
                "Removing superseded collection '{}' ({})",
                shell.title, shell.album_id
            );
            match retry_mutation_rpc(&label, client.retry_sleeps_enabled(), stop_event, || {
                client.remove_collections(std::slice::from_ref(&shell.album_id))
            }) {
                Ok(()) => summary.removed.push(shell),
                Err(err) => match split_non_auth_rpc(err) {
                    Ok(err) => {
                        log_warn(
                            "maintenance.prune_shells",
                            Some("remove_shell_failed"),
                            &[
                                ("album", LogFieldValue::from(shell.album_name.as_str())),
                                ("album_id", LogFieldValue::from(shell.album_id.as_str())),
                                ("error", LogFieldValue::from(err.to_string())),
                            ],
                            &format!(
                                "Failed to delete superseded album '{}' ({}): {err}",
                                shell.title, shell.album_id
                            ),
                        );
                        summary
                            .failed
                            .push(format!("{} ({}): {err}", shell.title, shell.album_id));
                    }
                    Err(fatal) => {
                        let mut stopped = vec![shell];
                        stopped.extend(pending);
                        summary.failed.extend(
                            stopped
                                .into_iter()
                                .map(|s| format!("{} ({}): {fatal}", s.title, s.album_id)),
                        );
                        return Ok(summary);
                    }
                },
            }
        }
    }

    Ok(summary)
}
