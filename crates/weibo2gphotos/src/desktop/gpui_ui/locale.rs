//! Only translate Studio-owned labels. Never feed user data through the catalog.
use super::theme::language;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fmt::Display, sync::OnceLock};

type Messages = HashMap<&'static str, &'static str>;

struct Catalog {
    source: &'static str,
    messages: OnceLock<Messages>,
}

impl Catalog {
    const fn new(source: &'static str) -> Self {
        Self {
            source,
            messages: OnceLock::new(),
        }
    }

    fn messages(&self) -> &Messages {
        self.messages.get_or_init(|| {
            self.source
                .lines()
                .filter_map(|row| row.split_once('\t'))
                .collect()
        })
    }
}

// Each row defines a selectable and persistable locale together with its translations.
// English uses the source strings; System is a preference, not a catalog.
macro_rules! bundled_languages {
    ($($variant:ident($id:literal, $name:literal, $file:literal)),+ $(,)?) => {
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
                (Self::System, "System"), (Self::En, "English"), $((Self::$variant, $name),)+
            ];

            pub(super) fn from_locale(locale: &str) -> Self {
                let primary = locale.split(['-', '_', '.', '@']).next().unwrap_or_default();
                $(if primary.eq_ignore_ascii_case($id) { return Self::$variant; })+
                Self::En
            }

            fn catalog(self) -> Option<&'static Catalog> {
                match self {
                    Self::System | Self::En => None,
                    $(Self::$variant => {
                        static CATALOG: Catalog = Catalog::new(include_str!($file));
                        Some(&CATALOG)
                    },)+
                }
            }
        }
    };
}

bundled_languages! {
    Vi("vi", "Tiếng Việt", "vi.tsv"),
}

impl Language {
    /// Look up a Studio-owned key without changing the active interface language.
    pub(super) fn translate(self, key: &str) -> &str {
        self.catalog()
            .and_then(|catalog| catalog.messages().get(key).copied())
            .unwrap_or(key)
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
    use super::*;

    fn assert_catalogs_have(key: &str, path: &std::path::Path) {
        for &(language, _) in Language::CHOICES {
            if let Some(catalog) = language.catalog() {
                assert!(
                    catalog.messages().contains_key(key),
                    "{} missing {key:?} in {language:?}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn bundled_catalogs_cover_literal_studio_messages() {
        let mut dirs =
            vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/desktop/gpui_ui")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for call in ["tr(", "message("] {
                        for (offset, _) in source.match_indices(call) {
                            let (before, rest) = source.split_at(offset);
                            if before.ends_with(['"', '_']) {
                                continue;
                            }
                            let (_, arg) = rest.split_at(call.len());
                            if let Some(literal) = arg.trim_start().strip_prefix('"') {
                                let (key, _) = literal.split_once('"').unwrap();
                                assert_catalogs_have(key, &path);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn catalog_keys_are_unique_and_preserve_placeholders() {
        for &(language, _) in Language::CHOICES {
            let Some(catalog) = language.catalog() else {
                continue;
            };
            let messages = catalog.messages();
            assert_eq!(
                messages.len(),
                catalog.source.lines().count(),
                "{language:?}"
            );
            for (key, text) in messages {
                assert!(!key.trim().is_empty() && !text.trim().is_empty());
                assert_eq!(
                    key.matches("{}").count(),
                    text.matches("{}").count(),
                    "{key}"
                );
            }
        }
        assert_eq!(
            Language::Vi.translate("unregistered label"),
            "unregistered label"
        );
        assert_eq!(message("{} selected", &[&"{}"]), "{} selected");
    }
}
