struct WatchMockWeibo {
    wall_calls: std::sync::atomic::AtomicUsize,
    follow_calls: std::sync::atomic::AtomicUsize,
    posts: Mutex<std::collections::HashMap<String, Result<Post, WeiboError>>>,
    feed_pages:
        Mutex<std::collections::HashMap<Option<String>, w2g_weibo::models::FeedTimelinePage>>,
}

impl w2g_sync::ports::WeiboClientOps for WatchMockWeibo {
    fn get_image_wall(
        &self,
        _uid: &str,
        _since_id: Option<&str>,
    ) -> Result<w2g_weibo::models::ImageWallPage, WeiboError> {
        self.wall_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(w2g_weibo::models::ImageWallPage::default())
    }

    fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
        self.posts
            .lock()
            .unwrap()
            .get(post_id)
            .cloned()
            .unwrap_or_else(|| Err(WeiboError::network("transient timeout")))
    }

    fn get_user_by_uid(&self, uid: &str) -> Result<w2g_weibo::models::User, WeiboError> {
        Ok(w2g_weibo::models::User {
            id: uid.to_owned(),
            screen_name: format!("U-{uid}"),
            ..w2g_weibo::models::User::default()
        })
    }

    fn supports_feed_discovery(&self) -> bool {
        true
    }

    fn get_feed_groups(&self) -> Result<Vec<w2g_weibo::models::FeedGroup>, WeiboError> {
        Ok(vec![w2g_weibo::models::FeedGroup {
            gid: "110001234567890".to_owned(),
            list_id: "110001234567890".to_owned(),
            title: "最新微博".to_owned(),
            uid: None,
        }])
    }

    fn get_group_timeline(
        &self,
        _list_id: &str,
        max_id: Option<&str>,
        _count: usize,
    ) -> Result<w2g_weibo::models::FeedTimelinePage, WeiboError> {
        Ok(self
            .feed_pages
            .lock()
            .unwrap()
            .get(&max_id.map(str::to_owned))
            .cloned()
            .unwrap_or_default())
    }

    fn fetch_followed_uids(
        &self,
        _wanted: &HashSet<String>,
        _stop_event: Option<&StopEvent>,
    ) -> Result<HashSet<String>, WeiboError> {
        self.follow_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(HashSet::new())
    }
}

fn build_watch_mock_weibo() -> std::sync::Arc<WatchMockWeibo> {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use w2g_weibo::models::{FeedPostSummary, FeedTimelinePage};

    Arc::new(WatchMockWeibo {
        wall_calls: AtomicUsize::new(0),
        follow_calls: AtomicUsize::new(0),
        posts: Mutex::new(HashMap::from([(
            "500010".to_owned(),
            Ok(Post {
                id: "500010".to_owned(),
                bid: "BidNew".to_owned(),
                user_id: "u_cfg".to_owned(),
                text: "Fresh post".to_owned(),
                created_at: Some(dt("2026-12-02T18:10:00+08:00")),
                is_original: true,
                pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_watch_1.jpg".to_owned()],
                ..Post::default()
            }),
        )])),
        feed_pages: Mutex::new(HashMap::from([(
            None,
            FeedTimelinePage {
                items: vec![
                    FeedPostSummary {
                        post_id: "500012".to_owned(),
                        numeric_id: Some(500_012),
                        uid: "u_extra_followed".to_owned(),
                        created_ts: Some(1_796_206_300),
                        is_original: true,
                        has_photos: true,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "500011".to_owned(),
                        numeric_id: Some(500_011),
                        uid: "u_cfg".to_owned(),
                        created_ts: Some(1_796_206_250),
                        is_original: false,
                        has_photos: true,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "500010".to_owned(),
                        numeric_id: Some(500_010),
                        uid: "u_cfg".to_owned(),
                        created_ts: Some(1_796_206_200),
                        is_original: true,
                        has_photos: true,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "499990".to_owned(),
                        numeric_id: Some(499_990),
                        uid: "u_other".to_owned(),
                        created_ts: Some(1_796_200_000),
                        is_original: true,
                        has_photos: true,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "499980".to_owned(),
                        numeric_id: Some(499_980),
                        uid: "u_other".to_owned(),
                        created_ts: Some(1_796_199_000),
                        is_original: true,
                        has_photos: true,
                        is_pinned_or_promoted: false,
                    },
                ],
                next_max_id: None,
            },
        )])),
    })
}

struct LateWatchFixture {
    _dir: TempDir,
    db_path: std::path::PathBuf,
    uids: HashSet<String>,
    albums: w2g_sync::discovery::watch::UidAlbumMap,
    weibo: std::sync::Arc<WatchMockWeibo>,
    now: i64,
}

impl LateWatchFixture {
    fn seeded() -> Self {
        use w2g_sync::discovery::watch::{
            WatchPollRequest, build_uid_to_album_map, commit_watch_batch,
            fetch_watch_posts_details, poll_watch_feed,
        };

        let dir = TempDir::new().unwrap();
        let albums = vec![("Album A".to_owned(), vec!["u_cfg".to_owned()])];
        let (settings, db) = temp_settings_and_db(dir.path(), albums);
        db.albums
            .upsert_album_preserving_metadata(None, "Album A", None, vec!["u_cfg".to_owned()])
            .unwrap();
        db.albums
            .set_album_id("Album A", "fixture-bound-album")
            .unwrap();
        let weibo = build_watch_mock_weibo();
        let uids = HashSet::from(["u_cfg".to_owned()]);
        let poll = poll_watch_feed(
            &WatchPollRequest {
                weibo: weibo.as_ref(),
                cfg: &w2g_sync::discovery::feed::FeedDiscoveryConfig::default(),
                configured_uids: &uids,
                watermark: None,
                stop_event: None,
                sleep_enabled: false,
                wall_page_delay: 0.0,
            },
            &mut None,
            |uid, post_id| db.discovery.is_post_known(uid, post_id),
        )
        .unwrap()
        .unwrap();
        let details =
            fetch_watch_posts_details(weibo.as_ref(), &poll.new_posts, None, false).unwrap();
        let now = dt("2026-12-02T18:11:00+08:00").timestamp();
        let albums = build_uid_to_album_map(&settings.albums);
        let commit = commit_watch_batch(
            &db,
            WatchBatch {
                discovered: &details.posts,
                rechecked: &[],
                now,
            },
            &albums,
            Some((110_001_234_567_890, 500_010, now - 60)),
        )
        .unwrap();
        assert_eq!(commit.photos_inserted, 1);
        Self {
            _dir: dir,
            db_path: db.db_path.clone(),
            uids,
            albums,
            weibo,
            now,
        }
    }

    fn db(&self) -> w2g_db::SyncDatabase {
        w2g_db::SyncDatabase::open(&self.db_path).unwrap()
    }

    fn due(&self, now: i64) -> Vec<w2g_db::watch_rechecks::WatchRecheck> {
        w2g_db::ReadOnlyDb::open(&self.db_path)
            .unwrap()
            .due_watch_rechecks(&self.uids, now, 3)
            .unwrap()
    }

    fn detail(&self, value: Result<Post, WeiboError>) {
        self.weibo
            .posts
            .lock()
            .unwrap()
            .insert("500010".to_owned(), value);
    }

    fn apply(&self, now: i64) -> w2g_sync::discovery::watch::WatchCommitOutcome {
        use w2g_sync::discovery::watch::{WatchBatch, commit_watch_batch, fetch_watch_rechecks};

        let updates =
            fetch_watch_rechecks(self.weibo.as_ref(), self.due(now), None, false, |ticket| {
                Ok(self.db().discovery.claim_watch_recheck(ticket, now)?)
            })
            .unwrap();
        commit_watch_batch(
            &self.db(),
            WatchBatch {
                discovered: &[],
                rechecked: &updates,
                now,
            },
            &self.albums,
            None,
        )
        .unwrap()
    }
}
