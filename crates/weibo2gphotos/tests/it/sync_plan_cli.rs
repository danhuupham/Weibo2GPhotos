//! Exercise the actual CLI with a sealed, disposable library and no provider access.
use std::fs;
use std::path::Path;
use std::process::Command;

use w2g_core::config_profiles::AlbumEntry;
use w2g_db::SyncDatabase;

fn cli(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"));
    command
        .arg("--home")
        .arg(home)
        .arg("sync")
        .args(args)
        .env("W2G_CREDENTIALS_DIR", home.join("no-credentials"))
        .env_remove("CREDENTIALS_DIRECTORY")
        .env_remove("WEIBO_COOKIE")
        .env_remove("GP_AUTH_DATA");
    command
}

#[test]
fn plan_modes_share_one_report_and_never_start_a_job() {
    let home = tempfile::tempdir().expect("isolated home");
    let path = home.path().join("state.sqlite3");
    let db = SyncDatabase::open(&path).expect("fixture schema");
    for (name, uid) in [("Aster Vale", "101"), ("Bảo Lam", "202")] {
        db.albums
            .upsert_album_entry(None, AlbumEntry::new(name, vec![uid.to_owned()]))
            .expect("save synthetic source");
    }
    db.albums
        .set_album_id("Aster Vale", "synthetic-remote-id")
        .expect("save synthetic binding");
    db.albums
        .upsert_album_shard("Aster Vale", 2018, 2022, "synthetic-shard-id", false)
        .expect("save synthetic year range");
    drop(db);
    let before = fs::read(&path).expect("baseline main database");
    let inspect = |format: &str| {
        let res = cli(home.path(), &["--plan", "--album", "Aster Vale", format])
            .output()
            .expect("inspect chosen album");
        assert!(res.status.success(), "{res:?}");
        String::from_utf8(res.stdout).expect("CLI output is UTF-8")
    };
    let report: serde_json::Value = serde_json::from_str(&inspect("--json")).expect("JSON report");
    assert_eq!(report["kind"], "sync_run_plan");
    assert_eq!(report["origin"], "cli");
    assert_eq!(report["albums"][0]["uids"], serde_json::json!(["101"]));
    assert_eq!(
        report["albums"][0]["destination"]["primary_id"],
        "synthetic-remote-id"
    );
    assert_eq!(
        report["albums"][0]["destination"]["shards"],
        serde_json::json!([
            {"start_year": 2018, "end_year": 2022, "remote_id": "synthetic-shard-id"}
        ])
    );
    assert_eq!(report["exclusions"], serde_json::json!(["202"]));
    let compact = inspect("--toon");
    assert_eq!(
        toon_format::decode_strict::<serde_json::Value>(&compact).expect("TOON report"),
        report
    );
    let plain = cli(home.path(), &["--plan", "--album", "Aster Vale"])
        .output()
        .expect("inspect human format");
    assert!(plain.status.success(), "{plain:?}");
    let summary = String::from_utf8(plain.stdout).expect("text output");
    for expected in [
        "Scope: Selected local albums",
        "Aster Vale",
        "Source UIDs: 101",
        "Google album ID for 2018–2022: synthetic-shard-id",
        "Google album ID: synthetic-remote-id",
        "Excluded source UIDs: 202",
        "Future posts are unknown until discovery",
        "Recorded pending rows: 0",
        "Conditional:",
        "Upload items",
        "Requires a run-time check of the exact destination",
        "Blocked, not requested:",
        "Other remote maintenance",
        "Separate maintenance action",
    ] {
        assert!(
            summary.contains(expected),
            "missing {expected:?} in {summary}"
        );
    }
    assert!(!summary.contains("bound_needs_live_check"));
    let simulation = cli(home.path(), &["--plan", "--dry-run", "--json"])
        .output()
        .expect("inspect dry run");
    assert!(simulation.status.success(), "{simulation:?}");
    let simulated: serde_json::Value =
        serde_json::from_slice(&simulation.stdout).expect("dry plan");
    assert_eq!(simulated["kind"], "sync_run_plan");
    assert_eq!(simulated["dry_run"], true);
    assert!(simulated["albums"].as_array().is_some_and(|a| a.len() == 2));
    let sim_toon = cli(home.path(), &["--plan", "--dry-run", "--toon"])
        .output()
        .expect("TOON dry plan");
    assert!(sim_toon.status.success(), "{sim_toon:?}");
    let toon = String::from_utf8(sim_toon.stdout).expect("UTF-8 dry plan");
    assert_eq!(
        toon_format::decode_strict::<serde_json::Value>(&toon).expect("TOON dry plan"),
        simulated
    );
    for invalid in [["--plan", "--uids", ""], ["--plan", "--album", ""]] {
        assert!(
            !cli(home.path(), &invalid)
                .output()
                .expect("invalid scope")
                .status
                .success()
        );
    }
    assert_eq!(fs::read(&path).expect("final main database"), before);
    assert!(
        !home.path().join("logs").exists(),
        "planning must not start job logging"
    );
}

#[test]
fn inspecting_empty_home_or_conflicting_background_flag_does_not_create_a_library() {
    let home = tempfile::tempdir().expect("isolated home");
    let empty = cli(home.path(), &["--plan", "--json"])
        .output()
        .expect("inspect empty home");
    assert!(empty.status.success(), "{empty:?}");
    let report: serde_json::Value = serde_json::from_slice(&empty.stdout).expect("empty plan");
    assert_eq!(report["albums"], serde_json::json!([]));
    let invalid = cli(home.path(), &["--plan", "--background"])
        .output()
        .expect("reject background");
    assert!(!invalid.status.success());
    assert!(
        fs::read_dir(home.path())
            .expect("read isolated home")
            .next()
            .is_none()
    );
}

#[test]
fn plan_exposes_request_page_ceiling_without_discovery() {
    let home = tempfile::tempdir().expect("isolated home");
    let path = home.path().join("state.sqlite3");
    let db = SyncDatabase::open(&path).expect("fixture schema");
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("Aster Vale Live", vec!["101".to_owned()]),
        )
        .expect("save source");
    db.albums
        .set_album_id("Aster Vale Live", "synthetic-remote-id")
        .expect("save binding");
    drop(db);
    let before = fs::read(&path).expect("baseline DB");
    for (wall_pages, expected, expected_text) in [
        (None, None::<u64>, "Image-wall pages per account: unlimited"),
        (Some("0"), None, "Image-wall pages per account: unlimited"),
        (
            Some("1"),
            Some(1),
            "Image-wall pages per account: at most 1",
        ),
    ] {
        let mut args = vec!["--plan", "--album", "Aster Vale Live"];
        if let Some(pages) = wall_pages {
            args.extend(["--wall-pages", pages]);
        }
        let text = cli(home.path(), &args).output().expect("human plan");
        assert!(text.status.success(), "{text:?}");
        let text = String::from_utf8(text.stdout).expect("UTF-8 plan");
        assert!(text.contains(expected_text), "{text}");
        args.push("--json");
        let json = cli(home.path(), &args).output().expect("JSON plan");
        assert!(json.status.success(), "{json:?}");
        let plan: serde_json::Value = serde_json::from_slice(&json.stdout).expect("JSON plan");
        assert_eq!(plan["max_wall_pages_per_uid"], serde_json::json!(expected));
        assert_eq!(plan["future_discovery"], "unknown_until_discovery");
    }
    assert_eq!(fs::read(&path).expect("current DB"), before);
}

#[test]
fn explicitly_requested_uids_do_not_move_between_local_owners() {
    let home = tempfile::tempdir().expect("isolated home");
    let path = home.path().join("state.sqlite3");
    let db = SyncDatabase::open(&path).expect("fixture schema");
    for (name, uid) in [("Aster Vale Live", "101"), ("Bảo Lam", "202")] {
        db.albums
            .upsert_album_entry(None, AlbumEntry::new(name, vec![uid.to_owned()]))
            .expect("save source");
        db.albums
            .set_album_id(name, &format!("synthetic-{uid}"))
            .expect("save binding");
    }
    drop(db);
    let before = fs::read(&path).expect("baseline DB");
    for (name, uid, excluded) in [("Aster Vale Live", "101", "202"), ("Bảo Lam", "202", "101")] {
        let output = cli(
            home.path(),
            &["--plan", "--uids", uid, "--album", name, "--json"],
        )
        .output()
        .expect("inspect selected UID");
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON plan");
        assert_eq!(report["albums"].as_array().expect("albums").len(), 1);
        assert_eq!(report["albums"][0]["local_name"], name);
        assert_eq!(report["albums"][0]["uids"], serde_json::json!([uid]));
        assert_eq!(report["exclusions"], serde_json::json!([excluded]));
    }
    // Omitted --album defaults to the ad-hoc Weibo Photos target, not a saved UID's owner.
    for invalid in [
        vec!["--plan", "--uids", "101"],
        vec!["--plan", "--uids", "101", "--album", "Bảo Lam"],
        vec!["--plan", "--uids", "101,202", "--album", "Aster Vale Live"],
    ] {
        let output = cli(home.path(), &invalid)
            .output()
            .expect("reject owner mismatch");
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("already belongs to configured album"),
            "{output:?}"
        );
    }
    let ad_hoc = cli(home.path(), &["--plan", "--uids", "303", "--json"])
        .output()
        .expect("inspect ad-hoc UID");
    assert!(ad_hoc.status.success(), "{ad_hoc:?}");
    let report: serde_json::Value = serde_json::from_slice(&ad_hoc.stdout).expect("JSON plan");
    assert_eq!(report["albums"][0]["local_name"], "Weibo Photos");
    assert_eq!(report["albums"][0]["uids"], serde_json::json!(["303"]));
    assert_eq!(report["albums"][0]["destination"]["status"], "missing");
    assert_eq!(report["exclusions"], serde_json::json!(["101", "202"]));
    assert_eq!(fs::read(&path).expect("current DB"), before);
}
