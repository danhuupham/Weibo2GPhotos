//! Additional Lucide glyphs used by the shell outside Kit's default bundle.

use gpui::AssetSource as _;
use gpui_component::Icon;
use gpui_kit_assets::IconName;

gpui_kit_assets::icon_assets!(ShellIcons, [Activity, CircleStop, Trash]);

pub(crate) fn embedded_icon(name: IconName) -> Option<Icon> {
    let svg = ShellIcons.load(&name.path()).ok()??;
    Some(Icon::empty().data(&svg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    #[test]
    fn shell_icons_embed_only_the_requested_lucide_glyphs() {
        for (icon, path) in [
            (IconName::Activity, "icons/activity.svg"),
            (IconName::CircleStop, "icons/circle-stop.svg"),
            (IconName::Trash, "icons/trash.svg"),
        ] {
            assert_eq!(icon.path().as_ref(), path);
            let svg = ShellIcons.load(path).unwrap().unwrap();
            assert!(matches!(svg, Cow::Borrowed(bytes) if bytes.starts_with(b"<svg")));
            assert!(embedded_icon(icon).is_some());
        }
        // Delete renders a backspace key, not the trash bin.
        assert!(embedded_icon(IconName::Delete).is_none());
        assert!(embedded_icon(IconName::WindowMaximize).is_none());
    }
}
