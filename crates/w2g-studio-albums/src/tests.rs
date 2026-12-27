use super::{AlbumPreview, scoped_sync_request};
use crate::state::matches_query;
use crate::view::review_dialog::preview_summary;
use w2g_core::text::vietnamese_fold;
use w2g_desktop::types::{AlbumConfigDto, AlbumOverrides};
use w2g_studio_core::locale::message;

#[test]
fn selected_request_resolves_one_exact_album_but_a_global_request_does_not() {
    let configured = vec![
        ("Ảnh".to_owned(), vec!["123456".to_owned()]),
        ("Archive".to_owned(), vec!["123457".to_owned()]),
        ("Ảnh,Archive".to_owned(), vec!["123458".to_owned()]),
    ];
    for invalid in ["Ảnh,Archive", "", " Ảnh"] {
        assert!(scoped_sync_request(invalid).is_err());
    }
    let request = scoped_sync_request("Ảnh").expect("select one exact configured album");
    assert_eq!(request.album.as_deref(), Some("Ảnh"));
    assert_eq!(
        w2g_core::config::resolve_albums(
            &configured,
            request.album.as_deref(),
            request.uids.as_deref()
        )
        .expect("resolve exactly one album"),
        vec![("Ảnh".to_owned(), vec!["123456".to_owned()])],
    );
    assert_eq!(
        w2g_core::config::resolve_albums(&configured, None, None)
            .expect("resolve all configured albums"),
        configured
    );
}

#[test]
fn preview_distinguishes_no_parsed_entries_from_entries_missing_a_photo_id() {
    let name = "Fixture";
    let no_entries = message(
        "“{}” · No readable entries on the first wall page for any saved source.",
        &[&name],
    );
    assert_eq!(preview_summary(name, AlbumPreview::default()), no_entries);
    let unknown = preview_summary(
        name,
        AlbumPreview {
            unknown: 1,
            ..AlbumPreview::default()
        },
    );
    assert_ne!(unknown, no_entries);
    assert!(unknown.contains('1'));
}

#[test]
fn roster_matches_accented_title_han_and_uid_without_changing_name() {
    let album = AlbumConfigDto {
        name: "Ảnh sự kiện".to_owned(),
        han: Some("示例".to_owned()),
        uids: vec!["123456".to_owned()],
        overrides: AlbumOverrides::default(),
    };
    for input in ["ANH SU KIEN", "sự kiện", "示例", "3456"] {
        assert!(matches_query(&album, &vietnamese_fold(input)));
    }
    assert!(!matches_query(&album, "absent"));
    assert_eq!(album.name, "Ảnh sự kiện");
}
