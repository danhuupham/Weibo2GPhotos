//! Shared action glyphs and the Studio's selectively extended Kit asset source.

use gpui::{AssetSource, SharedString};
use gpui_component::IconName;
use gpui_kit_assets::{Assets, IconName as Lucide};
use std::borrow::Cow;

// Repeated commands share these meanings; unique navigation and status icons
// can use Kit's IconName directly.
pub const REFRESH: IconName = IconName::RefreshCw;
pub const COPY: IconName = IconName::Copy;
pub const OPEN_PATH: IconName = IconName::FolderOpen;
pub const START_SYNC: IconName = IconName::Play;
pub const INSPECT_PLAN: IconName = IconName::FileText;
pub const ENTER_FULLSCREEN: IconName = IconName::Maximize;
pub const EXIT_FULLSCREEN: IconName = IconName::Minimize;

// These Lucide glyphs are outside Kit's default component bundle. The same
// named asset serves both a command and its corresponding destination.
pub const AGENT: Lucide = Lucide::MessagesSquare;
pub const ACTIVITY: Lucide = Lucide::Activity;
pub const STOP: Lucide = Lucide::CircleStop;
pub const TRASH: Lucide = Lucide::Trash;
pub const ARCHIVE: Lucide = Lucide::Archive;
pub const UNARCHIVE: Lucide = Lucide::ArchiveRestore;
pub const RESTORE: Lucide = Lucide::RotateCcw;
pub const CLEAR_FILTERS: Lucide = Lucide::FunnelX;

gpui_kit_assets::icon_assets!(
    ExtraIcons,
    [
        Activity,
        MessagesSquare,
        CircleStop,
        Trash,
        Archive,
        ArchiveRestore,
        RotateCcw,
        FunnelX
    ]
);

/// Kit's default bundle, extended with only the additional Studio glyphs in use.
/// Use the asset path directly so GPUI can reuse its SVG cache.
#[derive(Clone, Copy, Default)]
pub struct StudioAssets;

impl AssetSource for StudioAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(svg) => Ok(Some(svg)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut icons = Assets.list(path)?;
        icons.extend(ExtraIcons.list(path)?);
        Ok(icons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::IconNamed as _;
    use std::collections::BTreeSet;

    #[test]
    fn repeated_commands_resolve_their_semantic_kit_glyphs() {
        for (icon, expected) in [
            (REFRESH, "icons/refresh-cw.svg"),
            (COPY, "icons/copy.svg"),
            (OPEN_PATH, "icons/folder-open.svg"),
            (START_SYNC, "icons/play.svg"),
            (INSPECT_PLAN, "icons/file-text.svg"),
            (ENTER_FULLSCREEN, "icons/maximize.svg"),
            (EXIT_FULLSCREEN, "icons/minimize.svg"),
        ] {
            let path = icon.path();
            assert_eq!(path.as_ref(), expected);
            let svg = StudioAssets.load(&path).unwrap().unwrap();
            assert!(matches!(svg, Cow::Borrowed(bytes) if bytes.starts_with(b"<svg")));
            assert_eq!(svg.as_ref(), Assets.load(&path).unwrap().unwrap().as_ref());
        }
        // Enter/exit are opposite corner arrows, not native caption controls.
        assert_ne!(ENTER_FULLSCREEN.path(), IconName::WindowMaximize.path());
        assert_ne!(EXIT_FULLSCREEN.path(), IconName::WindowRestore.path());
        assert_ne!(EXIT_FULLSCREEN.path(), IconName::WindowMinimize.path());
    }

    #[test]
    fn composed_assets_add_only_the_named_lucide_glyphs_to_the_default_bundle() {
        let mut expected = BTreeSet::new();
        for (icon, path) in [
            (AGENT, "icons/messages-square.svg"),
            (ACTIVITY, "icons/activity.svg"),
            (STOP, "icons/circle-stop.svg"),
            (TRASH, "icons/trash.svg"),
            (ARCHIVE, "icons/archive.svg"),
            (UNARCHIVE, "icons/archive-restore.svg"),
            (RESTORE, "icons/rotate-ccw.svg"),
            (CLEAR_FILTERS, "icons/funnel-x.svg"),
        ] {
            assert_eq!(icon.path().as_ref(), path);
            assert!(expected.insert(path.to_owned()));
            let svg = StudioAssets.load(path).unwrap().unwrap();
            assert!(matches!(svg, Cow::Borrowed(bytes) if bytes.starts_with(b"<svg")));
            assert_eq!(
                svg.as_ref(),
                ExtraIcons.load(path).unwrap().unwrap().as_ref()
            );
        }
        let paths = |source: &dyn AssetSource| {
            source
                .list("icons/")
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        let extra = paths(&ExtraIcons);
        let defaults = paths(&Assets);
        assert_eq!(extra.into_iter().collect::<BTreeSet<_>>(), expected);
        assert!(defaults.iter().all(|path| !expected.contains(path)));
        let composed = paths(&StudioAssets);
        assert_eq!(composed.len(), defaults.len() + expected.len());
        assert_eq!(
            composed.into_iter().collect::<BTreeSet<_>>(),
            defaults
                .into_iter()
                .chain(expected)
                .collect::<BTreeSet<_>>()
        );
        // Preserve the default source's empty and unknown-path behavior.
        assert!(StudioAssets.load("").unwrap().is_none());
        assert!(StudioAssets.load("icons/not-a-lucide-glyph.svg").is_err());
        assert!(ExtraIcons.load("icons/delete.svg").unwrap().is_none());
    }
}
