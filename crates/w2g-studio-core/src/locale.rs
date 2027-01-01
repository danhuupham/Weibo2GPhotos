//! Only translate Studio-owned labels. Never feed user data through the catalog.
//!
//! Studio loads its YAML catalogs through `rust-i18n` at the crate root and registers
//! `gpui_component` overrides with `rust_i18n::extend!(gpui_component)` before
//! `gpui_component::init(cx)`.
use std::{borrow::Cow, fmt::Display, sync::Once};

use serde::{Deserialize, Serialize};

use crate::theme::language;

const APP_NAMESPACE_PREFIX: &str = "app.";
const COMPONENT_NAMESPACE_PREFIX: &str = "gpui_component.";

static COMPONENT_EXTENDED: Once = Once::new();

/// Register Studio's `gpui_component` locale overrides once before initializing GPUI Component.
pub fn extend_component_locales() {
    COMPONENT_EXTENDED.call_once(|| {
        rust_i18n::extend!(gpui_component);
    });
}

#[cfg(any(test, all(feature = "gpui-ui-test", debug_assertions)))]
mod test_sync {
    use std::cell::Cell;
    use std::sync::{Mutex, MutexGuard};

    use w2g_core::lock_mutex;

    static COMPONENT_LOCALE_LOCK: Mutex<()> = Mutex::new(());

    thread_local! {
        static OWNS_LOCALE_LOCK: Cell<bool> = const { Cell::new(false) };
    }

    #[derive(Debug)]
    pub struct ComponentLocaleGuard {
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
pub fn apply_component_locale(language: Language) {
    let locale = language.resolved().locale_id();
    #[cfg(any(test, all(feature = "gpui-ui-test", debug_assertions)))]
    test_sync::set_component_locale(locale);
    #[cfg(not(any(test, all(feature = "gpui-ui-test", debug_assertions))))]
    gpui_component::set_locale(locale);
}

#[cfg(any(test, all(feature = "gpui-ui-test", debug_assertions)))]
pub use test_sync::ComponentLocaleGuard;

#[cfg(any(test, all(feature = "gpui-ui-test", debug_assertions)))]
#[must_use]
pub fn lock_component_locale_for_test() -> ComponentLocaleGuard {
    test_sync::lock_exclusive()
}

// Each row defines a selectable and persistable locale whose catalog lives in
// `crates/w2g-studio-core/locales/<id>.yml` and optional flat `*.<id>.yml` feature
// catalogs (plus optional `gpui_component` entries in `locales/ui.yml`).
// English uses the source strings; System is a preference, not a catalog.
macro_rules! bundled_languages {
    ($($variant:ident($id:literal, $name:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
        #[serde(rename_all = "lowercase")]
        pub enum Language {
            #[default]
            System,
            En,
            $(#[serde(rename = $id)] $variant,)+
        }

        impl Language {
            pub const CHOICES: &[(Self, &'static str)] = &[
                (Self::System, "System"),
                (Self::En, "English"),
                $((Self::$variant, $name),)+
            ];

            #[must_use]
            pub const fn locale_id(self) -> &'static str {
                match self {
                    Self::System | Self::En => "en",
                    $(Self::$variant => $id,)+
                }
            }

            #[must_use]
            pub fn from_locale(locale: &str) -> Self {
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
    #[must_use]
    pub fn translate(self, key: &str) -> &str {
        if key.starts_with(COMPONENT_NAMESPACE_PREFIX)
            || (matches!(self, Self::System | Self::En) && !key.starts_with(APP_NAMESPACE_PREFIX))
        {
            return key;
        }
        match rust_i18n::t!(key, locale = self.locale_id()) {
            Cow::Borrowed(text) => text,
            // `rust-i18n`'s generated `SimpleBackend` returns static borrowed slices.
            Cow::Owned(_) => key,
        }
    }
}

/// Translate a Studio-owned catalog key using the active paint language.
#[must_use]
pub fn tr(key: &str) -> &str {
    language().translate(key)
}

/// Substitute values once, so braces or translated words in an album name stay literal.
#[must_use]
pub fn message(key: &'static str, values: &[&dyn Display]) -> String {
    w2g_desktop::types::interpolate_message(tr(key), values)
}

/// Format the localized cover-apply failure receipt using named `rust-i18n` parameters.
#[must_use]
pub fn cover_apply_failed(album: &str, detail: &str) -> String {
    rust_i18n::t!(
        "app.photos.cover_apply_failed",
        locale = language().locale_id(),
        album = album,
        detail = detail
    )
    .into_owned()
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

    fn check_catalogs(key: &str, path: &Path) -> Result<(), String> {
        let backend = crate::_rust_i18n_backend();
        let english = if key.starts_with(APP_NAMESPACE_PREFIX) {
            backend
                .translate("en", key)
                .ok_or_else(|| format!("{} missing English template for {key:?}", path.display()))?
        } else {
            Cow::Borrowed(key)
        };
        let names = named_parameters(&english)
            .ok_or_else(|| format!("invalid English template for {key:?}"))?;
        for language in catalog_languages() {
            let locale = language.locale_id();
            let translation = backend.translate(locale, key).ok_or_else(|| {
                format!("{} missing {key:?} in locale {locale:?}", path.display())
            })?;
            let actual = named_parameters(&translation);
            if actual.as_ref() != Some(&names) {
                return Err(format!(
                    "{locale}: {key:?}: expected parameters {names:?}, found {actual:?}"
                ));
            }
        }
        Ok(())
    }

    fn literal_studio_messages(source: &str) -> impl Iterator<Item = &str> {
        [
            "tr(",
            "message(",
            "rust_i18n::t!(",
            "language.translate(",
            "AlbumProblem::Label(",
            "JobText::new(",
            "JobText::from(",
            "JobText::compose(",
        ]
        .into_iter()
        .flat_map(move |call| {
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
                // Compound job templates may only join already localized pieces with punctuation.
                (!call.starts_with("JobText::") || key.chars().any(char::is_alphabetic))
                    .then_some(key)
            })
        })
    }

    #[test]
    fn bundled_catalogs_cover_shared_sync_plan_labels() {
        use w2g_sync::run_plan::{
            BindingStatus, PlanDecision, PlanOperation, PlanReason, PlanSelection,
        };
        for labels in [
            BindingStatus::LABELS,
            PlanDecision::LABELS,
            PlanOperation::LABELS,
            PlanReason::LABELS,
            PlanSelection::LABELS,
        ] {
            for key in labels {
                assert_eq!(check_catalogs(key, Path::new("sync plan")), Ok(()));
            }
        }
    }

    #[test]
    fn literal_scanner_recognizes_whole_call_names_only() {
        let source = r#"tr("Close");
            locale::tr("Album Status");
            locale::message("Last job · {} · {}", values);
            message("{} · Every {} min", values);
            message.push_str(" • ");
            shown_message("not a translation");
            shownmessage("not a translation either");
            AlbumProblem::Label("Album name must not be empty.");
            JobText::from("Stopping sync...");
            JobText::compose("{}; {}", parts);
        "#;
        assert_eq!(
            literal_studio_messages(source).collect::<Vec<_>>(),
            [
                "Close",
                "Album Status",
                "Last job · {} · {}",
                "{} · Every {} min",
                "Album name must not be empty.",
                "Stopping sync...",
            ]
        );
    }

    #[test]
    fn bundled_catalogs_cover_literal_studio_messages() {
        let mut paths = vec![
            Path::new("src").to_path_buf(),
            Path::new("../w2g-studio-albums/src").to_path_buf(),
            Path::new("../w2g-studio-photos/src").to_path_buf(),
            Path::new("../w2g-studio-settings/src").to_path_buf(),
            Path::new("../w2g-studio-monitor/src").to_path_buf(),
            Path::new("../w2g-studio/src").to_path_buf(),
            Path::new("../w2g-desktop/src/jobs").to_path_buf(),
        ];
        while let Some(path) = paths.pop() {
            if path.is_dir() {
                paths.extend(
                    std::fs::read_dir(path)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                for key in literal_studio_messages(&source) {
                    assert_eq!(check_catalogs(key, &path), Ok(()));
                }
            }
        }
    }

    // The rust-i18n macro substitutes named values in a single pass. Translators
    // may reorder them, but must not lose or rename them.
    fn named_parameters(template: &str) -> Option<Vec<&str>> {
        let mut names = Vec::new();
        for part in template.split("%{").skip(1) {
            let (name, _) = part.split_once('}')?;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
            {
                return None;
            }
            names.push(name);
        }
        names.sort_unstable();
        Some(names)
    }

    #[test]
    fn named_template_falls_back_to_english_for_an_unbundled_locale() {
        assert_eq!(
            rust_i18n::t!(
                "app.photos.cover_apply_failed",
                locale = "zz",
                album = "example",
                detail = "offline"
            ),
            "Saved cover selection for example. Could not start the Google Photos cover update: offline"
        );
    }

    #[test]
    fn named_arguments_can_move_without_changing_their_identity() {
        assert_eq!(
            named_parameters("%{album}: %{detail}"),
            named_parameters("%{detail}: %{album}")
        );
        assert_ne!(named_parameters("%{album}"), named_parameters("%{detail}"));
        assert!(named_parameters("%{unfinished").is_none());
    }

    #[test]
    fn catalog_keys_are_unique_and_preserve_placeholders() {
        let locales_dir = Path::new("locales");
        let available = rust_i18n::available_locales!();
        let mut first_catalog = None;
        for language in catalog_languages() {
            let locale = language.locale_id();
            assert!(
                available.iter().any(|item| item == locale),
                "missing locale {locale:?} in {available:?}"
            );
            let mut paths = vec![locales_dir.join(format!("{locale}.yml"))];
            let feature_suffix = format!(".{locale}.yml");
            paths.extend(
                std::fs::read_dir(locales_dir)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| {
                        path.is_file()
                            && path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.ends_with(&feature_suffix))
                    }),
            );
            paths.sort_unstable();
            let mut seen = HashSet::new();
            for path in paths {
                let source = std::fs::read_to_string(&path)
                    .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
                let entries = parse_flat_yaml_catalog(&source);
                assert!(!entries.is_empty(), "{} must not be empty", path.display());
                for (key, text) in &entries {
                    assert!(
                        seen.insert(key.clone()),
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
                    let names = named_parameters(key);
                    assert!(names.is_some(), "invalid placeholders in {key:?}");
                    assert_eq!(
                        names,
                        named_parameters(text),
                        "named placeholders for {key:?}"
                    );
                    assert_eq!(language.translate(key), text.as_str(), "{key:?}");
                }
            }
            if let Some(expected) = &first_catalog {
                assert_eq!(&seen, expected, "missing or extra keys in {locale}");
            } else {
                first_catalog = Some(seen);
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

        use crate::{preferences::Style, theme};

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
            theme::init_kit(cx);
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

    #[test]
    fn job_text_renders_localized_vietnamese_receipts() {
        let text = w2g_desktop::types::JobText::new(
            "Restore candidates in the library database for '{}': {} unique keys. Google Photos Trash was not checked and no restore requests were sent.",
            ["fixture {}".to_owned(), "2".to_owned()],
        );
        assert_eq!(
            text.render(|key| Language::Vi.translate(key)),
            "Mục có thể khôi phục theo cơ sở dữ liệu thư viện cho 'fixture {}': 2 khóa duy nhất. Chưa kiểm tra Thùng rác Google Photos và chưa gửi yêu cầu khôi phục."
        );
    }

    #[test]
    fn legacy_cleanup_receipt_stays_localized_without_generating_page_counts() {
        // This key can still exist in state.sqlite3 from older Studio versions.
        let saved: w2g_desktop::types::JobText =
            serde_json::from_str(r#"{"key":"Required pages read: {}","args":{"Literal":["7"]}}"#)
                .unwrap();
        assert_eq!(
            saved.render(|key| Language::Vi.translate(key)),
            "Số trang bắt buộc đã đọc: 7"
        );
        assert_eq!(saved.english(), "Required pages read: 7");
    }
}
