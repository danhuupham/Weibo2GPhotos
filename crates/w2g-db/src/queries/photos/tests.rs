use rusqlite::Connection;

use super::cursor::{NEWEST_ORDER_REV, newest_keyset};
use crate::values::rev_f64_bits;

use super::*;

#[test]
fn oldest_note_first_page_only_reads_the_requested_index_window() {
    let mut conn = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO albums(album_num,name) VALUES (1,'Album');
             INSERT INTO users(uid,album_num) VALUES ('u',1);
             WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<10000)
             INSERT INTO photos(uid,pid,post_id,taken_ts,note_fold)
             SELECT 'u',printf('p%05d',n),'post',n,'synthetic note' FROM ids;
             ANALYZE;",
    )
    .unwrap();
    let mut callbacks = 0;
    conn.progress_handler(
        100,
        Some(move || {
            callbacks += 1;
            callbacks >= 80
        }),
    )
    .unwrap();
    let got = query_photos_with_cursor(
        &conn,
        &PhotoFilterParams {
            q: Some("note:"),
            order: PhotoSortOrder::Oldest,
            page: 1,
            per_page: 21,
            ..Default::default()
        },
        Some(10_000),
        None,
    )
    .unwrap()
    .page;
    assert_eq!((got.total, got.items.len()), (10_000, 21));
    assert_eq!(got.items[0].pid, "p00001");
    assert_eq!(got.items[20].pid, "p00021");
}

#[test]
fn oldest_substring_pages_keep_dated_ties_and_matching_null_tail() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO photos(uid,pid,post_id,taken_ts,note_fold) VALUES
               ('a','z','p',2,'red'),('b','a','p',2,'red'),('b','c','p',2,'red'),
               ('a','other','p',1,'blue'),('a','n','p',NULL,'red'),
               ('b','n','p',NULL,'red'),('a','skip','p',NULL,NULL);",
    )
    .unwrap();
    for (page, expected) in [
        (1, vec![("b", "c"), ("b", "a")]),
        (2, vec![("a", "z"), ("a", "n")]),
        (3, vec![("b", "n")]),
    ] {
        let got = query_photos_with_cursor(
            &conn,
            &PhotoFilterParams {
                q: Some("rEd"),
                order: PhotoSortOrder::Oldest,
                page,
                per_page: 2,
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap()
        .page;
        assert_eq!(got.total, 5);
        assert_eq!(
            got.items
                .iter()
                .map(|p| (p.uid.as_str(), p.pid.as_str()))
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn deep_newest_page_stays_scoped_across_ties_and_the_null_partition() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO albums(album_num, name) VALUES(1, 'Album');
             INSERT INTO users(uid, album_num) VALUES('a',1),('b',1);
             INSERT INTO photos(uid,pid,post_id,taken_ts) VALUES
               ('a','z','post',3),('b','z','post',3),('a','a','post',2),
               ('b','b','post',2),('a','n','post',NULL),('b','n','post',NULL),
               ('other','hidden','post',2);",
    )
    .unwrap();
    let filter = PhotoFilterParams {
        album: Some("Album"),
        page: 2,
        per_page: 3,
        ..Default::default()
    };
    let jump = query_photos_with_cursor(&conn, &filter, None, None).unwrap();
    let first =
        query_photos_with_cursor(&conn, &PhotoFilterParams { page: 1, ..filter }, None, None)
            .unwrap();
    let next = query_photos_with_cursor(
        &conn,
        &filter,
        Some(6),
        Some(PhotoCursorHint {
            direction: PhotoCursorDirection::After,
            key: &first.boundary.unwrap().last,
        }),
    )
    .unwrap();
    for result in [jump, next] {
        let ids: Vec<_> = result
            .page
            .items
            .iter()
            .map(|p| (p.uid.as_str(), p.pid.as_str(), p.album_name.as_deref()))
            .collect();
        assert_eq!(
            ids,
            [
                ("b", "b", Some("Album")),
                ("a", "n", Some("Album")),
                ("b", "n", Some("Album"))
            ]
        );
    }
}

#[test]
fn first_sorted_page_fills_from_the_second_partition() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO photos(uid,pid,post_id,taken_ts,uploaded_ms,score_sort) VALUES
               ('u','dated','post',1,1000,1),('u','null','post',NULL,NULL,NULL);",
    )
    .unwrap();
    for order in [
        PhotoSortOrder::Oldest,
        PhotoSortOrder::Score,
        PhotoSortOrder::Uploads,
    ] {
        let filter = PhotoFilterParams {
            page: 1,
            per_page: 3,
            order,
            ..Default::default()
        };
        let page = query_photos_with_total(&conn, &filter, Some(2)).unwrap();
        assert_eq!(
            page.items
                .iter()
                .map(|p| p.pid.as_str())
                .collect::<Vec<_>>(),
            ["dated", "null"]
        );
    }
}

#[test]
fn deep_next_page_stays_within_a_bounded_sqlite_work_budget() {
    let mut conn = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&conn).unwrap();
    conn.execute_batch(
        "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<10000)
             INSERT INTO photos(uid,pid,post_id,taken_ts)
             SELECT 'u',printf('p%05d',n),'post',n FROM seq;
             ANALYZE;",
    )
    .unwrap();
    // More than enough for a 21-item page, but an index walk through
    // the preceding 9,975 items exceeds this machine-independent budget.
    let mut batches = 0;
    conn.progress_handler(
        1000,
        Some(move || {
            batches += 1;
            batches >= 30
        }),
    )
    .unwrap();
    let key = PhotoCursorKey::Taken {
        rev_taken: rev_f64_bits(Some(26.0)),
        uid: "u".into(),
        pid: "p00026".into(),
    };
    let next = query_photos_with_cursor(
        &conn,
        &PhotoFilterParams {
            page: 476,
            per_page: 21,
            ..Default::default()
        },
        Some(10000),
        Some(PhotoCursorHint {
            direction: PhotoCursorDirection::After,
            key: &key,
        }),
    )
    .unwrap();
    assert_eq!(next.page.items.len(), 21);
    assert_eq!(next.page.items.first().unwrap().pid, "p00025");
    assert_eq!(next.page.items.last().unwrap().pid, "p00005");
}

#[test]
fn known_note_count_limits_a_warm_search_to_the_requested_rows() {
    let mut db = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&db).unwrap();
    db.execute_batch(
        "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<10000)
             INSERT INTO photos(uid,pid,post_id,taken_ts,note_fold)
             SELECT 'u',printf('p%05d',n),'post',n,'synthetic note' FROM ids;
             ANALYZE;",
    )
    .unwrap();
    // A page and its small offset finish comfortably below this bound.
    // Counting every folded substring match again does not.
    db.progress_handler(12_000, Some(|| true)).unwrap();
    let result = query_photos_with_cursor(
        &db,
        &PhotoFilterParams {
            q: Some("note:synth"),
            page: 2,
            per_page: 21,
            ..Default::default()
        },
        Some(10000),
        None,
    )
    .unwrap();
    assert_eq!(result.page.total, 10000);
    assert_eq!(result.page.items.len(), 21);
    assert_eq!(result.page.items[0].pid, "p09979");
}

#[test]
fn a_cached_note_count_never_fabricates_items_in_a_missing_scope_or_page() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO photos(uid,pid,post_id,note_fold) VALUES('u','real','post','example');",
    )
    .unwrap();
    let base = PhotoFilterParams {
        q: Some("note:example"),
        page: 1,
        per_page: 1,
        ..Default::default()
    };
    let valid = query_photos_with_total(&conn, &base, Some(10)).unwrap();
    assert_eq!(valid.items[0].pid, "real");
    for filter in [
        PhotoFilterParams { page: 2, ..base },
        PhotoFilterParams {
            album: Some("unknown"),
            ..base
        },
        PhotoFilterParams {
            status: Some("unknown"),
            ..base
        },
    ] {
        let result = query_photos_with_cursor(&conn, &filter, Some(10), None).unwrap();
        assert!(result.page.items.is_empty());
        assert_eq!(result.page.total, 10);
        assert!(result.boundary.is_none());
    }
}

#[test]
fn previous_page_seeks_directly_to_the_taken_cursor() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::create_fresh(&conn).unwrap();
    conn.execute_batch(
        "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 1000)
             INSERT INTO photos (uid, pid, post_id, taken_ts)
             SELECT 'u', printf('p%04d', n), 'post', n / 2 FROM seq;",
    )
    .unwrap();
    let (predicate, values) =
        newest_keyset(PhotoCursorDirection::Before, Some(490.0), "u", "p0981");
    let mut stmt = conn
        .prepare(&format!(
            "SELECT p.pid FROM photos p WHERE {predicate} ORDER BY {NEWEST_ORDER_REV} LIMIT 21"
        ))
        .unwrap();
    let first: String = stmt
        .query_row(rusqlite::params_from_iter(values), |row| row.get(0))
        .unwrap();
    assert_eq!(first, "p0980");
    assert_eq!(stmt.get_status(rusqlite::StatementStatus::FullscanStep), 0);
}
