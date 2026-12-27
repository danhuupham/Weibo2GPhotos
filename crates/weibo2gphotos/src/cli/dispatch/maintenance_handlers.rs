use super::locks::{with_db_and_maint_locks, with_job_logging_and_signals, with_lock};
use super::{CliIo, CliPaths, build_load_args, load_gp_auth_data};
use crate::cli::commands::{
    SetCoversParams, cmd_set_covers, cmd_set_sort_order, load_configured_albums_for_settings,
};
use crate::cli::maintenance::{cmd_rebuild_indexes, cmd_reset_account, cmd_vacuum};
use crate::cli::{
    Cli, DryRunArgs, ResetAccountArgs, RestoreTrashArgs, SearchTrashArgs, SetCoversArgs,
    SetSortOrderArgs,
};
use crate::error::AppError;
use serde::Serialize;
use std::path::Path;
use w2g_core::config::{
    apply_search_trash_cli_albums, load_settings_with_albums, resolve_lock_path_with_root,
};
use w2g_db::ResetMode;
use w2g_platform::lock::ProcessLock;
use w2g_sync::maint::search_trash::{
    ArchiveTrashSummary, SearchArchiveSummary, SearchTrashSummary, archive_to_trash_pass,
    restore_trash_sources_pass, search_and_archive_pass, search_and_trash_pass,
};

#[derive(Serialize)]
pub(super) struct SearchTrashJson<'a> {
    pub(super) ok: bool,
    pub(super) dry_run: bool,
    #[serde(flatten)]
    pub(super) summary: &'a SearchTrashSummary,
}

#[derive(Serialize)]
pub(super) struct SearchArchiveJson<'a> {
    pub(super) ok: bool,
    pub(super) dry_run: bool,
    #[serde(flatten)]
    pub(super) summary: &'a SearchArchiveSummary,
}

#[derive(Serialize)]
struct ArchiveTrashJson<'a> {
    ok: bool,
    dry_run: bool,
    #[serde(flatten)]
    summary: &'a ArchiveTrashSummary,
}

#[derive(Serialize)]
struct RestoreTrashJson<'a> {
    ok: bool,
    dry_run: bool,
    keywords: &'a [String],
    restored: usize,
}

/// Which search-based Google Photos pass the shared search handler runs.
#[derive(Clone, Copy)]
pub(super) enum SearchArchiveOp {
    Trash,
    Archive,
}

impl SearchArchiveOp {
    pub(super) const fn job_name(self) -> &'static str {
        match self {
            Self::Trash => "search-and-trash",
            Self::Archive => "search-and-archive",
        }
    }
}

pub(super) fn handle_vacuum(paths: &CliPaths, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    if paths.db_path.is_file() {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            cmd_vacuum(&paths.db_path, io.format, io.out)
        })
    } else {
        cmd_vacuum(&paths.db_path, io.format, io.out)
    }
}

pub(super) fn handle_rebuild_indexes(
    paths: &CliPaths,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if paths.db_path.is_file() {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            cmd_rebuild_indexes(&paths.db_path, io.format, io.out)
        })
    } else {
        cmd_rebuild_indexes(&paths.db_path, io.format, io.out)
    }
}

pub(super) fn handle_reset_account(
    paths: &CliPaths,
    args: &ResetAccountArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let mode: ResetMode = args.mode.into();
    if args.dry_run || !paths.db_path.is_file() || mode == ResetMode::Discovery {
        cmd_reset_account(
            &paths.db_path,
            &args.uid,
            mode,
            args.dry_run,
            io.format,
            io.out,
        )
    } else {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            cmd_reset_account(
                &paths.db_path,
                &args.uid,
                mode,
                args.dry_run,
                io.format,
                io.out,
            )
        })
    }
}

pub(super) fn handle_set_covers(
    paths: &CliPaths,
    args: &SetCoversArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let app_home = &paths.app_home;
    let db_path = &paths.db_path;
    if args.dry_run {
        cmd_set_covers(
            SetCoversParams {
                gp_auth_data: "",
                db_path,
                album_filters: args.album.as_slice(),
                dry_run: true,
                force: args.force,
                stop_event: None,
            },
            io,
        )
    } else {
        with_db_and_maint_locks(db_path, app_home, io, false, |io| {
            let gp_auth_data = load_gp_auth_data()?;
            with_job_logging_and_signals(app_home, "set-covers", |shutdown| {
                cmd_set_covers(
                    SetCoversParams {
                        gp_auth_data: &gp_auth_data,
                        db_path,
                        album_filters: args.album.as_slice(),
                        dry_run: false,
                        force: args.force,
                        stop_event: Some(&shutdown.stop_event),
                    },
                    io,
                )
            })
        })
    }
}

pub(super) fn handle_set_sort_order(
    paths: &CliPaths,
    args: &SetSortOrderArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let app_home = &paths.app_home;
    let db_path = &paths.db_path;
    if args.dry_run {
        cmd_set_sort_order("", db_path, &args.album, true, io, None)
    } else {
        with_db_and_maint_locks(db_path, app_home, io, false, |io| {
            let gp_auth_data = load_gp_auth_data()?;
            with_job_logging_and_signals(app_home, "set-sort-order", |shutdown| {
                cmd_set_sort_order(
                    &gp_auth_data,
                    db_path,
                    &args.album,
                    false,
                    io,
                    Some(&shutdown.stop_event),
                )
            })
        })
    }
}

pub(super) fn dispatch_search_archive_command(
    cli: &Cli,
    op: SearchArchiveOp,
    paths: &CliPaths,
    args: &SearchTrashArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let CliPaths {
        app_home,
        config_path,
        db_path,
    } = paths;
    let dry_run = args.dry_run;
    let job_name = op.job_name();
    let run_pass = |io: &mut CliIo<'_>| {
        let load_args = build_load_args(cli, config_path, db_path, true);
        let configured_albums = load_configured_albums_for_settings(db_path)?;
        let mut settings = load_settings_with_albums(&load_args, app_home, &configured_albums)?;
        apply_search_trash_cli_albums(
            &mut settings.search_trash,
            &settings.albums,
            &args.album,
            &args.exclude_album,
        )?;
        with_job_logging_and_signals(app_home, job_name, |shutdown| {
            let failed = match op {
                SearchArchiveOp::Trash => {
                    let sum = search_and_trash_pass(
                        &settings,
                        &settings.db_path,
                        None,
                        dry_run,
                        Some(&shutdown.stop_event),
                    )?;
                    if let Some(format) = io.format {
                        format.write(
                            io.out,
                            &SearchTrashJson {
                                ok: sum.is_successful(),
                                dry_run,
                                summary: &sum,
                            },
                        )?;
                    }
                    !sum.is_successful()
                }
                SearchArchiveOp::Archive => {
                    let sum = search_and_archive_pass(
                        &settings,
                        &settings.db_path,
                        None,
                        dry_run,
                        Some(&shutdown.stop_event),
                    )?;
                    if let Some(format) = io.format {
                        format.write(
                            io.out,
                            &SearchArchiveJson {
                                ok: sum.is_successful(),
                                dry_run,
                                summary: &sum,
                            },
                        )?;
                    }
                    !sum.is_successful()
                }
            };
            Ok(i32::from(failed))
        })
    };
    with_db_and_maint_locks(db_path, app_home, io, dry_run, run_pass)
}

pub(super) fn dispatch_archive_to_trash(
    app_home: &Path,
    db_path: &Path,
    dry: &DryRunArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    with_db_and_maint_locks(db_path, app_home, io, dry.dry_run, |io| {
        let gp_auth_data = load_gp_auth_data()?;
        with_job_logging_and_signals(app_home, "archive-to-trash", |shutdown| {
            let sum = archive_to_trash_pass(
                &gp_auth_data,
                db_path,
                None,
                dry.dry_run,
                Some(&shutdown.stop_event),
            )?;
            if let Some(format) = io.format {
                format.write(
                    io.out,
                    &ArchiveTrashJson {
                        ok: !sum.has_failures(),
                        dry_run: dry.dry_run,
                        summary: &sum,
                    },
                )?;
            }
            Ok(i32::from(sum.has_failures()))
        })
    })
}

pub(super) fn dispatch_restore_trash(
    app_home: &Path,
    db_path: &Path,
    args: &RestoreTrashArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if !args.keyword.iter().any(|k| !k.trim().is_empty()) {
        return Err(AppError::Sync(w2g_sync::SyncError::InvalidInput(
            "At least one non-empty --keyword is required for restore-trash.".to_owned(),
        )));
    }
    with_db_and_maint_locks(db_path, app_home, io, args.dry_run, |io| {
        let gp_auth_data = if args.dry_run {
            String::new()
        } else {
            load_gp_auth_data()?
        };
        with_job_logging_and_signals(app_home, "restore-trash", |shutdown| {
            let restored = restore_trash_sources_pass(
                &gp_auth_data,
                db_path,
                None,
                &args.keyword,
                args.dry_run,
                Some(&shutdown.stop_event),
            )?;
            if let Some(format) = io.format {
                format.write(
                    io.out,
                    &RestoreTrashJson {
                        ok: true,
                        dry_run: args.dry_run,
                        keywords: &args.keyword,
                        restored,
                    },
                )?;
            }
            Ok(0)
        })
    })
}
