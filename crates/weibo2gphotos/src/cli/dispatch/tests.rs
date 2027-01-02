use super::maintenance_handlers::{SearchArchiveJson, SearchTrashJson};
use super::*;
use clap::Parser;
use w2g_sync::maint::search_trash::{SearchArchiveSummary, SearchTrashSummary};

#[test]
fn sync_and_discovery_reject_previous_schema_without_writing() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    w2g_db::demo::create_v20(&path).unwrap();
    let run = |args: &[&str]| {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = crate::cli::run_with_args_io_and_sync(
            ["weibo2gphotos", "--home", home.path().to_str().unwrap()]
                .into_iter()
                .chain(args.iter().copied()),
            &mut out,
            &mut err,
            |_, _, _, _, _| panic!("sync must not start on a previous schema"),
        );
        (code, String::from_utf8(out).unwrap())
    };
    let lock = w2g_platform::lock::acquire_run_lock_for_db(&path, home.path()).unwrap();
    let sync = ["sync", "--album", "Aster Vale", "--json"];
    assert_eq!(run(&sync).0, 2);
    let (code, message) = run(&[
        "reset-account",
        "--mode",
        "discovery",
        "--uid",
        "7000001",
        "--json",
    ]);
    assert_eq!(code, 1, "{message}");
    assert!(message.contains("schema v20"), "{message}");
    assert_eq!(w2g_db::read_user_version(&path), Some(20));
    drop(lock);
    let (code, message) = run(&sync);
    assert_eq!(code, 1, "{message}");
    assert!(message.contains("schema v20"), "{message}");
    assert_eq!(w2g_db::read_user_version(&path), Some(20));
}

#[test]
fn sync_toon_reports_success_and_preserves_large_counters() {
    fn stats(dry_run: bool) -> SyncStats {
        SyncStats {
            posts_checked: 5,
            uploaded: if dry_run { 0 } else { 3 },
            bytes_downloaded: 9_007_199_254_740_993,
            ..Default::default()
        }
    }

    let home = tempfile::tempdir().unwrap();
    for dry_run in [false, true] {
        let args = [
            "weibo2gphotos",
            "--home",
            home.path().to_str().unwrap(),
            "sync",
            "--toon",
            "--uids",
            "100",
            "--wall-pages",
            "2",
        ]
        .into_iter()
        .chain(dry_run.then_some("--dry-run"));
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = crate::cli::run_with_args_io_and_sync(
            args,
            &mut out,
            &mut err,
            |settings, db, _, wall_pages, _| {
                assert_eq!(settings.albums[0].1, ["100"]);
                assert_eq!(db.db_path, settings.app_home.join("state.sqlite3"));
                assert_eq!(wall_pages, Some(2));
                Ok(stats(settings.dry_run))
            },
        );
        assert_eq!((code, std::str::from_utf8(&err).unwrap()), (0, ""));
        let decoded: serde_json::Value =
            toon_format::decode_strict(std::str::from_utf8(&out).unwrap()).unwrap();
        assert_eq!(
            decoded,
            serde_json::json!({
                "ok": true,
                "mode": "foreground",
                "dry_run": dry_run,
                "stats": stats(dry_run),
            })
        );
    }
}

#[test]
fn maintenance_reports_incomplete_search_without_hiding_observed_matches() {
    use w2g_gphotos::search::SearchSourceKind;
    use w2g_sync::maint::search_trash::{
        SearchScanStatus, SearchSourceStatus, SearchSourceSummary,
    };

    let matched = SearchTrashSummary {
        sources_checked: 2,
        completed_sources: 2,
        capped_collections: vec!["Fixture collection".to_owned()],
        matched: 2,
        status: SearchScanStatus::Partial,
        required_pages_read: 7,
        source_results: vec![SearchSourceSummary {
            kind: SearchSourceKind::Keyword,
            label: "00123".into(),
            status: SearchSourceStatus::Planned,
            found: 6,
            uploaded: 3,
            skipped_untracked: 1,
            skipped_local_trashed: 2,
            skipped_other_status: 0,
            excluded: 1,
            already_archived: 0,
            eligible: 2,
            applied: 0,
            failed: 0,
            not_completed: 0,
        }],
        ..Default::default()
    };
    let report = SearchTrashJson {
        ok: matched.is_successful(),
        dry_run: true,
        summary: &matched,
    };
    let mut json = Vec::new();
    OutputFormat::Json.write(&mut json, &report).unwrap();
    let mut toon = Vec::new();
    OutputFormat::Toon.write(&mut toon, &report).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let toon: serde_json::Value =
        toon_format::decode_strict(std::str::from_utf8(&toon).unwrap()).unwrap();
    assert_eq!(json, toon);
    assert_eq!(json["ok"], false);
    assert_eq!(json["status"], "partial");
    assert_eq!(json["required_pages_read"], 7);
    assert_eq!(json["completed_sources"], 2);
    assert_eq!(json["capped_collections"][0], "Fixture collection");
    assert_eq!(json["matched"], 2);
    assert_eq!(json["trashed"], 0);
    assert_eq!(json["failed"], 0);
    assert_eq!(json["source_results"][0]["label"], "00123");
    assert_eq!(json["source_results"][0]["eligible"], 2);
    assert_eq!(json["source_results"][0]["skipped_untracked"], 1);
    assert_eq!(json["source_results"][0]["skipped_local_trashed"], 2);
    assert_eq!(json["source_results"][0]["skipped_other_status"], 0);
}

#[test]
fn interrupted_search_apply_retains_scan_status_and_reports_remaining_work() {
    use std::num::NonZeroUsize;

    let trash = SearchTrashSummary {
        matched: 51,
        trashed: 50,
        not_completed: NonZeroUsize::new(1),
        ..Default::default()
    };
    let archive = SearchArchiveSummary {
        matched: 51,
        archived: 50,
        not_completed: NonZeroUsize::new(1),
        ..Default::default()
    };
    for format in [OutputFormat::Json, OutputFormat::Toon] {
        let mut trash_out = Vec::new();
        let mut archive_out = Vec::new();
        format
            .write(
                &mut trash_out,
                &SearchTrashJson {
                    ok: trash.is_successful(),
                    dry_run: false,
                    summary: &trash,
                },
            )
            .unwrap();
        format
            .write(
                &mut archive_out,
                &SearchArchiveJson {
                    ok: archive.is_successful(),
                    dry_run: false,
                    summary: &archive,
                },
            )
            .unwrap();
        for (raw, metric) in [(trash_out, "trashed"), (archive_out, "archived")] {
            let report: serde_json::Value = match format {
                OutputFormat::Json => serde_json::from_slice(&raw).unwrap(),
                OutputFormat::Toon => {
                    toon_format::decode_strict(std::str::from_utf8(&raw).unwrap()).unwrap()
                }
            };
            assert_eq!(report["ok"], false);
            assert_eq!(report["status"], "complete");
            assert_eq!(report["matched"], 51);
            assert_eq!(report[metric], 50);
            assert_eq!(report["failed"], 0);
            assert_eq!(report["not_completed"], 1);
        }
    }
}

#[test]
fn resolve_cli_paths_absolutizes_relative_home() {
    let cli = Cli::parse_from([
        "weibo2gphotos",
        "--home",
        "mock_home/studio",
        "--db",
        "mock.db",
    ]);
    let (home, cfg, db) = resolve_cli_paths(&cli);
    assert!(home.is_absolute(), "home must be absolute: {home:?}");
    assert_eq!(cfg, home.join("config.toml"));
    assert_eq!(db, home.join("mock.db"));
}
