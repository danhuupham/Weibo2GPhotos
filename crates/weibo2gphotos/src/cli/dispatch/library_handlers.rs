use super::locks::{with_db_and_maint_locks, with_job_logging_and_signals, with_lock};
use super::{CliIo, CliPaths, load_gp_auth_data};
use crate::cli::album_binding::bind_album;
use crate::cli::album_shards::{
    cmd_album_prune_shells, cmd_album_remove_items, cmd_album_repair_shards, cmd_album_shards,
    cmd_album_split,
};
use crate::cli::commands::{
    AlbumSetParams, cmd_album_list, cmd_album_remove, cmd_album_set, cmd_find_uid,
    cmd_sino_vietnamese, cmd_weibo_follow,
};
use crate::cli::photo::{
    PhotoActionParams, cmd_photo_action_with_reader, cmd_photo_list, cmd_photo_preview,
    cmd_photo_requeue, cmd_photo_set_cover, cmd_photo_show,
};
use crate::cli::weibo::{FindUidCliOptions, WeiboFollowCliOptions};
use crate::cli::{
    AlbumPruneShellsArgs, AlbumRemoveItemsArgs, AlbumSubcommand, FindUidArgs, PhotoSubcommand,
    SinoVietnameseArgs, WeiboFollowArgs, headless,
};
use crate::error::AppError;
use std::io::Write;
use std::path::Path;
use w2g_core::config::resolve_lock_path_with_root;
use w2g_platform::lock::ProcessLock;
use w2g_sync::maint::photo_actions::PhotoActionKind;

pub(super) fn handle_find_uid(paths: &CliPaths, args: &FindUidArgs, io: &mut CliIo<'_>) -> i32 {
    cmd_find_uid(
        &paths.app_home,
        &paths.db_path,
        FindUidCliOptions {
            queries: args.queries.clone(),
            uids: args.uid.clone(),
            limit: args.limit,
            org_only: args.org,
            post_keywords: args.search_posts.clone(),
            post_limit: crate::cli::weibo::resolve_post_limit(args.post_limit),
            format: io.format,
        },
        io,
    )
}

pub(super) fn handle_weibo_follow(
    paths: &CliPaths,
    args: &WeiboFollowArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let opts = WeiboFollowCliOptions {
        uids: args.uid.clone(),
        albums: args.album.clone(),
        follow: args.follow,
        limit: args.limit,
        format: io.format,
    };
    cmd_weibo_follow(&paths.app_home, &paths.db_path, &opts, io)
}

pub(super) fn handle_sino_vietnamese(
    args: &SinoVietnameseArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    cmd_sino_vietnamese(
        &args.text,
        args.reverse,
        args.han_mode.into(),
        io.format,
        io.out,
    )
}

pub(super) fn dispatch_album_command(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    album_cmd: &crate::cli::AlbumCmdArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    match &album_cmd.action {
        AlbumSubcommand::CoverCandidates(args) => headless::cover_candidates(db_path, args, io),
        AlbumSubcommand::List(flags) => cmd_album_list(
            db_path,
            io.format,
            flags.filter.as_deref(),
            flags.limit,
            flags.offset,
            io.out,
        ),
        AlbumSubcommand::Set(set) => {
            let gp_auth_data = if set.create_only {
                None
            } else {
                load_gp_auth_data().ok()
            };
            cmd_album_set(
                AlbumSetParams {
                    app_home,
                    config_path,
                    db_path,
                    create_only: set.create_only,
                    rename_from: set.rename_from.as_deref(),
                    name: &set.name,
                    han: set.han.as_deref(),
                    uids: set.uids.as_slice(),
                    gp_auth_data: gp_auth_data.as_deref(),
                },
                io,
            )
        }
        AlbumSubcommand::Bind(args) => {
            if args.apply && args.id.is_none() && !args.create {
                return Err(AppError::InvalidInput(
                    "--apply requires either --id or --create.".to_owned(),
                ));
            }
            let run = |io: &mut CliIo<'_>| {
                let auth = load_gp_auth_data()?;
                let client = w2g_gphotos::rpc::client::GPhotosClient::new(&auth, "", "", None)
                    .map_err(w2g_sync::SyncError::from_gphotos)?;
                bind_album(db_path, args, &client, io)
            };
            if args.apply {
                with_db_and_maint_locks(db_path, app_home, io, false, run)
            } else {
                run(io)
            }
        }
        AlbumSubcommand::Remove(rem) => {
            cmd_album_remove(app_home, config_path, db_path, &rem.name, io)
        }
        AlbumSubcommand::Shards(shards_args) => cmd_album_shards(db_path, shards_args, io.out),
        AlbumSubcommand::RepairShards(args) => {
            if args.apply {
                with_db_and_maint_locks(db_path, app_home, io, false, |io| {
                    let auth = load_gp_auth_data()?;
                    with_job_logging_and_signals(app_home, "album-repair-shards", |shutdown| {
                        cmd_album_repair_shards(
                            &auth,
                            db_path,
                            args,
                            Some(&shutdown.stop_event),
                            io.out,
                        )
                    })
                })
            } else {
                cmd_album_repair_shards(&load_gp_auth_data()?, db_path, args, None, io.out)
            }
        }
        AlbumSubcommand::Split(split_args) => {
            if split_args.dry_run {
                cmd_album_split("", db_path, split_args, None, io.out)
            } else {
                let lock_path = resolve_lock_path_with_root(db_path, app_home);
                with_lock(ProcessLock::new(&lock_path), io, |io| {
                    let gp_auth_data = load_gp_auth_data()?;
                    with_job_logging_and_signals(app_home, "album-split", |shutdown| {
                        cmd_album_split(
                            &gp_auth_data,
                            db_path,
                            split_args,
                            Some(&shutdown.stop_event),
                            io.out,
                        )
                    })
                })
            }
        }
        AlbumSubcommand::PruneShells(prune_args) => {
            dispatch_prune_shells(app_home, db_path, prune_args, io)
        }
        AlbumSubcommand::RemoveItems(remove_args) => {
            dispatch_remove_items(app_home, db_path, remove_args, io)
        }
    }
}

fn dispatch_remove_items(
    app_home: &Path,
    db_path: &Path,
    args: &AlbumRemoveItemsArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if !args.apply {
        let gp_auth_data = load_gp_auth_data()?;
        return cmd_album_remove_items(&gp_auth_data, db_path, args, None, io.out);
    }
    // Hold the database run lock: a concurrent sync/split may rewrite album membership
    // while pages are read and items are removed.
    with_db_and_maint_locks(db_path, app_home, io, false, |io| {
        let gp_auth_data = load_gp_auth_data()?;
        with_job_logging_and_signals(app_home, "album-remove-items", |shutdown| {
            cmd_album_remove_items(
                &gp_auth_data,
                db_path,
                args,
                Some(&shutdown.stop_event),
                io.out,
            )
        })
    })
}

fn dispatch_prune_shells(
    app_home: &Path,
    db_path: &Path,
    args: &AlbumPruneShellsArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if !args.apply {
        let gp_auth_data = load_gp_auth_data()?;
        return cmd_album_prune_shells(&gp_auth_data, db_path, args, None, io.out);
    }
    // Hold the database run lock too: a concurrent sync or split may rewrite album ids while
    // this pass lists and deletes, and a stale id snapshot would then mark the live albums stale.
    with_db_and_maint_locks(db_path, app_home, io, false, |io| {
        let gp_auth_data = load_gp_auth_data()?;
        with_job_logging_and_signals(app_home, "album-prune-shells", |shutdown| {
            cmd_album_prune_shells(
                &gp_auth_data,
                db_path,
                args,
                Some(&shutdown.stop_event),
                io.out,
            )
        })
    })
}

pub(super) fn dispatch_photo_command(
    app_home: &Path,
    db_path: &Path,
    photo_cmd: &crate::cli::PhotoCmdArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    match &photo_cmd.action {
        PhotoSubcommand::List(args) => cmd_photo_list(db_path, args, io.out),
        PhotoSubcommand::Show(args) => cmd_photo_show(db_path, args, io.out),
        PhotoSubcommand::Preview(args) => cmd_photo_preview(db_path, args, io.out),
        PhotoSubcommand::SetCover(args) => cmd_photo_set_cover(db_path, args, io.out),
        PhotoSubcommand::Trash(args) => dispatch_photo_action(
            app_home,
            db_path,
            PhotoActionKind::Trash,
            &args.targets,
            args.note.as_deref(),
            io,
        ),
        PhotoSubcommand::Archive(args) => dispatch_photo_action(
            app_home,
            db_path,
            PhotoActionKind::Archive,
            &args.targets,
            args.note.as_deref(),
            io,
        ),
        PhotoSubcommand::Unarchive(args) => dispatch_photo_action(
            app_home,
            db_path,
            PhotoActionKind::Unarchive,
            args,
            None,
            io,
        ),
        PhotoSubcommand::Restore(args) => {
            dispatch_photo_action(app_home, db_path, PhotoActionKind::Restore, args, None, io)
        }
        PhotoSubcommand::Requeue(args) => cmd_photo_requeue(db_path, args, io.out),
    }
}

fn dispatch_photo_action(
    app_home: &Path,
    db_path: &Path,
    action: PhotoActionKind,
    args: &crate::cli::PhotoTargetArgs,
    note: Option<&str>,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let run_with_auth = |gp_auth_data: &str,
                         stop_event: Option<&w2g_core::shutdown::StopEvent>,
                         out: &mut dyn Write| {
        if args.stdin {
            let stdin = std::io::stdin();
            let mut locked = stdin.lock();
            cmd_photo_action_with_reader(
                PhotoActionParams {
                    gp_auth_data,
                    db_path,
                    action,
                    args,
                    note,
                    stop_event,
                },
                Some(&mut locked),
                out,
            )
        } else {
            cmd_photo_action_with_reader(
                PhotoActionParams {
                    gp_auth_data,
                    db_path,
                    action,
                    args,
                    note,
                    stop_event,
                },
                None,
                out,
            )
        }
    };

    if args.dry_run {
        run_with_auth("", None, io.out)
    } else {
        // Live Google Photos mutations serialize with sync (DB run lock) and
        // other maintenance jobs (maint lock), acquired in db->maint order.
        with_db_and_maint_locks(db_path, app_home, io, false, |io| {
            let gp_auth_data = load_gp_auth_data()?;
            let job_name = format!("photo-{}", action.as_str());
            with_job_logging_and_signals(app_home, &job_name, |shutdown| {
                run_with_auth(&gp_auth_data, Some(&shutdown.stop_event), io.out)
            })
        })
    }
}
