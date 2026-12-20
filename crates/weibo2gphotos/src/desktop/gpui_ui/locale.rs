//! Only translate Studio-owned labels. Never feed user data through the catalog.
use super::{preferences::Language, theme::language};
use std::{collections::HashMap, fmt::Display, sync::LazyLock};

const VI: &str = include_str!("vi.tsv");
static VIETNAMESE: LazyLock<HashMap<&str, &str>> =
    LazyLock::new(|| VI.lines().filter_map(|row| row.split_once('\t')).collect());

pub(super) fn tr(key: &str) -> &str {
    match language() {
        Language::Vi => VIETNAMESE.get(key).copied().unwrap_or(key),
        _ => key,
    }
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

    #[test]
    fn vietnamese_covers_literal_studio_messages() {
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
                                assert!(
                                    VIETNAMESE.contains_key(key),
                                    "{} missing {key:?}",
                                    path.display()
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn catalog_keys_are_unique_and_preserve_placeholders() {
        assert_eq!(VIETNAMESE.len(), VI.lines().count());
        for (key, text) in VIETNAMESE.iter() {
            assert!(!key.trim().is_empty() && !text.trim().is_empty());
            assert_eq!(
                key.matches("{}").count(),
                text.matches("{}").count(),
                "{key}"
            );
        }
        assert_eq!(message("{} selected", &[&"{}"]), "{} selected");
    }
}
