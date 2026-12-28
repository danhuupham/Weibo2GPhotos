#[test]
fn count_years_sums_duplicate_years() {
    assert_eq!(
        count_years(&[2020, 2019, 2020, 2021, 2020]),
        [(2019, 1), (2020, 3), (2021, 1)].into_iter().collect()
    );
}

#[test]
fn plain_split_rejects_uploaded_years_outside_every_shard() {
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_db::ReadOnlyDb;

    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["u1".to_owned()])]);
    let db_path = db.db_path.clone();
    db.albums.set_album_id("Alb", "primary").unwrap();
    db.albums
        .upsert_album_shard("Alb", 2020, 2022, "shard-2020", true)
        .unwrap();

    let mut records = Vec::new();
    let mut posts = Vec::new();
    let mut post_ids = Vec::new();
    for (year, prefix) in [(2010, "old"), (2011, "mid")] {
        for i in 0..4 {
            let pid = format!("{prefix}_{i}");
            let post_id = format!("post_{prefix}_{i}");
            let mut rec = PhotoRecord::new(pid, post_id.clone(), PhotoStatus::Uploaded);
            rec.taken_ts = Some(display_year_start_unix_secs(year).unwrap() as f64 + 100.0);
            rec.media_key = Some(format!("mk-{prefix}-{i}"));
            records.push(rec);
            posts.push(PostRecord::new(post_id.clone()));
            post_ids.push(post_id);
        }
    }
    db.photos
        .record_batch_sync("u1", 1, &post_ids, &records, Some("Alb"), &posts)
        .unwrap();
    drop(db);

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let err = plan_album_split_ro(&ro, "Alb", 4, false).unwrap_err();
    assert!(
        matches!(err, w2g_sync::maint::MaintError::Validation(_)),
        "unexpected error: {err}"
    );
    assert!(err.to_string().contains("--rebalance"));
    // The promoted rebalance plan covers the previously unsharded years.
    let promoted = plan_album_split_ro(&ro, "Alb", 4, true).unwrap().unwrap();
    assert!(
        promoted
            .new_shards
            .iter()
            .any(|s| s.start_year <= 2010 && s.end_year >= 2010)
    );
}

#[test]
fn year_shard_planner_packs_ranges_and_edge_cases() {
    let (shards, rem) = plan_year_ranges(
        "Album Mẫu",
        &[
            (2015, 2_000),
            (2018, 4_000),
            (2021, 5_000),
            (2022, 6_000),
            (2024, 5_000),
            (2025, 4_000),
        ],
        18_000,
    )
    .unwrap();
    // Pack target is 2/3 of the 18k trigger (12k): the shard stops at 2021.
    assert_eq!(shards.len(), 1);
    assert_eq!(shards[0].start_year, 2015);
    assert_eq!(shards[0].end_year, 2021);
    assert_eq!(shards[0].title, "Album Mẫu 2015\u{2013}2021");
    assert_eq!(shards[0].count, 11_000);
    assert_eq!(rem, 15_000);

    let (single, rem_single) = plan_year_ranges("Artist", &[(2022, 5), (2025, 2)], 6).unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].title, "Artist 2022");
    assert_eq!(rem_single, 2);

    let (multi, rem_multi) = plan_year_ranges(
        "Artist",
        &[(2019, 12_000), (2020, 8_000), (2021, 8_000), (2025, 5_000)],
        18_000,
    )
    .unwrap();
    assert_eq!(multi.len(), 2);
    assert_eq!(multi[0].title, "Artist 2019");
    assert_eq!(multi[1].title, "Artist 2020");
    assert_eq!(rem_multi, 13_000);

    let (multi_40k, rem_40k) = plan_year_ranges(
        "Artist",
        &[
            (2019, 12_000),
            (2020, 12_000),
            (2021, 12_000),
            (2025, 4_000),
        ],
        18_000,
    )
    .unwrap();
    assert_eq!(multi_40k.len(), 2);
    assert_eq!(multi_40k[0].title, "Artist 2019");
    assert_eq!(multi_40k[1].title, "Artist 2020");
    assert_eq!(rem_40k, 16_000);

    let (only_one_year, rem_one) = plan_year_ranges("Artist", &[(2025, 19_000)], 18_000).unwrap();
    assert_eq!(only_one_year, Vec::new());
    assert_eq!(rem_one, 19_000);
}

#[test]
fn year_shard_drift_detector_flags_old_years_and_full_shards() {
    let shards = [(2024, 2025)];
    assert!(!shard_layout_needs_rebalance(
        &shards,
        &BTreeMap::from([(2024, 7_728), (2025, 5_757), (2026, 4_870)]),
        18_000,
    ));
    assert!(shard_layout_needs_rebalance(
        &shards,
        &BTreeMap::from([(2023, 6_508), (2024, 7_728), (2025, 5_757)]),
        18_000,
    ));
    assert!(shard_layout_needs_rebalance(
        &shards,
        &BTreeMap::from([(2024, 18_000), (2025, 5_757)]),
        18_000,
    ));
    assert!(!shard_layout_needs_rebalance(
        &[],
        &BTreeMap::from([(2023, 6_508)]),
        18_000,
    ));
    let multi = [(2015, 2018), (2020, 2022)];
    assert!(!shard_layout_needs_rebalance(
        &multi,
        &BTreeMap::from([(2015, 1_000), (2018, 1_000), (2020, 1_000), (2023, 1_000)]),
        18_000,
    ));
    // 2019 falls in the gap between shards and now lands in primary.
    assert!(shard_layout_needs_rebalance(
        &multi,
        &BTreeMap::from([(2015, 1_000), (2019, 500), (2020, 1_000)]),
        18_000,
    ));
    // A year equal to a shard boundary is covered, not drift.
    assert!(!shard_layout_needs_rebalance(
        &shards,
        &BTreeMap::from([(2024, 1_000), (2025, 1_000), (2026, 1_000)]),
        18_000,
    ));
    // A single-year shard at/over threshold cannot be split further (years are
    // atomic packing units), so it is not drift — flagging it re-enqueues a
    // repair that rebuilds the identical layout forever.
    let single = [(2017, 2017)];
    assert!(!shard_layout_needs_rebalance(
        &single,
        &BTreeMap::from([(2017, 18_127), (2018, 13_685)]),
        18_000,
    ));
    assert!(!shard_layout_needs_rebalance(
        &single,
        &BTreeMap::from([(2017, 18_000)]),
        18_000,
    ));
    // Same when the single-year shard is not first (previous_end counting).
    assert!(!shard_layout_needs_rebalance(
        &[(2015, 2016), (2018, 2018)],
        &BTreeMap::from([(2015, 1_000), (2016, 1_000), (2018, 18_127)]),
        18_000,
    ));
    // The same count spread over a multi-year shard still re-plans differently.
    assert!(shard_layout_needs_rebalance(
        &[(2017, 2018)],
        &BTreeMap::from([(2017, 18_127), (2018, 1_000)]),
        18_000,
    ));
}
