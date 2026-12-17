//! Explicit creation, adoption, and replacement of a Google Photos album binding.

use std::collections::BTreeSet;
use std::path::Path;

use clap::Args;
use serde::Serialize;
use w2g_core::datetime::format_album_shard_title;
use w2g_db::{ReadOnlyDb, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::SyncError;

use super::OutputArgs;
use super::dispatch::CliIo;
use crate::error::AppError;

#[derive(Debug, Args)]
pub struct AlbumBindArgs {
    /// Configured local album name.
    #[arg(long)]
    pub name: String,
    /// Select one existing tracked shard rather than its primary album.
    #[arg(long)]
    pub shard_start: Option<i32>,
    /// Select this exact Google Photos album ID, regardless of its title.
    #[arg(long, value_name = "ALBUM_ID", conflicts_with = "create")]
    pub id: Option<String>,
    /// Propose creating an empty Google Photos album with the local destination title.
    #[arg(long)]
    pub create: bool,
    /// Permit changing an existing saved ID.
    #[arg(long)]
    pub replace: bool,
    /// Save the explicit binding or create and bind the empty album. Omit to preview.
    #[arg(long)]
    pub apply: bool,
    #[command(flatten)]
    pub output: OutputArgs,
}

struct BindingTarget {
    title: String,
    current: Option<String>,
    shard: Option<(i32, i32)>,
}

fn read_target(db_path: &Path, args: &AlbumBindArgs) -> Result<BindingTarget, AppError> {
    let db = ReadOnlyDb::open(db_path)?;
    if !db
        .list_configured_albums()?
        .iter()
        .any(|entry| entry.name == args.name)
    {
        return Err(AppError::InvalidInput(format!(
            "No configured album named {:?}. Add the local album before binding a destination.",
            args.name
        )));
    }
    if let Some(start) = args.shard_start {
        let shard = db
            .get_album_shards(&args.name)?
            .into_iter()
            .find(|shard| shard.start_year == start)
            .ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "No tracked shard starts in {start} for {:?}.",
                    args.name
                ))
            })?;
        return Ok(BindingTarget {
            title: format_album_shard_title(&args.name, start, shard.end_year),
            current: (!shard.album_id.is_empty()).then_some(shard.album_id),
            shard: Some((start, shard.end_year)),
        });
    }
    Ok(BindingTarget {
        title: args.name.clone(),
        current: db.get_album_id(&args.name)?,
        shard: None,
    })
}

fn verify_binding_available(
    db_path: &Path,
    args: &AlbumBindArgs,
    id: &str,
) -> Result<(), AppError> {
    let db = ReadOnlyDb::open(db_path)?;
    if let Some(owner) = db.conflicting_album_binding(id, Some((&args.name, args.shard_start)))? {
        return Err(AppError::InvalidInput(format!(
            "Google Photos album ID {id:?} is already bound to local destination {owner:?}. Choose a distinct ID."
        )));
    }
    Ok(())
}

#[derive(Serialize)]
struct BindingReport<'a> {
    ok: bool,
    dry_run: bool,
    album: &'a str,
    shard_start: Option<i32>,
    expected_title: &'a str,
    previous_id: Option<&'a str>,
    exact_title_ids: &'a BTreeSet<String>,
    selected_id: Option<&'a str>,
    create_requested: bool,
    created: bool,
    changed: bool,
}

pub(super) fn bind_album(
    db_path: &Path,
    args: &AlbumBindArgs,
    client: &GPhotosClient,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let target = read_target(db_path, args)?;
    let candidate_ids: BTreeSet<_> = if args.id.is_none() {
        client
            .list_albums()
            .map_err(SyncError::from_gphotos)?
            .into_iter()
            .filter(|album| album.title == target.title && !album.album_id.is_empty())
            .map(|album| album.album_id)
            .collect()
    } else {
        BTreeSet::new()
    };
    let selected = args.id.as_deref().map(str::trim);
    if selected == Some("") {
        return Err(AppError::InvalidInput(
            "A Google Photos album ID cannot be empty.".to_owned(),
        ));
    }
    if let Some(id) = selected {
        verify_binding_available(db_path, args, id)?;
        client
            .verify_album_destination(id)
            .map_err(SyncError::from_gphotos)?;
    }
    let replacing = target
        .current
        .as_deref()
        .is_some_and(|current| selected != Some(current));
    let mut created = None;
    let mut changed = false;
    if args.apply {
        if replacing && !args.replace {
            return Err(AppError::InvalidInput(
                "An existing destination is saved. Preview it and use --replace to change its ID."
                    .to_owned(),
            ));
        }
        if args.create {
            if !candidate_ids.is_empty() {
                return Err(AppError::InvalidInput(
                    "Google Photos already has an album with this title. Preview the IDs and explicitly choose one with --id; no duplicate was created.".to_owned()
                ));
            }
            let id = client
                .api
                .create_album(&target.title, &[])
                .map_err(SyncError::from_gphotos)?;
            if id.trim().is_empty() {
                return Err(AppError::InvalidInput(
                    "Google Photos did not return an album ID. Preview before retrying creation."
                        .to_owned(),
                ));
            }
            verify_binding_available(db_path, args, &id)?;
            client.verify_album_destination(&id).map_err(|err| AppError::InvalidInput(format!(
                "Google Photos returned newly created ID {id:?}, but it could not be verified ({err}). The local binding was not changed. Preview or bind that exact ID before attempting to create again."
            )))?;
            created = Some(id);
        }
        let id = created.as_deref().or(selected).ok_or_else(|| {
            AppError::InvalidInput("--apply requires either --id or --create.".to_owned())
        })?;
        if target.current.as_deref() != Some(id) {
            let db = SyncDatabase::open(db_path)?;
            if let Some((start, end)) = target.shard {
                db.albums
                    .upsert_album_shard(&args.name, start, end, id, false)?;
            } else {
                db.albums.set_album_id(&args.name, id)?;
            }
            changed = true;
        }
    }
    let report = BindingReport {
        ok: true,
        dry_run: !args.apply,
        album: &args.name,
        shard_start: args.shard_start,
        expected_title: &target.title,
        previous_id: target.current.as_deref(),
        exact_title_ids: &candidate_ids,
        selected_id: created.as_deref().or(selected),
        create_requested: args.create,
        created: created.is_some(),
        changed,
    };
    emit_binding_report(&report, io)
}

fn emit_binding_report(report: &BindingReport<'_>, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    if let Some(format) = io.format {
        format.write(io.out, report)?;
    } else {
        let action = if report.dry_run {
            "Preview"
        } else if report.changed {
            "Saved"
        } else {
            "Unchanged"
        };
        writeln!(
            io.out,
            "{action}: {:?} (Google Photos title {:?})",
            report.album, report.expected_title
        )?;
        writeln!(
            io.out,
            "Previously saved ID: {}",
            report.previous_id.unwrap_or("(unbound)")
        )?;
        if let Some(id) = report.selected_id {
            writeln!(io.out, "Selected ID: {id}")?;
        } else {
            for id in report.exact_title_ids {
                writeln!(io.out, "Exact-title candidate ID: {id}")?;
            }
            if report.create_requested {
                writeln!(io.out, "Create requested; preview makes no changes.")?;
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::OutputFormat;
    use std::sync::{Arc, Mutex};
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::client::RpcBackend;
    use w2g_gphotos::rpc::protocol::{
        AlbumItem, CommitItem, LibraryPage, ScottyTicket, UploadQuality,
    };

    #[derive(Default)]
    struct Remote {
        albums: Mutex<Vec<AlbumItem>>,
        creates: Mutex<Vec<String>>,
    }

    fn unexpected_rpc<T>() -> Result<T, RpcError> {
        Err(RpcError::Other(
            "Unexpected RPC during album binding test".to_owned(),
        ))
    }

    impl RpcBackend for Remote {
        fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
            unexpected_rpc()
        }
        fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
            unexpected_rpc()
        }
        fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
            unexpected_rpc()
        }
        fn commit_uploads(
            &self,
            _: &[CommitItem],
            _: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            unexpected_rpc()
        }
        fn create_album(
            &self,
            album_name: &str,
            media_keys: &[String],
        ) -> Result<String, RpcError> {
            if !media_keys.is_empty() {
                return unexpected_rpc();
            }
            self.creates.lock().unwrap().push(album_name.to_owned());
            let id = "created_id".to_owned();
            self.albums.lock().unwrap().push(album(album_name, &id));
            Ok(id)
        }
        fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
            unexpected_rpc()
        }
        fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage {
                albums: self.albums.lock().unwrap().clone(),
                ..LibraryPage::default()
            })
        }
        fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
            unexpected_rpc()
        }
        fn get_collection_page(&self, id: &str, _: &str) -> Result<serde_json::Value, RpcError> {
            if self
                .albums
                .lock()
                .unwrap()
                .iter()
                .any(|item| item.album_id == id)
            {
                Ok(serde_json::json!([null, []]))
            } else {
                Err(RpcError::Other("Album is not readable".to_owned()))
            }
        }
        fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
            unexpected_rpc()
        }
        fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
            unexpected_rpc()
        }
        fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
            unexpected_rpc()
        }
        fn move_remote_media_to_trash(&self, _: &[String]) -> Result<(), RpcError> {
            unexpected_rpc()
        }
    }

    fn album(title: &str, id: &str) -> AlbumItem {
        AlbumItem {
            album_id: id.to_owned(),
            title: title.to_owned(),
            cover_photo_id: None,
        }
    }

    fn request(
        db: &SyncDatabase,
        client: &GPhotosClient,
        args: &AlbumBindArgs,
    ) -> Result<serde_json::Value, AppError> {
        let mut out = Vec::new();
        bind_album(
            &db.db_path,
            args,
            client,
            &mut CliIo {
                format: Some(OutputFormat::Json),
                out: &mut out,
                err: &mut Vec::new(),
            },
        )?;
        Ok(serde_json::from_slice(&out)?)
    }

    #[test]
    fn rejects_ids_owned_by_any_other_primary_or_shard_in_preview_and_apply() {
        let dir = tempfile::tempdir().unwrap();
        let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
        for (name, uid) in [("Selected", "1000000001"), ("Other", "1000000002")] {
            db.albums
                .upsert_album_entry(None, AlbumEntry::new(name, vec![uid.to_owned()]))
                .unwrap();
        }
        db.albums.set_album_id("Selected", "own_primary").unwrap();
        db.albums.set_album_id("Other", "other_primary").unwrap();
        db.albums
            .set_album_id("Archived", "retained_primary")
            .unwrap();
        db.albums
            .upsert_album_shard("Selected", 2020, 2022, "own_shard", true)
            .unwrap();
        db.albums
            .upsert_album_shard("Archived", 2010, 2012, "retained_shard", true)
            .unwrap();
        let remote = Arc::new(Remote::default());
        remote
            .albums
            .lock()
            .unwrap()
            .push(album("Selected", "own_primary"));
        let client = GPhotosClient::with_backend("auth=mock", remote);
        let mut args = AlbumBindArgs {
            name: "Selected".to_owned(),
            shard_start: None,
            id: None,
            create: false,
            replace: true,
            apply: false,
            output: OutputArgs::default(),
        };
        for (slot, id) in [
            (None, "other_primary"),
            (None, "retained_primary"),
            (None, "retained_shard"),
            (None, "own_shard"),
            (Some(2020), "own_primary"),
        ] {
            args.shard_start = slot;
            args.id = Some(id.to_owned());
            for apply in [false, true] {
                args.apply = apply;
                let err = request(&db, &client, &args).unwrap_err();
                assert!(err.to_string().contains("already bound"), "{err}");
            }
        }
        args.shard_start = None;
        args.id = Some("own_primary".to_owned());
        args.replace = false;
        assert_eq!(request(&db, &client, &args).unwrap()["changed"], false);
        assert_eq!(
            db.albums.get_album_id("Selected").unwrap().as_deref(),
            Some("own_primary")
        );
        assert_eq!(
            db.albums.get_album_shards("Selected").unwrap()[0].album_id,
            "own_shard"
        );
    }

    #[test]
    fn preview_requires_explicit_create_or_exact_verified_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
        for (name, uid) in [("Adopt", "1000000001"), ("Create", "1000000002")] {
            db.albums
                .upsert_album_entry(None, AlbumEntry::new(name, vec![uid.to_owned()]))
                .unwrap();
        }
        db.albums.set_album_id("Adopt", "saved_id").unwrap();
        db.albums
            .upsert_album_shard("Adopt", 2020, 2022, "kept_shard_id", false)
            .unwrap();

        let remote = Arc::new(Remote::default());
        remote.albums.lock().unwrap().extend([
            album("Adopt", "candidate_id"),
            album("Different title", "chosen_id"),
        ]);
        let client = GPhotosClient::with_backend("auth=mock", Arc::<Remote>::clone(&remote));
        let mut args = AlbumBindArgs {
            name: "Adopt".to_owned(),
            shard_start: None,
            id: None,
            create: false,
            replace: false,
            apply: false,
            output: OutputArgs::default(),
        };
        let preview = request(&db, &client, &args).unwrap();
        assert_eq!(preview["previous_id"], "saved_id");
        assert_eq!(
            preview["exact_title_ids"],
            serde_json::json!(["candidate_id"])
        );
        assert_eq!(preview["dry_run"], true);
        assert_eq!(
            db.albums.get_album_id("Adopt").unwrap().as_deref(),
            Some("saved_id")
        );

        args.id = Some("chosen_id".to_owned());
        args.apply = true;
        assert!(
            request(&db, &client, &args)
                .unwrap_err()
                .to_string()
                .contains("--replace")
        );
        args.replace = true;
        args.id = Some("inaccessible_id".to_owned());
        assert!(request(&db, &client, &args).is_err());
        assert_eq!(
            db.albums.get_album_id("Adopt").unwrap().as_deref(),
            Some("saved_id")
        );
        args.id = Some("chosen_id".to_owned());
        assert_eq!(
            request(&db, &client, &args).unwrap()["selected_id"],
            "chosen_id"
        );
        assert_eq!(
            db.albums.get_album_shards("Adopt").unwrap()[0].album_id,
            "kept_shard_id"
        );

        args.name = "Create".to_owned();
        args.id = None;
        args.create = true;
        args.apply = false;
        assert_eq!(request(&db, &client, &args).unwrap()["created"], false);
        assert!(remote.creates.lock().unwrap().is_empty());
        assert_eq!(db.albums.get_album_id("Create").unwrap(), None);
        args.apply = true;
        assert_eq!(request(&db, &client, &args).unwrap()["created"], true);
        assert_eq!(
            db.albums.get_album_id("Create").unwrap().as_deref(),
            Some("created_id")
        );
        assert_eq!(
            remote.creates.lock().unwrap().as_slice(),
            &["Create".to_owned()]
        );
    }
}
