//! Real temporary SQLite libraries; provider observations are isolated, injected test doubles.
use std::cell::Cell;
use std::path::PathBuf;

use super::*;
use crate::cli::album_binding::tests::fixture_client_with_album;

struct Library {
    home: tempfile::TempDir,
    config: PathBuf,
    db: PathBuf,
}

impl Library {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        Self {
            config: home.path().join("config.toml"),
            db: home.path().join("state.sqlite3"),
            home,
        }
    }
    fn apply(
        &self,
        plan: &AlbumPlan,
        verify: impl FnOnce(&str) -> Result<(), AppError>,
    ) -> Result<Value, AppError> {
        apply_with(
            self.home.path(),
            &self.config,
            &self.db,
            plan,
            || false,
            verify,
        )
    }
    fn create(&self) {
        let plan = preview(&self.db, create("Fixture", "101")).unwrap();
        self.apply(&plan, no_provider).unwrap();
    }
    fn current(&self) -> Option<String> {
        ReadOnlyDb::open(&self.db)
            .unwrap()
            .get_album_id("Fixture")
            .unwrap()
    }
}

fn no_provider(_: &str) -> Result<(), AppError> {
    panic!("Unexpected provider access in offline/refused operation");
}

fn create(name: &str, uid: &str) -> AlbumChange {
    AlbumChange::Create {
        name: name.into(),
        uids: vec![uid.into()],
        han: None,
    }
}

fn bind(id: &str) -> AlbumChange {
    AlbumChange::Bind {
        name: "Fixture".into(),
        album_id: id.into(),
    }
}

#[test]
fn create_preview_never_initializes_home_and_apply_cannot_update_or_steal() {
    let lib = Library::new();
    let request = create("Fixture", "101");
    let plan = preview(&lib.db, request.clone()).unwrap();
    assert!(plan.initializes_database);
    assert!(!plan.requires_network());
    assert_eq!(lib.home.path().read_dir().unwrap().count(), 0);
    let receipt = lib.apply(&plan, no_provider).unwrap();
    assert_eq!(receipt["remote_mutated"], false);
    assert_eq!(receipt["created_local_profile"]["uids"], json!(["101"]));
    assert!(lib.apply(&plan, no_provider).is_err());
    assert!(preview(&lib.db, request).is_err());
    assert!(preview(&lib.db, create("Unrelated", "101")).is_err());
    let db = SyncDatabase::open_existing(&lib.db).unwrap();
    db.albums
        .ensure_runtime_album_for_uids("Historical", &["202".into()])
        .unwrap();
    assert!(preview(&lib.db, create("Hidden owner", "202")).is_err());
    // Even a direct caller with a CSV-normalized UID cannot bypass the transaction guard.
    assert!(
        db.albums
            .create_album_with_unowned_uids(&AlbumEntry::new("Untouched", vec!["303,202".into()]))
            .is_err()
    );
    assert_eq!(
        db.albums.album_name_for_uid("202").unwrap().as_deref(),
        Some("Historical")
    );
    assert_eq!(db.albums.album_name_for_uid("303").unwrap(), None);
    assert_eq!(db.albums.album_num_for_name("Untouched").unwrap(), None);
}

#[test]
fn validation_and_locks_fail_closed_before_contact_or_write() {
    let lib = Library::new();
    for invalid in [
        create(" Bad", "10"),
        create("Fine", "10,11"),
        create("Fine", ""),
        bind("../other"),
    ] {
        assert!(preview(&lib.db, invalid).is_err());
    }
    let create_plan = preview(&lib.db, create("Fixture", "101")).unwrap();
    {
        let _held = acquire_config_lock(&lib.config).unwrap();
        assert!(matches!(
            lib.apply(&create_plan, no_provider),
            Err(AppError::Lock(_))
        ));
        assert!(!lib.db.exists());
    }
    lib.create();
    let plan = preview(&lib.db, bind("exact_1")).unwrap();
    {
        let _held = acquire_run_lock_for_db(&lib.db, lib.home.path()).unwrap();
        assert!(matches!(
            lib.apply(&plan, no_provider),
            Err(AppError::Lock(_))
        ));
    }
    {
        let mut lock = ProcessLock::for_resource(
            resolve_gphotos_maint_lock_path(lib.home.path()),
            GPHOTOS_MAINT_RESOURCE,
        );
        lock.acquire().unwrap();
        assert!(matches!(
            lib.apply(&plan, no_provider),
            Err(AppError::Lock(_))
        ));
    }
    assert_eq!(lib.current(), None);
}

#[test]
fn binding_uses_one_exact_read_checks_identity_and_never_rebinds() {
    let lib = Library::new();
    assert!(preview(&lib.db, bind("exact_1")).is_err());
    lib.create();
    let plan = preview(&lib.db, bind("exact_1")).unwrap();
    assert!(plan.requires_network());
    assert_eq!(plan.remote_readability, "not_checked_in_local_preview");
    let client = fixture_client_with_album("exact_1");
    let receipt = lib
        .apply(&plan, |id| verify_destination(&client, id))
        .unwrap();
    assert_eq!(receipt["remote_readability"], "verified");
    assert_eq!(receipt["remote_mutated"], false);
    assert_eq!(receipt["remote_write_permission"], "not_checked");
    assert_eq!(lib.current().as_deref(), Some("exact_1"));
    assert!(lib.apply(&plan, no_provider).is_err());
    assert!(preview(&lib.db, bind("other")).is_err());
}

#[test]
fn unreadable_canceled_and_changed_destinations_never_get_saved_or_retried() {
    let lib = Library::new();
    lib.create();
    let plan = preview(&lib.db, bind("exact_1")).unwrap();
    let calls = Cell::new(0);
    let other = fixture_client_with_album("not_the_requested_id");
    assert!(
        lib.apply(&plan, |id| {
            calls.set(calls.get() + 1);
            assert_eq!(id, "exact_1");
            verify_destination(&other, id)
        })
        .is_err()
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(lib.current(), None);

    let cancelled = Cell::new(false);
    assert!(
        apply_with(
            lib.home.path(),
            &lib.config,
            &lib.db,
            &plan,
            || cancelled.get(),
            |_| {
                cancelled.set(true);
                Ok(())
            }
        )
        .is_err()
    );
    assert_eq!(lib.current(), None);

    let db = SyncDatabase::open_existing(&lib.db).unwrap();
    // Even a writer not respecting the OS run lock cannot redirect the reviewed source UIDs
    // between verification and local commit.
    assert!(
        lib.apply(&plan, |_| {
            db.albums
                .upsert_album_entry(None, AlbumEntry::new("Fixture", vec!["202".into()]))?;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(lib.current(), None);
    assert!(lib.apply(&plan, no_provider).is_err());
    let fresh = preview(&lib.db, bind("exact_1")).unwrap();
    // Conflicting IDs on an unconfigured primary or shard also fail closed at commit.
    assert!(
        lib.apply(&fresh, |_| {
            db.albums.set_album_id("Hidden", "exact_1")?;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(lib.current(), None);
    assert!(preview(&lib.db, bind("exact_1")).is_err());
    db.albums
        .upsert_album_shard("Hidden", 2014, 2016, "shard", false)
        .unwrap();
    assert!(preview(&lib.db, bind("shard")).is_err());
}
