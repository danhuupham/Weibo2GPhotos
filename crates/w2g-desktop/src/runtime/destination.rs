//! Read-only access and cover observation for the saved, focused destination. Never binds or repairs.
use super::DesktopRuntime;
use std::{path::Path, time::Duration};
use w2g_core::credentials::{
    CredentialKey, ResolvedCredential, credential_generation, resolve_credential_with,
};
use w2g_db::ReadOnlyDb;
use w2g_gphotos::{
    error::{RpcError, is_auth_failure},
    rpc::client::GPhotosClient,
};

/// Evidence from a point-in-time, read-only check. Unknown is not evidence of deletion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestinationProbeResult {
    Readable,
    CoverMatches,
    CoverDiffers,
    AuthRequired,
    /// Back off on 429 or a 503 carrying a valid Retry-After.
    RateLimited(Duration),
    Unavailable,
    Changed,
}

impl DesktopRuntime {
    /// Check only the exact saved slot. Never create, rebind, mutate or enumerate albums.
    pub fn probe_saved_destination(
        &self,
        album: &str,
        album_num: u32,
        slot: Option<i32>,
        remote_id: &str,
        expected_cover_id: Option<&str>,
    ) -> DestinationProbeResult {
        if self.inner.config.require_live().is_err() || self.inner.lookup_stop.is_set() {
            return DestinationProbeResult::Unavailable;
        }
        let store = self.inner.credentials.as_ref();
        let credentials = || {
            let generation = credential_generation();
            let entry = resolve_credential_with(CredentialKey::GpAuthData, store)
                .map_err(|_| DestinationProbeResult::Unavailable)?;
            Ok((generation, entry))
        };
        inspect_with(
            self.db_path(),
            (album, album_num),
            slot,
            remote_id,
            expected_cover_id,
            credentials,
            |auth| {
                #[cfg(all(feature = "test-support", debug_assertions))]
                let fixture = self.fixture_gphotos_client(auth);
                #[cfg(not(all(feature = "test-support", debug_assertions)))]
                let fixture: Option<GPhotosClient> = None;
                let client = match fixture {
                    Some(client) => client,
                    None => GPhotosClient::new(auth, "", "", None)?,
                };
                client.inspect_album_destination(remote_id)
            },
        )
    }
}

fn inspect_with(
    path: &Path,
    (album, number): (&str, u32),
    slot: Option<i32>,
    id: &str,
    expected_cover_id: Option<&str>,
    credentials: impl Fn() -> Result<(u64, ResolvedCredential), DestinationProbeResult>,
    request: impl FnOnce(&str) -> Result<Option<String>, RpcError>,
) -> DestinationProbeResult {
    use DestinationProbeResult as Probe;
    let read = || {
        ReadOnlyDb::open_for(path, "destination-check")
            .and_then(|db| db.destination_probe_snapshot(album, number, slot, id))
            .map_err(|_| Probe::Unavailable)
            .and_then(|value| value.ok_or(Probe::Changed))
    };
    let before = match read() {
        Ok(target) => target,
        Err(result) => return result,
    };
    // The displayed row may have changed between queueing and starting this worker.
    // Never report evidence for a different receipt under the UI's original key.
    if before.applied_cover_id.as_deref() != expected_cover_id {
        return Probe::Changed;
    }
    let before_key = match credentials() {
        Ok(key) => key,
        Err(result) => return result,
    };
    let Some(remote) = before_key
        .1
        .value
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(request)
    else {
        return Probe::AuthRequired;
    };
    // Throttling applies to future requests even if this observation became stale meanwhile.
    if let Err(RpcError::HttpStatus {
        status,
        retry_after,
        ..
    }) = &remote
    {
        let requested_delay = retry_after.filter(|secs| secs.is_finite() && *secs >= 0.);
        // A headerless or malformed 503 is an ordinary unavailable observation.
        // A valid Retry-After on 503 is a temporary service-wide request restriction.
        if *status == 429 || (*status == 503 && requested_delay.is_some()) {
            let delay = requested_delay
                .map(|secs| Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX))
                .unwrap_or(Duration::ZERO)
                .max(Duration::from_secs(60));
            return Probe::RateLimited(delay);
        }
    }
    let after_key = match credentials() {
        Ok(key) => key,
        Err(result) => return result,
    };
    if before_key != after_key {
        return Probe::Changed;
    }
    match read() {
        Ok(after) if before != after => return Probe::Changed,
        Err(result) => return result,
        Ok(_) => {}
    }
    match remote {
        Ok(observed) => match (before.applied_cover_id, observed) {
            (Some(expected), Some(actual)) if actual == expected => Probe::CoverMatches,
            (Some(_), Some(_)) => Probe::CoverDiffers,
            _ => Probe::Readable,
        },
        Err(err) if is_auth_failure(&err) || matches!(err, RpcError::InvalidAuthData(_)) => {
            Probe::AuthRequired
        }
        Err(_) => Probe::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tempfile::tempdir;
    use w2g_core::credentials::CredentialSource;
    use w2g_db::{SyncDatabase, db_version_token};

    fn saved_credential() -> Result<(u64, ResolvedCredential), DestinationProbeResult> {
        Ok((
            1,
            ResolvedCredential {
                value: Some("synthetic".into()),
                source: CredentialSource::Explicit,
            },
        ))
    }

    #[cfg(feature = "demo")]
    #[test]
    fn offline_demo_refuses_destination_checks_before_database_or_credentials() {
        let tmp = tempdir().unwrap();
        let runtime = DesktopRuntime::demo(tmp.path(), w2g_db::demo::Scenario::Empty);
        assert_eq!(
            runtime.probe_saved_destination("A", 1, None, "dest", None),
            DestinationProbeResult::Unavailable
        );
    }

    #[test]
    fn primary_and_shard_compare_only_their_own_applied_remote_photo_receipt() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("fixture.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let name = "Synthetic";
        db.albums
            .upsert_album_preserving_metadata(None, name, None, vec!["1".into()])
            .unwrap();
        db.albums.set_album_id(name, "primary").unwrap();
        db.albums
            .upsert_album_shard(name, 2015, 2019, "old", false)
            .unwrap();
        let num = ReadOnlyDb::open(&path)
            .unwrap()
            .album_num_for_name(name)
            .unwrap()
            .unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("INSERT INTO album_covers(album_num,start_year,uid,pid,media_key,applied_album_id,applied_cover_id,applied_at) VALUES (?1,?2,'1','p','local_media_key','primary','confirmed_photo_id','2026-01-01')",
            (num, i32::MIN)).unwrap();
        let version = db_version_token(&path);
        let check = |slot, remote_id, observed: Option<&str>| {
            inspect_with(
                &path,
                (name, num),
                slot,
                remote_id,
                slot.is_none().then_some("confirmed_photo_id"),
                saved_credential,
                |_| Ok(observed.map(str::to_owned)),
            )
        };
        assert_eq!(
            check(None, "primary", Some("confirmed_photo_id")),
            DestinationProbeResult::CoverMatches
        );
        assert_eq!(
            check(None, "primary", Some("local_media_key")),
            DestinationProbeResult::CoverDiffers
        );
        assert_eq!(
            check(None, "primary", None),
            DestinationProbeResult::Readable
        );
        assert_eq!(
            check(Some(2015), "old", Some("confirmed_photo_id")),
            DestinationProbeResult::Readable
        );
        assert_eq!(
            check(Some(2015), "primary", None),
            DestinationProbeResult::Changed
        );
        assert_eq!(db_version_token(&path), version);

        // A failed or incomplete receipt must be interpreted identically by the UI and worker.
        for (applied_at, error, cover_id) in [
            (
                Some("2026-01-01"),
                Some("apply failed"),
                Some("confirmed_photo_id"),
            ),
            (None, None, Some("confirmed_photo_id")),
            (Some(" "), None, Some("confirmed_photo_id")),
            (Some("2026-01-01"), None, Some(" ")),
        ] {
            conn.execute(
                "UPDATE album_covers SET applied_at=?1,last_error=?2,applied_cover_id=?3 WHERE album_num=?4",
                rusqlite::params![applied_at, error, cover_id, num],
            ).unwrap();
            let ro = ReadOnlyDb::open(&path).unwrap();
            assert_eq!(
                ro.query_album_covers(Some(num)).unwrap()[0].confirmed_cover_receipt(),
                None,
            );
            assert_eq!(
                ro.destination_probe_snapshot(name, num, None, "primary")
                    .unwrap()
                    .unwrap()
                    .applied_cover_id,
                None,
            );
            assert_eq!(
                inspect_with(
                    &path,
                    (name, num),
                    None,
                    "primary",
                    None,
                    saved_credential,
                    |_| Ok(Some("confirmed_photo_id".into())),
                ),
                DestinationProbeResult::Readable,
            );
        }
    }

    #[test]
    fn reject_changed_cover_receipt_before_request() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("fixture.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        db.albums
            .upsert_album_preserving_metadata(None, "A", None, vec!["1".into()])
            .unwrap();
        db.albums.set_album_id("A", "dest").unwrap();
        let num = ReadOnlyDb::open(&path)
            .unwrap()
            .album_num_for_name("A")
            .unwrap()
            .unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("INSERT INTO album_covers(album_num,start_year,uid,pid,media_key,applied_album_id,applied_cover_id,applied_at) VALUES (?1,?2,'1','p','local_media_key','dest','first','2026-01-01')", (num, i32::MIN)).unwrap();
        let expected = ReadOnlyDb::open(&path)
            .unwrap()
            .destination_probe_snapshot("A", num, None, "dest")
            .unwrap()
            .unwrap()
            .applied_cover_id;
        // Another job finishes after Studio captures its request, before it starts.
        conn.execute(
            "UPDATE album_covers SET applied_cover_id='second' WHERE album_num=?1",
            [num],
        )
        .unwrap();
        let version = db_version_token(&path);
        for receipt in [expected.as_deref(), None] {
            assert_eq!(
                inspect_with(
                    &path,
                    ("A", num),
                    None,
                    "dest",
                    receipt,
                    || panic!("stale request must be rejected before resolving credentials"),
                    |_| panic!("stale receipt must not be contacted"),
                ),
                DestinationProbeResult::Changed,
            );
        }
        assert_eq!(
            inspect_with(
                &path,
                ("A", num),
                None,
                "dest",
                Some("second"),
                saved_credential,
                |_| Ok(Some("second".into())),
            ),
            DestinationProbeResult::CoverMatches,
        );
        assert_eq!(db_version_token(&path), version);
    }

    #[test]
    fn identity_or_credentials_changed_during_read_discard_result_and_block_wrong_target() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("fixture.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        db.albums
            .upsert_album_preserving_metadata(None, "A", None, vec!["1".into()])
            .unwrap();
        db.albums.set_album_id("A", "dest").unwrap();
        let num = ReadOnlyDb::open(&path)
            .unwrap()
            .album_num_for_name("A")
            .unwrap()
            .unwrap();
        let wrong = inspect_with(
            &path,
            ("A", num),
            None,
            "wrong",
            None,
            saved_credential,
            |_| panic!("unbound ID must not be contacted"),
        );
        assert_eq!(wrong, DestinationProbeResult::Changed);
        let rev = Cell::new(1);
        let rotated = inspect_with(
            &path,
            ("A", num),
            None,
            "dest",
            None,
            || {
                let (_, key) = saved_credential()?;
                Ok((rev.get(), key))
            },
            |_| {
                rev.set(2);
                Ok(None)
            },
        );
        assert_eq!(rotated, DestinationProbeResult::Changed);
        let changed = inspect_with(
            &path,
            ("A", num),
            None,
            "dest",
            None,
            saved_credential,
            |_| {
                db.albums.set_album_id("A", "replacement").unwrap();
                Ok(Some("stale".into()))
            },
        );
        assert_eq!(changed, DestinationProbeResult::Changed);
    }

    #[test]
    fn rate_limit_survives_changed_binding_and_credentials() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("fixture.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        db.albums
            .upsert_album_preserving_metadata(None, "A", None, vec!["1".into()])
            .unwrap();
        let num = ReadOnlyDb::open(&path)
            .unwrap()
            .album_num_for_name("A")
            .unwrap()
            .unwrap();
        for (status, retry_after, expected) in [
            (429, Some(300.), Duration::from_secs(300)),
            (429, Some(f64::MAX), Duration::MAX),
            (429, Some(-1.), Duration::from_secs(60)),
            (429, Some(f64::NAN), Duration::from_secs(60)),
            (429, None, Duration::from_secs(60)),
            (503, Some(300.), Duration::from_secs(300)),
            (503, Some(f64::MAX), Duration::MAX),
            (503, Some(0.), Duration::from_secs(60)),
        ] {
            db.albums.set_album_id("A", "dest").unwrap();
            let rev = Cell::new(1);
            assert_eq!(
                inspect_with(
                    &path,
                    ("A", num),
                    None,
                    "dest",
                    None,
                    || Ok((rev.get(), saved_credential()?.1)),
                    |_| {
                        rev.set(2);
                        db.albums.set_album_id("A", "replacement").unwrap();
                        Err(RpcError::HttpStatus {
                            status,
                            url: String::new(),
                            body: String::new(),
                            retry_after,
                        })
                    },
                ),
                DestinationProbeResult::RateLimited(expected),
            );
        }
    }

    #[test]
    fn transient_missing_and_authentication_responses_do_not_erase_bindings() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("fixture.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        db.albums
            .upsert_album_preserving_metadata(None, "A", None, vec!["1".into()])
            .unwrap();
        db.albums.set_album_id("A", "dest").unwrap();
        let ro = ReadOnlyDb::open(&path).unwrap();
        let num = ro.album_num_for_name("A").unwrap().unwrap();
        let version = db_version_token(&path);
        let absent = inspect_with(
            &path,
            ("A", num),
            None,
            "dest",
            None,
            || Ok((0, ResolvedCredential::default())),
            |_| panic!("must not request without credentials"),
        );
        assert_eq!(absent, DestinationProbeResult::AuthRequired);
        for (status, retry_after, result) in [
            (401, None, DestinationProbeResult::AuthRequired),
            (404, None, DestinationProbeResult::Unavailable),
            (500, Some(300.), DestinationProbeResult::Unavailable),
            (503, None, DestinationProbeResult::Unavailable),
            (503, Some(-1.), DestinationProbeResult::Unavailable),
            (503, Some(f64::NAN), DestinationProbeResult::Unavailable),
            (
                503,
                Some(300.),
                DestinationProbeResult::RateLimited(Duration::from_secs(300)),
            ),
            (
                429,
                Some(123.),
                DestinationProbeResult::RateLimited(Duration::from_secs(123)),
            ),
        ] {
            let calls = Cell::new(0);
            assert_eq!(
                inspect_with(
                    &path,
                    ("A", num),
                    None,
                    "dest",
                    None,
                    saved_credential,
                    |_| {
                        calls.set(calls.get() + 1);
                        Err(RpcError::HttpStatus {
                            status,
                            url: String::new(),
                            body: String::new(),
                            retry_after,
                        })
                    },
                ),
                result
            );
            assert_eq!(calls.get(), 1);
        }
        assert_eq!(db_version_token(&path), version);
        assert_eq!(ro.get_album_id("A").unwrap().as_deref(), Some("dest"));
    }
}
