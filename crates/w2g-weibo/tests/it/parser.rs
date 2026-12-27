use serde_json::json;
use std::collections::BTreeMap;
use w2g_weibo::{
    User, VerificationKind, WeiboError, clean_html_text, parse_followers_count_str, parse_post_str,
    parse_user_search_html, parse_user_search_str, parse_user_str, parse_weibo_datetime,
};

#[test]
fn clean_html_text_preserves_breaks_emoticons_and_unescapes() {
    let raw = r#"Hello &amp; welcome<br/>Line 2 <a href="https://weibo.com">#Tag#</a>"#;
    assert_eq!(clean_html_text(Some(raw)), "Hello & welcome\nLine 2 #Tag#");
    assert_eq!(
        clean_html_text(Some("爱你 <3 今天也很开心 >_<")),
        "爱你 <3 今天也很开心 >_<"
    );
    assert_eq!(
        clean_html_text(Some("Para 1<br/><br/>Para 2<br><br><br>Para 3")),
        "Para 1\n\nPara 2\n\nPara 3"
    );
    assert_eq!(
        clean_html_text(Some("心情美丽的一天~ \u{200b}\u{200b}\u{200b}")),
        "心情美丽的一天~"
    );
    assert_eq!(
        clean_html_text(Some("Hello \u{200b}world&#x200b;")),
        "Hello world"
    );
    assert_eq!(clean_html_text(None), "");
}

#[test]
fn clean_html_text_handles_html5_entities_emoticons_nested_tags_and_gt_in_attrs() {
    // Full HTML5 entity decoding beyond the old 19 hardcoded entities
    assert_eq!(
        clean_html_text(Some(
            "Love &hearts; go &rarr; price &euro;10 / &yen;100 &copy; &#169; &#x1F600;"
        )),
        "Love ♥ go → price €10 / ¥100 © © 😀"
    );
    // Encoded tags remain literal text (never re-parsed as HTML) and unknown entities stay literal
    assert_eq!(
        clean_html_text(Some("&lt;b&gt;literal&lt;/b&gt; &unknownentity;")),
        "<b>literal</b> &unknownentity;"
    );
    // Attributes containing `>` and deeply nested tags
    assert_eq!(
        clean_html_text(Some(
            r#"<div><span>Start <a title="1 > 0" href="https://weibo.com"><b>bold</b></a></span><!-- ignored --> end</div>"#
        )),
        "Start bold end"
    );
    // Emoticon `<img>` extraction with `>` in sibling attributes, single/double quotes, and non-emoticon filtering
    assert_eq!(
        clean_html_text(Some(
            r#"Hi <img title="x > y" alt="[心]" src="a.png"/><img alt='[doge]' src='b.png'/><img alt="plain photo" src="c.png"/><img alt="[]" src="d.png"/><img alt="[a][b]" src="e.png"/>!"#
        )),
        "Hi [心][doge]!"
    );
    // Plain-text fast path (no `<` or `&`) still strips zero-width spaces and normalizes CRLF/whitespace/blank runs
    assert_eq!(
        clean_html_text(Some(
            "  Line \t\x0B\x0C 1\u{200b}  \r\n\r\n\r\n  Line   2 \r\n"
        )),
        "Line 1\n\nLine 2"
    );
}

#[test]
fn parse_weibo_datetime_handles_weibo_iso_naive_and_invalid() {
    let parsed = parse_weibo_datetime(Some("Wed Nov 18 12:52:20 +0800 2026")).expect("valid");
    assert_eq!(parsed.to_rfc3339(), "2026-11-18T12:52:20+08:00");

    let iso = parse_weibo_datetime(Some("2026-11-18T12:52:20+08:00")).expect("iso");
    assert_eq!(iso.to_rfc3339(), "2026-11-18T12:52:20+08:00");

    let naive = parse_weibo_datetime(Some("2026-11-18T12:52:20")).expect("naive");
    assert_eq!(naive.to_rfc3339(), "2026-11-18T12:52:20+08:00");

    let pre_epoch = parse_weibo_datetime(Some("1969-12-31T00:00:00")).expect("pre-epoch");
    assert_eq!(pre_epoch.to_rfc3339(), "1969-12-31T00:00:00+08:00");
    assert!(pre_epoch.timestamp() < 0);

    let aware = parse_weibo_datetime(Some("2026-11-18T12:52:20-05:00")).expect("aware");
    assert_eq!(aware.to_rfc3339(), "2026-11-18T12:52:20-05:00");

    assert_eq!(parse_weibo_datetime(Some("not-a-date")), None);
    assert_eq!(parse_weibo_datetime(Some("")), None);
    assert_eq!(parse_weibo_datetime(Some("   \t ")), None);
    assert_eq!(parse_weibo_datetime(None), None);
}

#[test]
fn post_timestamp_wire_contract_preserves_offsets_and_autosi_precision() {
    use w2g_weibo::models::Post;

    for (raw, wire, durable) in [
        (
            "1970-01-01T00:00:00.1Z",
            "1970-01-01T00:00:00.100Z",
            "1970-01-01T00:00:00.100+00:00",
        ),
        (
            "1970-01-01T08:00:00.1234+08:00",
            "1970-01-01T08:00:00.123400+08:00",
            "1970-01-01T08:00:00.123400+08:00",
        ),
        (
            "1969-12-31T18:29:59.123456789-05:30",
            "1969-12-31T18:29:59.123456789-05:30",
            "1969-12-31T18:29:59.123456789-05:30",
        ),
        (
            "1970-01-01T00:00:00.000+00:00",
            "1970-01-01T00:00:00Z",
            "1970-01-01T00:00:00+00:00",
        ),
        (
            "1970-01-01",
            "1970-01-01T00:00:00+08:00",
            "1970-01-01T00:00:00+08:00",
        ),
    ] {
        let post = Post {
            created_at: parse_weibo_datetime(Some(raw)),
            ..Post::default()
        };
        let serialized = serde_json::to_value(&post).unwrap();
        assert_eq!(serialized["created_at"], wire, "{raw}");
        assert_eq!(post.created_at.unwrap().to_rfc3339(), durable, "{raw}");
        assert_eq!(serde_json::from_value::<Post>(serialized).unwrap(), post);
    }
    assert_eq!(
        serde_json::to_value(Post::default()).unwrap()["created_at"],
        serde_json::Value::Null
    );
}

#[test]
fn archive_parser_legacy_serde_and_rfc2822_edges() {
    use w2g_weibo::models::Post;

    // The persisted JSON reader is historically more relaxed than the
    // public offset timestamp parser.
    for (raw, canonical) in [
        ("+10000-01-01T00:00:00Z", "+10000-01-01T00:00:00Z"),
        ("-0001-01-01T00:00:00Z", "-0001-01-01T00:00:00Z"),
        ("1970-1-1T0:0:0UTC", "1970-01-01T00:00:00Z"),
        ("1970-01-01t00:00:00z", "1970-01-01T00:00:00Z"),
        ("1970-01-01t00:00:00+0000", "1970-01-01T00:00:00Z"),
        ("1970-1-1t0:0:0+0000", "1970-01-01T00:00:00Z"),
        ("2012-12-12T12 :12:12Z", "2012-12-12T12:12:12Z"),
        ("2012-12-12T12: 12:12Z", "2012-12-12T12:12:12Z"),
        ("2012-12-12T12:12 :12Z", "2012-12-12T12:12:12Z"),
        ("2012-12-12T12 :12:12−05:30", "2012-12-12T12:12:12-05:30"),
        ("2012 -12-12T12:12:12Z", "2012-12-12T12:12:12Z"),
        ("2012- 12-12T12:12:12Z", "2012-12-12T12:12:12Z"),
        ("2012-12-12T12:12:12 UTC", "2012-12-12T12:12:12Z"),
        ("1-1-1T0:0:0Z", "0001-01-01T00:00:00Z"),
    ] {
        let mut value = serde_json::to_value(Post::default()).unwrap();
        value["created_at"] = serde_json::json!(raw);
        let post = serde_json::from_value::<Post>(value).unwrap();
        assert_eq!(
            serde_json::to_value(post).unwrap()["created_at"],
            canonical,
            "{raw}"
        );
    }

    for raw in [
        "2012-12-12 T12:12:12Z",
        "2012-12-12T12:12:12 .123Z",
        "2012-12-12T12:12:12. 123Z",
        "2012-12-12T12:12:12+000000",
        "2012-12-12T12:12:12+00:00:00",
        "2012-12-12T12:12:12+24:00",
        "2012-12-12T12:12:12 UT",
        "2012-12-12T12:12:12Z[UTC]",
        "10000-01-01T00:00:00Z",
    ] {
        let mut value = serde_json::to_value(Post::default()).unwrap();
        value["created_at"] = serde_json::json!(raw);
        assert!(serde_json::from_value::<Post>(value).is_err(), "{raw}");
    }

    for raw in ["1970-01-01t00:00:00+0000", "2012-12-12T12 :12:12Z"] {
        assert_eq!(
            w2g_core::datetime::parse_offset_datetime(raw),
            None,
            "{raw}"
        );
    }

    for (raw, canonical) in [
        ("1 Jan 10000 00:00:00 +0000", "+10000-01-01T00:00:00+00:00"),
        ("1 Jan 2020 00:00:00 A", "2020-01-01T00:00:00+00:00"),
        ("1 Jan 2020 00:00:00 EST", "2020-01-01T00:00:00-05:00"),
        (
            "1 Jan 2020 00:00:00 GMT (comment)",
            "2020-01-01T00:00:00+00:00",
        ),
        (
            "1 Jan 2020 00:00:00 GMT (a) (b)",
            "2020-01-01T00:00:00+00:00",
        ),
        (
            r"1 Jan 2020 00:00:00 GMT (nested (a) \) x) (b)",
            "2020-01-01T00:00:00+00:00",
        ),
        (
            "1\u{a0}Jan\u{a0}2020\u{a0}00:00:00\u{a0}GMT",
            "2020-01-01T00:00:00+00:00",
        ),
        ("Wed,1 Jan 2020 00:00:00 GMT", "2020-01-01T00:00:00+00:00"),
        ("1 Jan 2020 00: 00:00 GMT", "2020-01-01T00:00:00+00:00"),
    ] {
        assert_eq!(
            parse_weibo_datetime(Some(raw)).unwrap().to_rfc3339(),
            canonical,
            "{raw}"
        );
    }
    for raw in [
        "1 Jan 2020 00:00:00 XYZ",
        "1 Jan 2020 00:00:00 UTC",
        "1 Jan 2020 00:00:00 J",
        "Wed , 1 Jan 2020 00:00:00 GMT",
        "Tue, 1 Jan 2020 00:00:00 GMT",
        "1 Jan 2020 00:00: 00 GMT",
        "1 Jan 2020 00:00:00 GMT (a) trailing",
        "1 Jan 2020 00:00:00 GMT (unbalanced",
        "1 Jan 2020 00:00:00 +2400",
        "10000-01-01T00:00:00+00:00",
        "1970-01-01T00:00:00+00:00:00",
    ] {
        assert_eq!(parse_weibo_datetime(Some(raw)), None, "{raw}");
    }
}

#[test]
fn parse_followers_count_str_handles_suffixes_and_overflow_guards() {
    assert_eq!(parse_followers_count_str("42"), 42);
    assert_eq!(parse_followers_count_str("1,478"), 1478);
    assert_eq!(parse_followers_count_str("146.3万"), 1_463_000);
    assert_eq!(parse_followers_count_str("1.2亿"), 120_000_000);
    assert_eq!(parse_followers_count_str("5千"), 5000);
    assert_eq!(parse_followers_count_str("-5"), 0);
    assert_eq!(parse_followers_count_str("3.6"), 4);
    assert_eq!(parse_followers_count_str("unknown"), 0);
    assert_eq!(parse_followers_count_str(","), 0);
    assert_eq!(parse_followers_count_str("  "), 0);
    assert_eq!(parse_followers_count_str(&"9".repeat(400)), 0);
    assert_eq!(
        parse_followers_count_str(&format!("1{}亿", "0".repeat(305))),
        0
    );
}

#[test]
fn parse_post_handles_mixed_video_expansion_and_live_photos() {
    let mblog = json!({
        "idstr": "1000000000000001",
        "mblogid": "SynthBid1",
        "user": {"idstr": "1000000001", "id": 1_000_000_001},
        "created_at": "Thu Nov 12 22:03:19 +0800 2026",
        "text": "Full <b>caption</b> text",
        "text_raw": "Ignored raw fallback",
        "isLongText": true,
        "source": "<a href=\"#\">iPhone</a>",
        "pic_ids": ["vid_pid_1", "pic_1", "pic_gif", "pic_bad_clip", "pic_10", "../bad"],
        "pic_infos": {
            "pic_bad_clip": {
                "pic_id": "pic_bad_clip",
                "type": "livephoto",
                "largest": {"url": "https://wx2.sinaimg.cn/large/pic_bad_clip.jpg"},
                "large": {"url": "https://wx2.sinaimg.cn/orj960/pic_bad_clip.jpg"},
                "video": "https://evil.example/clip.mov",
                "fid": "fid_bad_fallback",
            },
            "vid_pid_1": {
                "pic_id": "vid_pid_1",
                "type": "video",
                "largest": {"url": "https://wx1.sinaimg.cn/large/vid_pid_1.jpg"},
            },
            "pic_1": {
                "pic_id": "pic_1",
                "type": "livephoto",
                "large": {"url": "https://wx1.sinaimg.cn/orj960/pic_1.jpg"},
                "largest": {"url": "https://wx1.sinaimg.cn/large/pic_1.jpg"},
                "video": "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Fa.mov&Expires=1795491539&ssig=abc&KID=unistore,video",
                "fid": "ignored_when_video_valid",
            },
            "pic_gif": {
                "pic_id": "pic_gif",
                "type": "gif",
                "largest": {"url": "https://wx1.sinaimg.cn/large/pic_gif.gif"},
                "video": "https://g.us.sinaimg.cn/o0/gif_mp4_ignored.mp4?label=gif_mp4",
            },
            "pic_evil": {
                "pic_id": "pic_evil",
                "type": "pic",
                "largest": {"url": "https://evil.example/large/pic_evil.jpg"},
            },
        },
    })
    .to_string();

    let post = parse_post_str(&mblog).expect("parse post");
    assert_eq!(post.id, "1000000000000001");
    assert_eq!(post.bid, "SynthBid1");
    assert_eq!(post.user_id, "1000000001");
    assert_eq!(post.text, "Full caption text");
    assert_eq!(post.source, "iPhone");
    assert!(post.is_original);
    assert!(post.is_long_text);
    assert_eq!(
        post.pic_urls,
        vec![
            "https://wx1.sinaimg.cn/large/pic_1.jpg",
            "https://wx1.sinaimg.cn/large/pic_gif.gif",
            "https://wx2.sinaimg.cn/large/pic_bad_clip.jpg",
            "https://wx1.sinaimg.cn/large/pic_10.jpg",
        ]
    );
    let expected_live = BTreeMap::from([
        (
            "pic_1".to_owned(),
            "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Fa.mov"
                .to_owned(),
        ),
        (
            "pic_bad_clip".to_owned(),
            "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Ffid_bad_fallback.mov"
                .to_owned(),
        ),
    ]);
    assert_eq!(post.live_photo_urls, expected_live);
}

#[test]
fn parse_post_handles_mix_media_info_and_edge_cases() {
    let mblog = json!({
        "idstr": "1000000000000001",
        "mblogid": "RsMix1",
        "text": "",
        "text_raw": "Mixed post body\u{200b}",
        "pic_ids": ["pic_mix_1", "vid_only_1"],
        "mix_media_info": {
            "items": [
                {"type": "video", "id": "vid_only_1", "data": {"pic_id": "vid_cover_1"}},
                {
                    "type": "pic",
                    "id": "pic_mix_1",
                    "data": {
                        "pic_id": "pic_mix_1",
                        "type": "livephoto",
                        "largest": {"url": "https://wx3.sinaimg.cn/large/pic_mix_1.jpg"},
                        "video": "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2F.mov",
                        "fid": "mix_fid_1",
                    },
                },
            ]
        },
    })
    .to_string();
    let post = parse_post_str(&mblog).expect("parse mix");
    assert_eq!(post.id, "1000000000000001");
    assert_eq!(post.bid, "RsMix1");
    assert_eq!(post.text, "Mixed post body");
    assert_eq!(
        post.pic_urls,
        vec!["https://wx3.sinaimg.cn/large/pic_mix_1.jpg"]
    );
    assert_eq!(
        post.live_photo_urls,
        BTreeMap::from([(
            "pic_mix_1".to_owned(),
            "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Fmix_fid_1.mov"
                .to_owned(),
        )])
    );

    // Repost & missing/unsafe id
    let repost =
        parse_post_str(&json!({"mid": "99", "retweeted_status": {"id": "1"}}).to_string()).unwrap();
    assert_eq!(repost.id, "99");
    assert!(!repost.is_original);
    assert!(matches!(
        parse_post_str(&json!({"text": "no id"}).to_string()).unwrap_err(),
        WeiboError::Parse { .. }
    ));
    for bad_id in ["../secret", "123/456", "post 1", "post.1", r"a\b"] {
        assert!(matches!(
            parse_post_str(&json!({"id": bad_id, "text": "hi"}).to_string()).unwrap_err(),
            WeiboError::Parse { .. }
        ));
    }
}

#[test]
fn parse_post_rejects_malformed_pic_urls_and_accepts_legacy_width_suffix() {
    let malformed = json!({
        "id": "malformed_pics_1",
        "pic_infos": {
            "safe_pid_1": {"pic_id": "safe_pid_1", "url": "https://wx1.sinaimg.cn/"},
            "safe_pid_2": {"pic_id": "safe_pid_2", "largest": {"url": "https://wx2.sinaimg.cn/large/bad.dotted.jpg"}},
            "safe_pid_3": {"pic_id": "safe_pid_3", "largest": {"url": "https://wx3.sinaimg.cn/large/..jpg"}},
        },
        "pic_ids": ["safe_pid_1", "safe_pid_2", "safe_pid_3"],
    })
    .to_string();
    let post = parse_post_str(&malformed).expect("malformed fallback");
    assert_eq!(
        post.pic_urls,
        vec![
            "https://wx1.sinaimg.cn/large/safe_pid_1.jpg",
            "https://wx1.sinaimg.cn/large/safe_pid_2.jpg",
            "https://wx1.sinaimg.cn/large/safe_pid_3.jpg",
        ]
    );

    let legacy_url = "https://ss5.sinaimg.cn/large/001SyntheticPid000001&690";
    let legacy = json!({
        "id": "legacy_post_1",
        "pic_infos": {
            "001SyntheticPid000001": {
                "pic_id": "001SyntheticPid000001",
                "largest": {"url": legacy_url},
            },
        },
        "pic_ids": ["001SyntheticPid000001"],
    })
    .to_string();
    assert_eq!(parse_post_str(&legacy).unwrap().pic_urls, vec![legacy_url]);
}

#[test]
fn parse_user_search_and_html_extract_and_deduplicate() {
    let user = parse_user_str(
        &json!({
            "id": 1_000_000_001_u64,
            "screen_name": "Artist",
            "followers_count": "146.3万",
            "following": true,
            "verified_reason": "Actor",
            "description": "Bio",
        })
        .to_string(),
    )
    .expect("parse user");
    assert_eq!(
        user,
        User {
            id: "1000000001".into(),
            screen_name: "Artist".into(),
            followers_count: 1_463_000,
            following: true,
            verification: VerificationKind::None,
            verified_reason: "Actor".into(),
            description: "Bio".into(),
        }
    );

    assert_eq!(
        parse_user_str(&json!({"id": "1", "verified": true, "verified_type": 7}).to_string())
            .unwrap()
            .verification,
        VerificationKind::Org
    );
    assert_eq!(
        parse_user_str(&json!({"id": "3", "verified": true, "verified_type": 0}).to_string())
            .unwrap()
            .verification,
        VerificationKind::Personal
    );
    assert_eq!(
        parse_user_str(&json!({"id": "4", "verified": false, "verified_type": 7}).to_string())
            .unwrap()
            .verification,
        VerificationKind::None
    );
    assert_eq!(
        parse_user_str(&json!({"id": "6", "verified": true, "verified_type": true}).to_string())
            .unwrap()
            .verification,
        VerificationKind::Personal
    );

    let search = parse_user_search_str(
        &json!({
            "data": {
                "users": [
                    {"idstr": "1", "id": 1, "screen_name": "One", "followers_count": "10"},
                    {"id": 1, "screen_name": "Duplicate"},
                    {"id": 2, "screen_name": "Two", "followers_count": "2万"},
                ]
            }
        })
        .to_string(),
    )
    .expect("parse search");
    assert_eq!(search.len(), 2);
    assert_eq!(search[0].id, "1");
    assert_eq!(search[1].followers_count, 20_000);

    let html_doc = r#"
        <div class="card card-user-b s-brt1">
            <div class="avator"><a href="//weibo.com/u/1000000001">img</a></div>
            <div class="info">
                <div><a href="//weibo.com/u/1000000001" class="name" target="_blank">示例艺人HT</a></div>
                <p>示例艺人影视签约演员</p>
                <p><span class="s-nobr">粉丝：146.2万</span></p>
            </div>
            <div class="btn"><button uid=1000000001>关注</button></div>
        </div>
        <div class="card card-user-b">
            <div class="info">
                <div><a class="name other" href="https://weibo.com/u/1000000001?refer=1">Dup</a></div>
                <p><span class="s-nobr">粉丝：9</span></p>
            </div>
            <div class="btn"></div>
        </div>
        <div class="card card-user-b">
            <div class="info">
                <div><a class="name" href="//weibo.com/u/1000000002">示例艺人</a></div>
                <p>关注：12 粉丝：1,478 微博：90</p>
                <p>简介：Actor bio &amp; notes</p>
            </div>
            <div class="btn"></div>
        </div>
        <div class="card card-user-b">
            <div class="info">
                <div><a class="other" href="//weibo.com/u/999">MissingNameClass</a></div>
            </div>
            <div class="btn"></div>
        </div>
    "#;
    let html_users = parse_user_search_html(html_doc);
    assert_eq!(
        html_users,
        vec![
            User {
                id: "1000000001".into(),
                screen_name: "示例艺人HT".into(),
                followers_count: 1_462_000,
                verified_reason: "示例艺人影视签约演员".into(),
                ..Default::default()
            },
            User {
                id: "1000000002".into(),
                screen_name: "示例艺人".into(),
                followers_count: 1478,
                description: "Actor bio & notes".into(),
                ..Default::default()
            },
        ]
    );
}
