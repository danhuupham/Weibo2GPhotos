//! A session may confirm only a locally previewed album change, not an arbitrary CLI command.
//! The MCP router owns capability flags and one-use confirmations. This layer owns validation,
//! locks and commit-time identity checks. Neither operation mutates a remote album.

use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use w2g_core::config_profiles::AlbumEntry;
use w2g_db::{ReadOnlyDb, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_platform::lock::{
    GPHOTOS_MAINT_RESOURCE, ProcessLock, acquire_config_lock, acquire_run_lock_for_db,
    resolve_gphotos_maint_lock_path,
};

use super::commands::preload_config_for_album_write;
use crate::error::AppError;

/// Exact intended effect. A bind always means the unbound primary slot, never a shard or rebind.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum AlbumChange {
    /// Add a new local profile only; do not create a Google Photos destination.
    Create {
        name: String,
        uids: Vec<String>,
        han: Option<String>,
    },
    /// Record an existing Google Photos album ID after a successful read of that exact ID.
    Bind { name: String, album_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ProfileSnapshot {
    album_number: u32,
    uids: Vec<String>,
}

/// Private fields, no Deserialize: the client cannot fabricate a reviewed plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct AlbumPlan {
    change: AlbumChange,
    initializes_database: bool,
    local_profile: Option<ProfileSnapshot>,
    remote_readability: &'static str,
}

impl AlbumPlan {
    pub(super) fn requires_network(&self) -> bool {
        matches!(self.change, AlbumChange::Bind { .. })
    }

    // Guidance belongs in the response, not the plan compared at confirmation time.
    pub(super) fn report(&self) -> Value {
        let mut report = json!(self);
        if let AlbumChange::Create { name, .. } = &self.change {
            add_destination_steps(&mut report, name);
        }
        report
    }
}

fn add_destination_steps(report: &mut Value, name: &str) {
    let mut args = vec!["album", "bind"];
    let attached;
    if name.starts_with('-') {
        // Clap would otherwise parse an option-like title as a flag.
        attached = format!("--name={name}");
        args.push(&attached);
    } else {
        args.extend(["--name", name]);
    }
    let preview = [args.as_slice(), &["--json"]].concat();
    args.extend(["--create", "--apply", "--json"]);
    report["remote_destination"] = json!("missing");
    report["next_cli_steps"] = json!({
        "instructions": "After local creation, use weibo2gphotos with the same app home and any config or database overrides. Pass argv directly, without a shell. Run preview_argv first with permission to read Google Photos.",
        "preview_argv": preview,
        "create_only_if": "The preview succeeded with previous_id=null and exact_title_ids=[], and the operator explicitly authorized creating and binding a new Google Photos album.",
        "create_argv": args,
    });
}

fn invalid(message: &'static str) -> AppError {
    AppError::InvalidInput(message.into())
}

fn valid_label(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s == s.trim() && !s.chars().any(char::is_control)
}

fn validate(change: &AlbumChange) -> Result<(), AppError> {
    let name = match change {
        AlbumChange::Create { name, han, uids } => {
            // The shared CLI planner uses commas to separate album selectors.
            // Never create a profile the agent cannot subsequently target exactly.
            if name.contains(',') {
                return Err(invalid("A new local album name must not contain a comma."));
            }
            if han.as_deref().is_some_and(|s| !valid_label(s)) {
                return Err(invalid(
                    "Provide a non-empty Han name without control characters.",
                ));
            }
            // One value denotes exactly one UID; never expand CSV or silently deduplicate.
            if uids.is_empty()
                || uids.len() > 32
                || uids
                    .iter()
                    .enumerate()
                    .any(|(i, uid)| !super::valid_agent_uid(uid) || uids[..i].contains(uid))
            {
                return Err(invalid(
                    "Provide 1–32 distinct positive numeric Weibo UIDs as strings.",
                ));
            }
            name
        }
        AlbumChange::Bind { name, album_id } => {
            if album_id.is_empty()
                || album_id.len() > 512
                || !album_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            {
                return Err(invalid(
                    "Provide one exact Google Photos album ID, not a URL.",
                ));
            }
            name
        }
    };
    if !valid_label(name) {
        return Err(invalid(
            "Provide one exact non-empty local album name without control characters.",
        ));
    }
    Ok(())
}

pub(super) fn preview(db_path: &Path, change: AlbumChange) -> Result<AlbumPlan, AppError> {
    validate(&change)?;
    let db = db_path
        .try_exists()?
        .then(|| ReadOnlyDb::open(db_path))
        .transpose()?;
    let (local_profile, remote_readability) = match &change {
        AlbumChange::Create { name, uids, .. } => {
            if let Some(db) = &db {
                db.check_new_profile(name, uids)?;
            }
            (None, "not_applicable")
        }
        AlbumChange::Bind { name, album_id } => {
            let db = db
                .as_ref()
                .ok_or_else(|| invalid("Create the local profile first."))?;
            let (album_number, uids) = db.preview_empty_primary(name, album_id)?;
            (
                Some(ProfileSnapshot { album_number, uids }),
                "not_checked_in_local_preview",
            )
        }
    };
    Ok(AlbumPlan {
        change,
        initializes_database: db.is_none(),
        local_profile,
        remote_readability,
    })
}

fn verification_unavailable() -> AppError {
    invalid("Google Photos readability could not be confirmed. No binding was saved.")
}

fn verify_destination(client: &GPhotosClient, id: &str) -> Result<(), AppError> {
    client
        .inspect_album_destination(id)
        .map(drop)
        .map_err(|_| verification_unavailable())
}

pub(super) fn apply(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    plan: &AlbumPlan,
    cancelled: impl Fn() -> bool,
) -> Result<Value, AppError> {
    apply_with(app_home, config_path, db_path, plan, cancelled, |id| {
        // Read exactly one destination; never list/create/rename albums or infer write permission.
        let auth =
            w2g_desktop::app_ops::load_gp_auth_data().map_err(|_| verification_unavailable())?;
        let client =
            GPhotosClient::new(&auth, "", "", None).map_err(|_| verification_unavailable())?;
        verify_destination(&client, id)
    })
}

fn apply_with(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    plan: &AlbumPlan,
    cancelled: impl Fn() -> bool,
    verify_exact_id: impl FnOnce(&str) -> Result<(), AppError>,
) -> Result<Value, AppError> {
    let check_cancel = || {
        if cancelled() {
            Err(invalid("Cancelled; no album change committed."))
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    // Match Studio/CLI lock order: config → DB for local profile creation; DB → maintenance for binding.
    let _config = matches!(plan.change, AlbumChange::Create { .. })
        .then(|| acquire_config_lock(config_path))
        .transpose()?;
    let _run = acquire_run_lock_for_db(db_path, app_home)?;
    let mut maint = ProcessLock::for_resource(
        resolve_gphotos_maint_lock_path(app_home),
        GPHOTOS_MAINT_RESOURCE,
    );
    if plan.requires_network() {
        maint.acquire()?;
    }
    check_cancel()?;
    if preview(db_path, plan.change.clone())? != *plan {
        return Err(invalid(
            "The local profile changed. Preview again before confirming.",
        ));
    }
    match &plan.change {
        AlbumChange::Create { name, uids, han } => {
            preload_config_for_album_write(config_path)?;
            check_cancel()?;
            let db = if plan.initializes_database {
                SyncDatabase::open(db_path)?
            } else {
                SyncDatabase::open_existing(db_path)?
            };
            let saved = db.albums.create_album_with_unowned_uids(&AlbumEntry {
                name: name.clone(),
                han: han.clone(),
                uids: uids.clone(),
                overrides: Default::default(),
            })?;
            let mut receipt = json!({
                "operation": "create", "created_local_profile": saved, "remote_mutated": false,
            });
            add_destination_steps(&mut receipt, &saved.name);
            Ok(receipt)
        }
        AlbumChange::Bind { name, album_id } => {
            let source = plan
                .local_profile
                .as_ref()
                .ok_or_else(|| invalid("Missing reviewed profile."))?;
            verify_exact_id(album_id)?;
            check_cancel()?;
            SyncDatabase::open_existing(db_path)?
                .albums
                .bind_empty_primary_if_sources(
                    source.album_number,
                    name,
                    album_id,
                    Some(&source.uids),
                )?;
            Ok(
                json!({"operation":"bind","local_profile":name,"album_id":album_id,"remote_readability":"verified","remote_write_permission":"not_checked","remote_mutated":false}),
            )
        }
    }
}

#[cfg(test)]
mod tests;
