//! First-page wall inventory. No sync runner, Google Photos client or write-capable database.
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use w2g_core::shutdown::StopEvent;
use w2g_db::{DbError, ReadOnlyDb};
use w2g_weibo::{ImageWallPage, WeiboClient, WeiboError};

use super::{BackendError, DesktopRuntime};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::desktop) struct AlbumPreview {
    pub(in crate::desktop) new_ids: usize,
    pub(in crate::desktop) tracked_here: usize,
    pub(in crate::desktop) tracked_elsewhere: usize,
    pub(in crate::desktop) unknown: usize,
}

impl DesktopRuntime {
    /// Offline inspection only: never start a job or use a credential-bearing settings loader.
    pub(in crate::desktop) fn inspect_saved_sync_plan(
        &self,
        selection: Option<(String, Vec<String>)>,
    ) -> Result<w2g_sync::run_plan::SyncRunPlan, BackendError> {
        let args = w2g_core::config::LoadSettingsArgs {
            config: self.inner.config_path.clone(),
            db: self.db_path().to_path_buf(),
            album: selection.as_ref().map(|(name, _)| name.clone()),
            ..Default::default()
        };
        let plan = w2g_sync::run_plan::inspect_sync_plan(
            &args,
            &self.inner.app_home,
            w2g_sync::run_plan::PlanOrigin::Studio,
        )
        .map_err(|error| BackendError::bad_request(error.to_string()))?;
        if let Some((name, sources)) = selection
            && !matches!(plan.albums.as_slice(), [album]
                if !sources.is_empty() && album.local_name == name && album.uids == sources)
        {
            return Err(BackendError::conflict(
                "The saved sources changed. Refresh the album and review it again.",
            ));
        }
        Ok(plan)
    }

    pub(in crate::desktop) fn preview_album(
        &self,
        album: &str,
        sources: &[String],
        cancel: &StopEvent,
    ) -> Result<AlbumPreview, BackendError> {
        self.inner.config.require_live()?;
        let cancelled = || cancel.is_set() || self.inner.lookup_stop.is_set();
        #[cfg(all(test, feature = "gpui-ui-test"))]
        if let Some(first_page) = &self.fixture_first_page {
            return preview_with(self.db_path(), album, sources, cancelled, || {
                Ok(|uid: &str| first_page(uid))
            });
        }
        preview_with(self.db_path(), album, sources, cancelled, || {
            let client = WeiboClient::builder()
                .app_home(&self.inner.app_home)
                .credential_store(Arc::clone(&self.inner.credentials))
                .stop_event(cancel.clone())
                .build()?;
            Ok(move |uid: &str| client.get_image_wall(uid, None))
        })
    }
}

fn check_scope(db: &ReadOnlyDb, name: &str, sources: &[String]) -> Result<(), BackendError> {
    let matches = !sources.is_empty()
        && db
            .list_configured_albums()
            .map_err(|error| read_error(&error))?
            .iter()
            .any(|a| a.name == name && a.uids == sources);
    if !matches {
        return Err(BackendError::conflict(
            "The saved sources changed. Refresh the album and review it again.",
        ));
    }
    Ok(())
}

fn preview_with<F>(
    path: &Path,
    name: &str,
    sources: &[String],
    cancelled: impl Fn() -> bool,
    connect: impl FnOnce() -> Result<F, WeiboError>,
) -> Result<AlbumPreview, BackendError>
where
    F: FnMut(&str) -> Result<ImageWallPage, WeiboError>,
{
    let check = || {
        if cancelled() {
            Err(BackendError::conflict("Preview cancelled."))
        } else {
            Ok(())
        }
    };
    check()?;
    let db = ReadOnlyDb::open_for(path, "album-preview").map_err(|error| read_error(&error))?;
    check_scope(&db, name, sources)?;
    let mut first_page = connect().map_err(|e| provider_error(&e))?;
    let mut counts = AlbumPreview::default();
    for uid in sources {
        check()?;
        let page = first_page(uid).map_err(|e| provider_error(&e))?;
        check()?;
        let mut seen = HashSet::new();
        for item in &page.items {
            let Some(pid) = item.pid_hint.as_deref().filter(|id| !id.is_empty()) else {
                counts.unknown += 1;
                continue;
            };
            if !seen.insert(pid) {
                continue;
            }
            let owners = db
                .query_photo_uids_by_pid(pid)
                .map_err(|error| read_error(&error))?;
            if owners.contains(uid) {
                counts.tracked_here += 1;
            } else if owners.is_empty() {
                counts.new_ids += 1;
            } else {
                counts.tracked_elsewhere += 1;
            }
        }
    }
    check()?;
    check_scope(&db, name, sources)?;
    Ok(counts)
}

fn read_error(error: &DbError) -> BackendError {
    BackendError::internal(error.to_string())
}

fn provider_error(error: &WeiboError) -> BackendError {
    let message = match error {
        WeiboError::Aborted { .. } => "Preview cancelled.",
        WeiboError::LoginRequired { .. } | WeiboError::VisitorRestricted { .. } => {
            "Check your Weibo connection and try the preview again."
        }
        _ => "Could not read the Weibo wall. No preview results are available.",
    };
    BackendError::unavailable(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use w2g_db::{PendingPhoto, SyncDatabase, db_version_token};
    use w2g_weibo::ImageWallItem;

    const ALBUM: &str = "Ảnh";

    fn sources() -> Vec<String> {
        ["101", "102"].map(str::to_owned).to_vec()
    }

    fn fixture(path: &Path) -> Result<SyncDatabase, DbError> {
        let db = SyncDatabase::open(path)?;
        db.albums
            .upsert_album_preserving_metadata(None, ALBUM, None, sources())?;
        for (uid, pid) in [("101", "tracked"), ("999", "shared")] {
            db.discovery.add_pending(
                uid,
                &["9"],
                &[PendingPhoto::new(pid, "9", None, 1, 1)],
                &[],
            )?;
        }
        Ok(db)
    }

    fn page(ids: &[Option<&str>]) -> ImageWallPage {
        ImageWallPage {
            items: ids
                .iter()
                .map(|id| ImageWallItem {
                    post_id: "9".to_owned(),
                    pid_hint: id.map(str::to_owned),
                })
                .collect(),
            next_cursor: Some("do-not-follow".to_owned()),
        }
    }

    #[test]
    fn fresh_saved_profile_preview_does_not_queue_the_first_sync() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let sources = vec!["1001".to_owned()];
        db.albums
            .upsert_album_preserving_metadata(None, "First album", None, sources.clone())
            .unwrap();
        db.albums
            .upsert_album_preserving_metadata(None, "Other album", None, vec!["2002".to_owned()])
            .unwrap();
        let num = db
            .albums
            .album_num_for_name("First album")
            .unwrap()
            .unwrap();
        db.albums
            .bind_empty_primary(num, "First album", "first-verified-id")
            .unwrap();

        let before = db_version_token(&path);
        let calls = RefCell::new(Vec::new());
        let report = preview_with(
            &path,
            "First album",
            &sources,
            || false,
            || {
                Ok(|uid: &str| {
                    calls.borrow_mut().push(uid.to_owned());
                    Ok(page(&[Some("first1"), Some("first2"), None]))
                })
            },
        )
        .unwrap();
        assert_eq!(calls.into_inner(), sources);
        assert_eq!(
            report,
            AlbumPreview {
                new_ids: 2,
                unknown: 1,
                ..AlbumPreview::default()
            }
        );
        assert_eq!(db_version_token(&path), before);
        assert_eq!(db.discovery.count_pending_photos(None).unwrap(), 0);
        assert!(db.query_photo_detail("1001", "first1").unwrap().is_none());
        let expected: [w2g_db::SyncRunRecord; 0] = [];
        assert_eq!(db.runs.get_recent_runs(1).unwrap(), expected);
        assert!(db.albums.get_album_id("Other album").unwrap().is_none());
    }

    #[test]
    fn first_pages_classify_known_and_missing_ids_without_changing_the_library() {
        let tmp = tempfile::tempdir().expect("create isolated preview home");
        let path = tmp.path().join("state.sqlite3");
        let db = fixture(&path).expect("seed test album and tracked photos");
        let before = db_version_token(&path);
        let calls = RefCell::new(Vec::new());
        let report = preview_with(
            &path,
            ALBUM,
            &sources(),
            || false,
            || {
                Ok(|uid: &str| {
                    calls.borrow_mut().push(uid.to_owned());
                    Ok(if uid == "101" {
                        page(&[
                            Some("tracked"),
                            Some("shared"),
                            Some("new"),
                            Some("new"),
                            None,
                        ])
                    } else {
                        page(&[Some("new")])
                    })
                })
            },
        )
        .expect("read both synthetic first pages");
        assert_eq!(calls.into_inner(), sources());
        assert_eq!(
            report,
            AlbumPreview {
                new_ids: 2,
                tracked_here: 1,
                tracked_elsewhere: 1,
                unknown: 1
            }
        );
        assert_eq!(db_version_token(&path), before);
        assert!(
            !db.discovery
                .is_post_known("102", "9")
                .expect("check for a discovery write to source 102")
        );
        assert_eq!(
            db.discovery
                .count_pending_photos(Some("101"))
                .expect("read pending photos for source 101"),
            1
        );
        assert!(
            db.discovery
                .get_feed_watermark()
                .expect("read the feed watermark")
                .is_none()
        );
    }

    #[test]
    fn changed_sources_and_preflight_cancel_never_connect() {
        let tmp = tempfile::tempdir().expect("create isolated preview home");
        let path = tmp.path().join("state.sqlite3");
        let _db = fixture(&path).expect("seed test album and tracked photos");
        let before = db_version_token(&path);
        let connected = Cell::new(false);
        for (expected, cancelled) in [(vec!["101".to_owned()], false), (sources(), true)] {
            let err = preview_with(
                &path,
                ALBUM,
                &expected,
                || cancelled,
                || {
                    connected.set(true);
                    Ok(|_: &str| Ok(ImageWallPage::default()))
                },
            )
            .expect_err("reject stale or cancelled preflight");
            assert_eq!(err.kind, crate::desktop::types::BackendErrorKind::Conflict);
        }
        assert!(!connected.get());
        assert_eq!(db_version_token(&path), before);
    }

    #[test]
    fn cancel_after_one_page_does_not_read_the_next_source_or_return_partial_counts() {
        let tmp = tempfile::tempdir().expect("create isolated preview home");
        let path = tmp.path().join("state.sqlite3");
        let _db = fixture(&path).expect("seed test album and tracked photos");
        let before = db_version_token(&path);
        let stop = StopEvent::new();
        let calls = RefCell::new(Vec::new());
        let err = preview_with(
            &path,
            ALBUM,
            &sources(),
            || stop.is_set(),
            || {
                Ok(|uid: &str| {
                    calls.borrow_mut().push(uid.to_owned());
                    stop.set();
                    Ok(page(&[Some("new")]))
                })
            },
        )
        .expect_err("abort without reading the next source");
        assert_eq!(err.message, "Preview cancelled.");
        assert_eq!(calls.into_inner(), ["101"]);
        assert_eq!(db_version_token(&path), before);
    }

    #[test]
    fn changed_sources_during_the_last_page_reject_completed_counts() {
        let tmp = tempfile::tempdir().expect("create isolated preview home");
        let path = tmp.path().join("state.sqlite3");
        let db = fixture(&path).expect("seed test album and tracked photos");
        let stale = Cell::new(false);
        let err = preview_with(
            &path,
            ALBUM,
            &sources(),
            || false,
            || {
                Ok(|uid: &str| {
                    if uid == "102" {
                        db.albums
                            .upsert_album_preserving_metadata(
                                Some(ALBUM),
                                ALBUM,
                                None,
                                vec!["103".to_owned()],
                            )
                            .expect("change the saved scope in the test fixture");
                        stale.set(true);
                    }
                    Ok(page(&[Some("new")]))
                })
            },
        )
        .expect_err("reject counts after the saved source list changes");
        assert!(stale.get(), "fixture changed the source list");
        assert_eq!(
            err.message,
            "The saved sources changed. Refresh the album and review it again."
        );
        assert!(
            !db.discovery
                .is_post_known("102", "9")
                .expect("check for a discovery write to source 102")
        );
        assert_eq!(
            db.discovery
                .count_pending_photos(Some("102"))
                .expect("read pending photos for source 102"),
            0
        );
    }

    #[test]
    fn auth_failure_is_not_an_empty_or_partial_success() {
        let tmp = tempfile::tempdir().expect("create isolated preview home");
        let path = tmp.path().join("state.sqlite3");
        let _db = fixture(&path).expect("seed test album and tracked photos");
        let before = db_version_token(&path);
        let empty = preview_with(
            &path,
            ALBUM,
            &sources(),
            || false,
            || Ok(|_: &str| Ok(ImageWallPage::default())),
        )
        .expect("read empty synthetic first pages");
        assert_eq!(empty, AlbumPreview::default());
        let err = preview_with(
            &path,
            ALBUM,
            &sources(),
            || false,
            || {
                Ok(|uid: &str| {
                    if uid == "101" {
                        Ok(page(&[Some("new")]))
                    } else {
                        Err(WeiboError::login_required("fake private provider detail"))
                    }
                })
            },
        )
        .expect_err("do not return counts after authentication fails");
        assert_eq!(
            err.message,
            "Check your Weibo connection and try the preview again."
        );
        assert_eq!(db_version_token(&path), before);
    }
}
