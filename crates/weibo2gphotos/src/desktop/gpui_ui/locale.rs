//! Only translate Studio-owned labels. Never feed user data through the catalog.
//!
//! Studio loads its YAML catalogs through `rust-i18n` at the crate root and registers
//! `gpui_component` overrides with `rust_i18n::extend!(gpui_component)` before
//! `gpui_component::init(cx)`.
use std::{borrow::Cow, fmt::Display, sync::Once};

use serde::{Deserialize, Serialize};

use super::theme::language;

const COMPONENT_NAMESPACE_PREFIX: &str = "gpui_component.";

static COMPONENT_EXTENDED: Once = Once::new();

/// Register Studio's `gpui_component` locale overrides once before initializing GPUI Component.
pub(crate) fn extend_component_locales() {
    COMPONENT_EXTENDED.call_once(|| {
        rust_i18n::extend!(gpui_component);
    });
}

#[cfg(test)]
mod test_sync {
    use std::cell::Cell;
    use std::sync::{Mutex, MutexGuard};

    use w2g_core::lock_mutex;

    static COMPONENT_LOCALE_LOCK: Mutex<()> = Mutex::new(());

    thread_local! {
        static OWNS_LOCALE_LOCK: Cell<bool> = const { Cell::new(false) };
    }

    pub(in crate::desktop::gpui_ui) struct ComponentLocaleGuard {
        previous: String,
        _guard: MutexGuard<'static, ()>,
    }

    impl Drop for ComponentLocaleGuard {
        fn drop(&mut self) {
            gpui_component::set_locale(&self.previous);
            OWNS_LOCALE_LOCK.set(false);
        }
    }

    pub(super) fn lock_exclusive() -> ComponentLocaleGuard {
        debug_assert!(
            !OWNS_LOCALE_LOCK.get(),
            "lock_component_locale_for_test is not re-entrant"
        );
        let guard = lock_mutex(&COMPONENT_LOCALE_LOCK);
        OWNS_LOCALE_LOCK.set(true);
        ComponentLocaleGuard {
            previous: gpui_component::locale().to_owned(),
            _guard: guard,
        }
    }

    pub(super) fn set_component_locale(locale: &str) {
        if OWNS_LOCALE_LOCK.get() {
            gpui_component::set_locale(locale);
            return;
        }
        let _guard = lock_mutex(&COMPONENT_LOCALE_LOCK);
        gpui_component::set_locale(locale);
    }
}

/// Sync GPUI Component's global locale with Studio's resolved interface language.
pub(super) fn apply_component_locale(language: Language) {
    let locale = language.resolved().locale_id();
    #[cfg(test)]
    test_sync::set_component_locale(locale);
    #[cfg(not(test))]
    gpui_component::set_locale(locale);
}

#[cfg(test)]
pub(super) fn lock_component_locale_for_test() -> test_sync::ComponentLocaleGuard {
    test_sync::lock_exclusive()
}

// Each row defines a selectable and persistable locale whose catalog lives in
// `crates/weibo2gphotos/locales/<id>.yml` (plus optional `gpui_component` entries in `locales/ui.yml`).
// English uses the source strings; System is a preference, not a catalog.
macro_rules! bundled_languages {
    ($($variant:ident($id:literal, $name:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
        #[serde(rename_all = "lowercase")]
        pub(super) enum Language {
            #[default]
            System,
            En,
            $(#[serde(rename = $id)] $variant,)+
        }

        impl Language {
            pub(super) const CHOICES: &[(Self, &'static str)] = &[
                (Self::System, "System"),
                (Self::En, "English"),
                $((Self::$variant, $name),)+
            ];

            pub(super) const fn locale_id(self) -> &'static str {
                match self {
                    Self::System | Self::En => "en",
                    $(Self::$variant => $id,)+
                }
            }

            pub(super) fn from_locale(locale: &str) -> Self {
                let primary = locale.split(['-', '_', '.', '@']).next().unwrap_or_default();
                $(if primary.eq_ignore_ascii_case($id) { return Self::$variant; })+
                Self::En
            }
        }
    };
}

bundled_languages! {
    Vi("vi", "Tiếng Việt"),
}

impl Language {
    /// Look up a Studio-owned key without changing the active interface language.
    pub(super) fn translate(self, key: &str) -> &str {
        if matches!(self, Self::System | Self::En) || key.starts_with(COMPONENT_NAMESPACE_PREFIX) {
            return key;
        }
        match rust_i18n::t!(key, locale = self.locale_id()) {
            Cow::Borrowed(text) => text,
            // `rust-i18n`'s generated `SimpleBackend` returns static borrowed slices.
            Cow::Owned(_) => key,
        }
    }
}

pub(super) fn tr(key: &str) -> &str {
    language().translate(key)
}

/// Substitute values once, so braces or translated words in an album name stay literal.
pub(super) fn message(key: &'static str, values: &[&dyn Display]) -> String {
    let mut parts = tr(key).split("{}");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for (value, suffix) in values.iter().zip(parts) {
        out.push_str(&value.to_string());
        out.push_str(suffix);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;

    use super::*;

    fn catalog_languages() -> impl Iterator<Item = Language> {
        Language::CHOICES
            .iter()
            .map(|&(language, _)| language)
            .filter(|language| !matches!(language, Language::System | Language::En))
    }

    fn parse_flat_yaml_catalog(source: &str) -> Vec<(String, String)> {
        let mut entries = Vec::new();
        for (line_no, raw_line) in source.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (raw_key, raw_value) = split_quoted_yaml_pair(line).unwrap_or_else(|| {
                panic!("invalid catalog entry at line {}: {raw_line}", line_no + 1)
            });
            let key: String = serde_json::from_str(raw_key)
                .unwrap_or_else(|err| panic!("invalid quoted key at line {}: {err}", line_no + 1));
            let value: String = serde_json::from_str(raw_value).unwrap_or_else(|err| {
                panic!("invalid quoted value at line {}: {err}", line_no + 1)
            });
            entries.push((key, value));
        }
        entries
    }

    fn split_quoted_yaml_pair(line: &str) -> Option<(&str, &str)> {
        let bytes = line.as_bytes();
        if *bytes.first()? != b'"' {
            return None;
        }
        let mut idx = 1;
        while idx < bytes.len() {
            match bytes[idx] {
                b'\\' => idx += 2,
                b'"' => {
                    let key_end = idx + 1;
                    let (raw_key, rest) = line.split_at_checked(key_end)?;
                    let raw_value = rest.strip_prefix(": ")?;
                    return Some((raw_key, raw_value));
                }
                _ => idx += 1,
            }
        }
        None
    }

    fn assert_catalogs_have(key: &str, path: &Path) {
        let backend = crate::_rust_i18n_backend();
        for language in catalog_languages() {
            let locale = language.locale_id();
            assert!(
                backend.translate(locale, key).is_some(),
                "{} missing {key:?} in locale {locale:?}",
                path.display()
            );
        }
    }

    fn literal_studio_messages(source: &str) -> impl Iterator<Item = &str> {
        ["tr(", "message("].into_iter().flat_map(move |call| {
            source.match_indices(call).filter_map(move |(offset, _)| {
                let (before, rest) = source.split_at(offset);
                // Match a full call name, not a suffix like the one in push_str.
                if before
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '"' | '_'))
                {
                    return None;
                }
                let (_, arg) = rest.split_at(call.len());
                let literal = arg.trim_start().strip_prefix('"')?;
                let (key, _) = literal.split_once('"').unwrap();
                Some(key)
            })
        })
    }

    #[test]
    fn literal_scanner_recognizes_whole_call_names_only() {
        let source = r#"tr("Close");
            locale::tr("Album Status");
            locale::message("Last job · {} · {}", values);
            message("Next check: {}", values);
            message.push_str(" • ");
            shown_message("not a translation");
            shownmessage("not a translation either");
        "#;
        assert_eq!(
            literal_studio_messages(source).collect::<Vec<_>>(),
            [
                "Close",
                "Album Status",
                "Last job · {} · {}",
                "Next check: {}"
            ]
        );
    }

    #[test]
    fn bundled_catalogs_cover_literal_studio_messages() {
        let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src/desktop/gpui_ui")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for key in literal_studio_messages(&source) {
                        assert_catalogs_have(key, &path);
                    }
                }
            }
        }
    }

    #[test]
    fn catalog_keys_are_unique_and_preserve_placeholders() {
        let locales_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        let available = rust_i18n::available_locales!();
        for language in catalog_languages() {
            let locale = language.locale_id();
            assert!(
                available.iter().any(|item| item == locale),
                "missing locale {locale:?} in {available:?}"
            );
            let path = locales_dir.join(format!("{locale}.yml"));
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
            let entries = parse_flat_yaml_catalog(&source);
            assert!(!entries.is_empty(), "{locale} catalog must not be empty");
            let mut seen = HashSet::with_capacity(entries.len());
            for (key, text) in &entries {
                assert!(
                    seen.insert(key.as_str()),
                    "duplicate key {key:?} in {}",
                    path.display()
                );
                assert!(
                    !key.starts_with(COMPONENT_NAMESPACE_PREFIX),
                    "keep Studio keys outside {COMPONENT_NAMESPACE_PREFIX}: {key:?}"
                );
                assert!(!key.trim().is_empty() && !text.trim().is_empty(), "{key:?}");
                assert_eq!(
                    key.matches("{}").count(),
                    text.matches("{}").count(),
                    "{key}"
                );
                assert_eq!(language.translate(key), text.as_str(), "{key:?}");
            }
        }
        assert_eq!(
            Language::Vi.translate("unregistered label"),
            "unregistered label"
        );
        assert_eq!(
            Language::Vi.translate("gpui_component.Select.placeholder"),
            "gpui_component.Select.placeholder"
        );
        assert_eq!(message("{} selected", &[&"{}"]), "{} selected");
    }

    #[test]
    fn component_extension_overrides_vietnamese_and_preserves_english_builtins() {
        let _guard = lock_component_locale_for_test();
        extend_component_locales();

        apply_component_locale(Language::Vi);
        assert_eq!(&*gpui_component::locale(), "vi");
        assert_eq!(
            gpui_component::_rust_i18n_translate("vi", "Select.placeholder"),
            "Vui lòng chọn"
        );
        assert_eq!(
            gpui_component::_rust_i18n_translate("vi", "Dialog.cancel"),
            "Hủy"
        );
        assert_eq!(
            gpui_component::_rust_i18n_translate("vi", "Table.SortBy"),
            "Sắp xếp theo %{column}"
        );
        // Keys omitted from `locales/ui.yml` still fall back to GPUI Component's English built-ins.
        assert_eq!(
            gpui_component::_rust_i18n_translate("vi", "Diff.AddedFile"),
            "Added file"
        );

        apply_component_locale(Language::En);
        assert_eq!(&*gpui_component::locale(), "en");
        assert_eq!(
            gpui_component::_rust_i18n_translate("en", "Select.placeholder"),
            "Please select"
        );
        assert_eq!(
            gpui_component::_rust_i18n_translate("en", "Dialog.cancel"),
            "Cancel"
        );
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn switching_studio_language_updates_gpui_component_widgets(cx: &mut gpui::TestAppContext) {
        use gpui::{
            App, Context, Entity, IntoElement, Render, SharedString, Window, div, prelude::*,
        };
        use gpui_component::{
            command::{Command, CommandState},
            select::{Select, SelectItem, SelectState},
        };

        use super::super::{StudioRoot, preferences::Style, theme};

        #[derive(Clone)]
        struct OptionItem(&'static str);

        impl SelectItem for OptionItem {
            type Value = &'static str;

            fn title(&self) -> SharedString {
                self.0.into()
            }

            fn value(&self) -> &&'static str {
                &self.0
            }
        }

        struct LocaleProbe {
            select: Entity<SelectState<Vec<OptionItem>>>,
            command: Entity<CommandState>,
        }

        impl Render for LocaleProbe {
            fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
                let _palette = theme::paint_scope(cx);
                div()
                    .child(Select::new(&self.select).id("probe-select"))
                    .child(Command::new(&self.command))
            }
        }

        let _guard = lock_component_locale_for_test();

        cx.update(|cx: &mut App| {
            StudioRoot::init_kit(cx);
            let mut style = Style::current(cx);
            style.language = Language::En;
            theme::update(cx, style, gpui::WindowAppearance::Dark);
        });
        let (_view, cx) = cx.add_window_view(|window, cx| LocaleProbe {
            select: cx.new(|cx| SelectState::new(vec![OptionItem("Alpha")], None, window, cx)),
            command: cx.new(|cx| CommandState::new(window, cx)),
        });
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let english = cx
            .update(|window, cx| {
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json()
            })
            .expect("collect English component tree");
        assert_eq!(&*gpui_component::locale(), "en");
        assert!(english.contains("Please select"), "{english}");
        assert!(english.contains("Type a command or search..."), "{english}");

        cx.update(|window, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            theme::update(cx, style, window.appearance());
            cx.refresh_windows();
        });
        cx.run_until_parked();
        let vietnamese = cx
            .update(|window, cx| {
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json()
            })
            .expect("collect Vietnamese component tree");
        assert_eq!(&*gpui_component::locale(), "vi");
        assert!(vietnamese.contains("Vui lòng chọn"), "{vietnamese}");
        assert!(
            vietnamese.contains("Nhập lệnh hoặc tìm kiếm…"),
            "{vietnamese}"
        );
        assert!(!vietnamese.contains("Please select"), "{vietnamese}");

        cx.update(|window, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            theme::update(cx, style, window.appearance());
            cx.refresh_windows();
        });
        cx.run_until_parked();
        let restored = cx
            .update(|window, cx| {
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json()
            })
            .expect("collect restored English component tree");
        assert_eq!(&*gpui_component::locale(), "en");
        assert!(restored.contains("Please select"), "{restored}");
        assert!(
            restored.contains("Type a command or search..."),
            "{restored}"
        );
        assert!(!restored.contains("Vui lòng chọn"), "{restored}");
    }
}
