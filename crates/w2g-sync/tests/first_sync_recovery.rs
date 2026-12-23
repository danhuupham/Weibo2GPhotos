//! Synthetic first-library upload and recovery through the Studio's shared services.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use crate::support::{
        MockMedia, MockRpcBackend, MockWeibo, make_patterned_jpeg, temp_settings_and_db,
    };
    use chrono::DateTime;
    use tempfile::TempDir;
    use w2g_core::config::resolve_albums;
    use w2g_core::config_profiles::{AlbumEntry, MetadataMode, ScreeningMode};
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::{SyncDatabase, db_version_token};
    use w2g_gphotos::rpc::client::GPhotosClient;
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, PhotoActionSummary, PhotoTargetSpec, apply_photo_action_pass_with_sleep,
        apply_photo_cleanup_preview, preview_photo_cleanup,
    };
    use w2g_sync::sync_run::{SyncDeps, run_sync_with_deps};
    use w2g_weibo::models::{ImageWallItem, Post};

    type Target = (String, String);

    fn seed_wall(weibo: &MockWeibo, media: &MockMedia, uid: &str, photos: &[(&str, u8)]) {
        let mut items = Vec::new();
        for &(pid, seed) in photos {
            let post_id = format!("post{pid}");
            items.push(ImageWallItem {
                post_id: post_id.clone(),
                pid_hint: Some(pid.to_owned()),
            });
            let original = format!("https://wx1.sinaimg.cn/large/{pid}.jpg");
            weibo.posts.lock().unwrap().insert(
                post_id.clone(),
                Ok(Post {
                    id: post_id,
                    created_at: Some(
                        DateTime::parse_from_rfc3339("2026-04-01T10:00:00+08:00").unwrap(),
                    ),
                    pic_urls: vec![original.clone()],
                    ..Post::default()
                }),
            );
            let jpg = make_patterned_jpeg(200, 200, seed);
            media.previews.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            media
                .originals
                .lock()
                .unwrap()
                .insert(original, Ok(Some(jpg)));
        }
        weibo
            .wall_pages
            .lock()
            .unwrap()
            .insert(uid.to_owned(), vec![(None, items, None)]);
    }

    fn detail(db: &SyncDatabase, target: &Target) -> w2g_db::PhotoDetail {
        db.query_photo_detail(&target.0, &target.1)
            .unwrap()
            .unwrap()
    }

    fn recover(
        db: &SyncDatabase,
        client: &GPhotosClient,
        kind: PhotoActionKind,
        target: &Target,
    ) -> PhotoActionSummary {
        apply_photo_action_pass_with_sleep(
            "auth=mock",
            &db.db_path,
            Some(client),
            kind,
            &PhotoTargetSpec {
                targets: vec![target.clone()],
                ..Default::default()
            },
            None,
            false,
            None,
            false,
        )
        .unwrap()
    }

    fn review_and_apply(
        db: &SyncDatabase,
        client: &GPhotosClient,
        kind: PhotoActionKind,
        target: &Target,
    ) -> PhotoActionSummary {
        let review = preview_photo_cleanup(&db.db_path, kind, vec![target.clone()]).unwrap();
        assert_eq!(review.actionable_count(), 1);
        assert_eq!(review.items().len(), 1);
        assert_eq!(review.items()[0].uid.as_ref(), Some(&target.0));
        assert_eq!(review.items()[0].pid.as_ref(), Some(&target.1));
        assert_eq!(review.items()[0].dedup_key, detail(db, target).dedup_key);
        apply_photo_cleanup_preview(&db.db_path, "auth=mock", Some(client), review, None, false)
            .unwrap()
    }

    fn check_recovery(
        db: &SyncDatabase,
        client: &GPhotosClient,
        backend: &MockRpcBackend,
        selected: &Target,
        hidden: &Target,
    ) {
        let initial = detail(db, selected);
        let selected_key = initial.dedup_key.unwrap();
        let before_review = db_version_token(&db.db_path);
        let cancelled = preview_photo_cleanup(
            &db.db_path,
            PhotoActionKind::Archive,
            vec![selected.clone()],
        )
        .unwrap();
        assert_eq!(cancelled.actionable_count(), 1);
        drop(cancelled); // Closing a review never sends a mutation.
        assert_eq!(db_version_token(&db.db_path), before_review);
        assert!(backend.archived_keys.lock().unwrap().is_empty());
        assert!(backend.trashed_keys.lock().unwrap().is_empty());

        let archive = review_and_apply(db, client, PhotoActionKind::Archive, selected);
        assert_eq!(archive.applied, 1);
        assert_eq!(detail(db, selected).item.status, "uploaded");
        assert_ne!(
            detail(db, selected).item.last_error,
            initial.item.last_error
        );
        assert!(
            backend.trashed_keys.lock().unwrap().is_empty(),
            "Archive is not Trash"
        );
        let unarchive = recover(db, client, PhotoActionKind::Unarchive, selected);
        assert_eq!(unarchive.applied, 1);
        assert_eq!(
            detail(db, selected).item.last_error,
            initial.item.last_error
        );
        assert_eq!(
            *backend.archived_keys.lock().unwrap(),
            [
                (vec![selected_key.clone()], true),
                (vec![selected_key.clone()], false)
            ]
        );

        let trash = review_and_apply(db, client, PhotoActionKind::Trash, selected);
        assert_eq!(trash.applied, 1);
        assert_eq!(
            backend.trashed_keys.lock().unwrap().as_slice(),
            std::slice::from_ref(&selected_key)
        );
        assert_eq!(detail(db, selected).item.status, "trashed");
        assert_eq!(detail(db, hidden).item.status, "uploaded");

        // A failed provider request must not claim that a photo was restored.
        *backend.restore_error.lock().unwrap() = Some("Synthetic restore unavailable".to_owned());
        let failed = recover(db, client, PhotoActionKind::Restore, selected);
        assert_eq!((failed.applied, failed.failed), (0, 1));
        assert!(
            failed.items[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("Synthetic restore unavailable")
        );
        assert_eq!(detail(db, selected).item.status, "trashed");
        assert!(backend.restored_keys.lock().unwrap().is_empty());

        *backend.restore_error.lock().unwrap() = None;
        let restored = recover(db, client, PhotoActionKind::Restore, selected);
        assert_eq!((restored.applied, restored.failed), (1, 0));
        assert_eq!(*backend.restored_keys.lock().unwrap(), [selected_key]);
        assert_eq!(detail(db, selected).item.status, "uploaded");
        assert_eq!(detail(db, hidden).item.status, "uploaded");
    }

    #[test]
    fn first_scoped_sync_leaves_cleanup_and_recovery_explicit() {
        let home = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(home.path(), vec![]);
        // Match the new-library example policy; do not enable any automatic cleanup.
        settings.scoped = true;
        settings.screening.mode = ScreeningMode::AllPhotos;
        settings.metadata_mode = MetadataMode::Preserve;
        assert!(!settings.safety.trash_displaced_duplicates);
        assert!(
            settings
                .search_trash
                .effective_scheduled_cleanup()
                .is_none()
        );

        for (name, uid) in [("First album", "1001"), ("Other album", "2002")] {
            db.albums
                .create_album_entry(&AlbumEntry::new(name, vec![uid.into()]))
                .unwrap();
            assert!(db.albums.get_album_id(name).unwrap().is_none());
        }
        let saved = db
            .albums
            .list_configured_albums()
            .unwrap()
            .into_iter()
            .map(|album| (album.name, album.uids))
            .collect::<Vec<_>>();
        settings.albums = resolve_albums(&saved, Some("First album"), None).unwrap();
        assert_eq!(
            settings.albums,
            vec![("First album".to_owned(), vec!["1001".to_owned()])]
        );
        let backend = Arc::new(MockRpcBackend::default());
        let client = MockRpcBackend::client(Arc::clone(&backend));
        client
            .verify_album_destination("first-verified-id")
            .unwrap();
        let number = db
            .albums
            .album_num_for_name("First album")
            .unwrap()
            .unwrap();
        db.albums
            .bind_empty_primary(number, "First album", "first-verified-id")
            .unwrap();

        let weibo = Arc::new(MockWeibo::default());
        let media = Arc::new(MockMedia::default());
        seed_wall(&weibo, &media, "1001", &[("first1", 13), ("first2", 149)]);
        seed_wall(&weibo, &media, "2002", &[("other1", 85)]);

        let stats = run_sync_with_deps(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::<MockWeibo>::clone(&weibo),
                gp_client: Arc::clone(&client),
                media,
                face_filter: None,
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            Some(1),
            false,
        )
        .unwrap();
        assert_eq!(stats.uploaded, 2);
        assert_eq!(weibo.wall_calls.load(Ordering::SeqCst), 1);
        assert!(db.query_photo_detail("2002", "other1").unwrap().is_none());
        assert!(db.albums.get_album_id("Other album").unwrap().is_none());
        assert!(backend.created_albums.lock().unwrap().is_empty());
        let checked = backend.checked_album_ids.lock().unwrap();
        assert!(!checked.is_empty() && checked.iter().all(|id| id == "first-verified-id"));
        drop(checked);
        let additions = backend.added_to_album.lock().unwrap();
        assert_eq!(
            additions.iter().map(|(_, keys)| keys.len()).sum::<usize>(),
            2
        );
        assert!(additions.iter().all(|(id, _)| id == "first-verified-id"));
        drop(additions);
        assert!(backend.trashed_keys.lock().unwrap().is_empty());
        assert!(backend.archived_keys.lock().unwrap().is_empty());

        check_recovery(
            &db,
            &client,
            &backend,
            &("1001".into(), "first1".into()),
            &("1001".into(), "first2".into()),
        );
    }
}
