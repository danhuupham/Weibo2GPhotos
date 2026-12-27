//! Integration test for embedded application assets.

use weibo2gphotos::assets::W2G_LOGO_PNG;

#[test]
fn test_embedded_logo_asset_is_valid_png() {
    assert!(W2G_LOGO_PNG.len() > 100);
    assert_eq!(
        &W2G_LOGO_PNG[..8],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    );
}
