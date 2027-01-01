use super::*;
use gpui_component::IconName;

#[test]
fn routes_keep_photo_filters_and_album_status_uses_the_albums_tab() {
    assert_eq!(Workspace::AlbumStatus.tab(), Workspace::Albums);
    let album = "Ảnh Đà Lạt, 2026".to_owned();
    let route = StudioRoute::PhotosAlbum(album.clone());
    assert_eq!(route.workspace(), Workspace::Photos);
    assert_eq!(route, StudioRoute::PhotosAlbum(album));
    assert_eq!(
        StudioRoute::SelectAlbum("Ảnh".into()).workspace(),
        Workspace::Albums
    );
}

#[test]
fn dashboard_badges_embed_svg_bytes_without_the_builders_asset_tree() {
    use gpui::AssetSource as _;
    use gpui_component::IconNamed as _;
    use std::borrow::Cow;
    use w2g_studio_core::icons::StudioAssets;

    for icon in [
        IconName::CircleCheck,
        IconName::Inbox,
        IconName::TriangleAlert,
    ] {
        let path = icon.path();
        let svg = StudioAssets
            .load(&path)
            .unwrap()
            .unwrap_or_else(|| panic!("missing Dashboard icon {path}"));
        // RustEmbed returns owned bytes when it reads the builder's Cargo registry.
        assert!(
            matches!(svg, Cow::Borrowed(bytes) if bytes.starts_with(b"<svg")),
            "Dashboard icon {path} must be embedded SVG data"
        );
    }
}
