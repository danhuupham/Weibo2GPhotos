//! Typed TOML configuration schema, per-album profiles, search-trash, and pHash validation.
//!
//! Key items: `RuntimeConfig`, `DiscoveryConfig`, `ScreeningConfig`, `ConfigError`.

mod album_profile;
mod cleanup;
mod schema;
mod validation;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use crate::sina_cdn::is_safe_path_segment;
pub use album_profile::{AlbumConfig, AlbumEntry, AlbumOverrides};
pub use cleanup::{
    KeywordScope, ScheduledCleanup, SearchScopeSummary, SearchTrashConfig,
    has_unquoted_minus_token, selected_collections,
};
pub use schema::{
    DesktopSettings, DiscoveryConfig, FavoritesConfig, InferenceDevice, PhashConfig,
    PhashTomlConfig, RuntimeConfig, ScreeningConfig, ScreeningMode,
};
pub use validation::{
    normalize_aspect_ratio_list, normalize_uids, parse_aspect_ratio_item, parse_csv_values,
    parse_uid_list_str, quoted_names, split_comma_tokens, validate_album_entry,
    validate_config_doc, validate_float, validate_hhmm, validate_interval_hours,
    validate_interval_start, validate_watch_interval_minutes,
};

/// Upper bound on repeating schedule intervals in hours (30 days). `0` disables interval runs.
pub const MAX_INTERVAL_HOURS: u32 = 720;

/// Provider titles shared by configuration validation and both pickers.
pub const COLLECTION_CHOICES: [&str; 9] = [
    "Screenshots & recordings",
    "Books & magazines",
    "Event information",
    "Identity",
    "Notes",
    "Payment methods",
    "Receipts",
    "Recipes & menus",
    "Social",
];

pub const UNSUPPORTED_COLLECTION: &str = "Unsupported collection. Choose from Settings > Cleanup in Studio or run 'config collections' and 'config set --collection'.";

#[must_use]
pub fn collection_choice(name: &str) -> Option<&'static str> {
    COLLECTION_CHOICES
        .into_iter()
        .find(|choice| choice.eq_ignore_ascii_case(name.trim()))
}

/// Lower bound on live feed watch polling interval in minutes.
pub const MIN_WATCH_INTERVAL_MINUTES: u32 = 2;

/// Upper bound on live feed watch polling interval in minutes (24 hours).
pub const MAX_WATCH_INTERVAL_MINUTES: u32 = 1440;

/// Default live feed watch polling interval in minutes.
pub const DEFAULT_WATCH_INTERVAL_MINUTES: u32 = 60;

/// Configuration error returned when loading, validating, or saving `config.toml` or CLI arguments.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("I/O error for {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Cannot parse {context}: {source}")]
    TomlParse {
        context: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("Cannot serialize config.toml: {0}")]
    TomlSerialize(#[from] toml_edit::ser::Error),
    #[error("{0}")]
    Validation(String),
}

/// Complete typed representation of `config.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfigDocument {
    pub runtime: RuntimeConfig,
    pub discovery: DiscoveryConfig,
    pub screening: ScreeningConfig,
    pub phash: PhashTomlConfig,
    pub favorites: FavoritesConfig,
    /// Input-only compatibility; new uploads always use Weibo metadata.
    #[doc(hidden)]
    #[serde(
        rename = "metadata",
        skip_serializing,
        deserialize_with = "schema::deserialize_legacy_metadata"
    )]
    pub legacy_metadata: (),
    /// Input-only compatibility; no legacy preference survives deserialization.
    #[doc(hidden)]
    #[serde(
        rename = "safety",
        skip_serializing,
        deserialize_with = "schema::deserialize_legacy_safety"
    )]
    pub legacy_safety: (),
    pub desktop: DesktopSettings,
    pub search_trash: SearchTrashConfig,
}

/// Validated, normalized data extracted from a [`ConfigDocument`].
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedConfig {
    pub aspect_ratios: Vec<String>,
    pub phash_same_uid_overrides: BTreeMap<String, u32>,
    pub search_trash: SearchTrashConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_metadata_modes_are_read_only_and_resolve_to_the_same_policy() {
        use crate::config::{parse_config_doc_str, render_config_toml};
        for raw in [
            "",
            "[metadata]",
            "[metadata]\nmode = 'preserve'",
            "[metadata]\nmode = 'curate'",
        ] {
            let doc = parse_config_doc_str(raw).unwrap();
            assert_eq!(doc, ConfigDocument::default());
            assert!(!render_config_toml(&doc).unwrap().contains("[metadata]"));
            assert!(
                serde_json::to_value(&doc)
                    .unwrap()
                    .get("metadata")
                    .is_none()
            );
        }
        for field in ["mode = 'typo'", "mode = true", "mdoe = 'preserve'"] {
            assert!(parse_config_doc_str(&format!("[metadata]\n{field}")).is_err());
        }
    }

    #[test]
    fn screening_mode_is_explicit_and_preserves_legacy_defaults() {
        let legacy: ConfigDocument = toml::from_str("[screening]\nsolo_only = false").unwrap();
        assert_eq!(legacy.screening.mode, ScreeningMode::Faces);
        assert!(legacy.screening.uses_face_screening());
        assert!(!legacy.screening.solo_only);
        let mut general: ConfigDocument =
            toml::from_str("[screening]\nmode = \"all_photos\"\naspect_ratios = []").unwrap();
        assert_eq!(general.screening.mode, ScreeningMode::AllPhotos);
        assert!(!general.screening.uses_face_screening());
        assert!(validate_config_doc(&general).is_ok());
        general.screening.mode = ScreeningMode::Faces;
        assert!(validate_config_doc(&general).is_err());
    }

    #[test]
    fn faces_mode_keeps_the_established_wire_token_and_filter_policy() {
        let mut doc: ConfigDocument = toml::from_str(
            "[screening]\nmode = 'portrait'\nsolo_only = false\nenable_aspect_ratio_filter = true",
        )
        .unwrap();
        assert_eq!(doc.screening.mode, ScreeningMode::Faces);
        assert!(!doc.screening.solo_only);
        assert!(doc.screening.uses_face_screening());
        assert!(doc.screening.uses_aspect_ratio_filter());
        for mode in [ScreeningMode::Faces, ScreeningMode::AllPhotos] {
            doc.screening.mode = mode;
            let expected = if mode == ScreeningMode::Faces {
                "portrait"
            } else {
                "all_photos"
            };
            let rendered = crate::config::render_config_toml(&doc).unwrap();
            let table: toml::Table = toml::from_str(&rendered).unwrap();
            assert_eq!(table["screening"]["mode"].as_str(), Some(expected));
            assert_eq!(crate::config::parse_config_doc_str(&rendered).unwrap(), doc);
            assert_eq!(
                serde_json::to_value(&doc).unwrap()["screening"]["mode"],
                expected
            );
        }
        assert!(!doc.screening.uses_face_screening());
        assert!(!doc.screening.uses_aspect_ratio_filter());
        assert!(toml::from_str::<ConfigDocument>("[screening]\nmode = 'faces'").is_err());
    }

    #[test]
    fn splits_comma_tokens_and_parses_uid_list() {
        assert_eq!(
            split_comma_tokens(" 100 , , 200,\t300 "),
            vec!["100", "200", "300"]
        );
        assert_eq!(split_comma_tokens(" , , "), Vec::<String>::new());
        assert_eq!(
            parse_uid_list_str(" 100, ,200 ").unwrap(),
            vec!["100", "200"]
        );
        assert_eq!(
            parse_uid_list_str("100,200,100, 200").unwrap(),
            vec!["100", "200"]
        );
        assert!(parse_uid_list_str("100, ../bad").is_err());
    }

    #[test]
    fn parses_aspect_ratio_entries() {
        assert_eq!(parse_aspect_ratio_item("16:9"), Ok((16.0, 9.0)));
        assert_eq!(parse_aspect_ratio_item(" 4 / 3 "), Ok((4.0, 3.0)));
        assert_eq!(parse_aspect_ratio_item("3x2"), Ok((3.0, 2.0)));
        assert_eq!(parse_aspect_ratio_item("1.5"), Ok((1.5, 1.0)));
        for bad in ["", "3;4", "0:0", "0:2", "-1:2", "1:0", "a:b", "NaN", "inf"] {
            assert!(
                parse_aspect_ratio_item(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn rejects_invalid_aspect_ratios_and_unbounded_wall_delay() {
        let mut doc = ConfigDocument::default();
        doc.screening.aspect_ratios = vec!["3:2,3;4".to_owned()];
        assert!(validate_config_doc(&doc).is_err());

        let mut doc = ConfigDocument::default();
        doc.discovery.wall_page_delay = 3601.0;
        assert!(validate_config_doc(&doc).is_err());
        doc.discovery.wall_page_delay = 3600.0;
        assert!(validate_config_doc(&doc).is_ok());
    }

    #[test]
    fn rejects_invalid_aspect_ratio_overrides() {
        let entry_with = |ratios: Vec<String>| AlbumEntry {
            overrides: AlbumOverrides {
                aspect_ratios: Some(ratios),
                ..Default::default()
            },
            ..AlbumEntry::new("A", vec!["12".to_owned()])
        };

        assert!(validate_album_entry(&entry_with(vec!["3;4".to_owned()]), &[]).is_err());
        assert!(
            validate_album_entry(&entry_with(vec!["3:4".to_owned()]), &["4:5".to_owned()]).is_ok()
        );

        // Invalid defaults passed in by an API caller are rejected too.
        assert!(
            validate_album_entry(
                &AlbumEntry::new("A", vec!["12".to_owned()]),
                &["3;4".to_owned()]
            )
            .is_err()
        );
    }
}
