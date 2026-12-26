//! Album form draft and validation, carried forward from the previous Studio editor.

use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::types::{AlbumConfigDto, AlbumOverrides, AlbumUpsertReq};
use w2g_core::config_profiles::{
    normalize_aspect_ratio_list, parse_aspect_ratio_item, parse_uid_list_str, validate_float,
};

/// Three-state selector for optional boolean album overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum TriBool {
    #[default]
    Inherit,
    True,
    False,
}

impl TriBool {
    #[must_use]
    pub(super) const fn from_opt(opt: Option<bool>) -> Self {
        match opt {
            None => Self::Inherit,
            Some(true) => Self::True,
            Some(false) => Self::False,
        }
    }

    #[must_use]
    pub(super) const fn to_opt(self) -> Option<bool> {
        match self {
            Self::Inherit => None,
            Self::True => Some(true),
            Self::False => Some(false),
        }
    }

    #[must_use]
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Inherit => tr("Inherit"),
            Self::True => tr("On"),
            Self::False => tr("Off"),
        }
    }
}

/// Editable draft for `Albums -> Album Studio`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct AlbumDraft {
    pub(super) original_name: Option<String>,
    pub(super) name: String,
    pub(super) han: String,
    pub(super) uids_text: String,
    pub(super) solo_only: TriBool,
    pub(super) favorite_best_photos: TriBool,
    pub(super) face_confidence: String,
    pub(super) min_face_ratio: String,
    pub(super) multi_face_confidence: String,
    pub(super) favorite_min_score: String,
    pub(super) aspect_ratios: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AlbumProblem {
    Label(&'static str),
    InvalidUids(String),
    InvalidNumber {
        field: &'static str,
        cause: String,
    },
    InvalidSetting(String),
    InvalidAspect {
        item: String,
        album: String,
        cause: String,
    },
    Verbatim(String),
}

impl AlbumProblem {
    pub(super) fn text(&self) -> String {
        match self {
            Self::Label(key) => tr(key).to_owned(),
            Self::InvalidUids(cause) => message("Invalid Weibo UID list: {}", &[cause]),
            Self::InvalidNumber { field, cause } => {
                message("'{}' must be a valid number: {}", &[field, cause])
            }
            Self::InvalidSetting(cause) => message("Invalid album setting: {}", &[cause]),
            Self::InvalidAspect { item, album, cause } => message(
                "Invalid aspect ratio '{}' for album '{}': {}.",
                &[item, album, cause],
            ),
            Self::Verbatim(detail) => detail.clone(),
        }
    }
}

fn parse_opt_float_field(
    raw: &str,
    key: &'static str,
    name: &str,
) -> Result<Option<f64>, AlbumProblem> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val = trimmed
        .parse::<f64>()
        .map_err(|err| AlbumProblem::InvalidNumber {
            field: key,
            cause: err.to_string(),
        })?;
    validate_float(key, val, &format!("for album '{name}'"))
        .map_err(|err| AlbumProblem::InvalidSetting(err.to_string()))?;
    Ok(Some(val))
}

impl AlbumDraft {
    #[must_use]
    pub(super) fn from_album(album: Option<&AlbumConfigDto>) -> Self {
        let Some(alb) = album else {
            return Self::default();
        };
        let ov = &alb.overrides;
        Self {
            original_name: Some(alb.name.clone()),
            name: alb.name.clone(),
            han: alb.han.clone().unwrap_or_default(),
            uids_text: alb.uids.join(", "),
            solo_only: TriBool::from_opt(ov.solo_only),
            favorite_best_photos: TriBool::from_opt(ov.favorite_best_photos),
            face_confidence: ov
                .face_confidence_threshold
                .map_or_else(String::new, |v| v.to_string()),
            min_face_ratio: ov
                .min_face_ratio
                .map_or_else(String::new, |v| v.to_string()),
            multi_face_confidence: ov
                .multi_face_confidence_threshold
                .map_or_else(String::new, |v| v.to_string()),
            favorite_min_score: ov
                .favorite_min_score
                .map_or_else(String::new, |v| v.to_string()),
            aspect_ratios: ov
                .aspect_ratios
                .as_ref()
                .map_or_else(String::new, |r| r.join(", ")),
        }
    }

    #[must_use]
    pub(super) fn has_screening_overrides(&self) -> bool {
        self.solo_only != TriBool::Inherit
            || self.favorite_best_photos != TriBool::Inherit
            || !self.face_confidence.trim().is_empty()
            || !self.min_face_ratio.trim().is_empty()
            || !self.multi_face_confidence.trim().is_empty()
            || !self.favorite_min_score.trim().is_empty()
            || !self.aspect_ratios.trim().is_empty()
    }

    #[cfg(test)]
    pub(super) fn append_uid(&mut self, uid: &str) {
        let trimmed = uid.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut list = w2g_core::config_profiles::split_comma_tokens(&self.uids_text);
        if !list.iter().any(|u| u == trimmed) {
            list.push(trimmed.to_owned());
            self.uids_text = list.join(", ");
        }
    }

    pub(super) fn to_upsert_req(&self) -> Result<AlbumUpsertReq, AlbumProblem> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(AlbumProblem::Label("Album name must not be empty."));
        }
        let uids = parse_uid_list_str(&self.uids_text)
            .map_err(|err| AlbumProblem::InvalidUids(err.to_string()))?;
        if uids.is_empty() {
            return Err(AlbumProblem::Label("At least one Weibo UID is required."));
        }
        let fc = parse_opt_float_field(&self.face_confidence, "face_confidence_threshold", name)?;
        let fr = parse_opt_float_field(&self.min_face_ratio, "min_face_ratio", name)?;
        let mfc = parse_opt_float_field(
            &self.multi_face_confidence,
            "multi_face_confidence_threshold",
            name,
        )?;
        let fscore = parse_opt_float_field(&self.favorite_min_score, "favorite_min_score", name)?;
        let ratios_trimmed = self.aspect_ratios.trim();
        let aspect_ratios = if ratios_trimmed.is_empty() {
            None
        } else {
            let parsed = normalize_aspect_ratio_list(&[ratios_trimmed.to_owned()]);
            if parsed.is_empty() {
                return Err(AlbumProblem::Label(
                    "Aspect ratios override yielded no valid entries.",
                ));
            }
            for item in &parsed {
                parse_aspect_ratio_item(item).map_err(|cause| AlbumProblem::InvalidAspect {
                    item: item.clone(),
                    album: name.to_owned(),
                    cause,
                })?;
            }
            Some(parsed)
        };
        let han = (!self.han.trim().is_empty()).then(|| self.han.trim().to_owned());
        Ok(AlbumUpsertReq {
            original_name: self.original_name.clone(),
            name: name.to_owned(),
            han,
            uids,
            overrides: AlbumOverrides {
                solo_only: self.solo_only.to_opt(),
                face_confidence_threshold: fc,
                min_face_ratio: fr,
                multi_face_confidence_threshold: mfc,
                aspect_ratios,
                favorite_min_score: fscore,
                favorite_best_photos: self.favorite_best_photos.to_opt(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::desktop::types::{AlbumConfigDto, AlbumOverrides};

    use super::AlbumDraft;

    #[test]
    fn editing_a_name_preserves_han_uids_and_every_override() {
        let existing = AlbumConfigDto {
            name: "Ảnh sự kiện".to_owned(),
            han: Some("示例".to_owned()),
            uids: vec!["123456".to_owned(), "654321".to_owned()],
            overrides: AlbumOverrides {
                solo_only: Some(false),
                favorite_best_photos: Some(true),
                face_confidence_threshold: Some(0.8),
                min_face_ratio: Some(0.13),
                multi_face_confidence_threshold: Some(0.9),
                favorite_min_score: Some(88.0),
                aspect_ratios: Some(vec!["4:5".to_owned()]),
            },
        };
        let mut draft = AlbumDraft::from_album(Some(&existing));
        draft.name = "Ảnh sự kiện mới".to_owned();
        draft.append_uid("654321");
        let req = draft
            .to_upsert_req()
            .expect("rename the saved album fixture");
        assert_eq!(req.original_name.as_deref(), Some(existing.name.as_str()));
        assert_eq!(req.name, "Ảnh sự kiện mới");
        assert_eq!(req.han, existing.han);
        assert_eq!(req.uids, existing.uids);
        assert_eq!(req.overrides, existing.overrides);

        draft.append_uid("100001");
        let edited = draft.to_upsert_req().expect("append a valid source");
        assert_eq!(edited.uids, ["123456", "654321", "100001"]);
        draft.face_confidence = "1.5".to_owned();
        let error = draft.to_upsert_req().unwrap_err().text();
        assert!(error.contains("face_confidence_threshold") && error.contains("between 0 and 1"));
        assert_eq!(error.matches(draft.name.as_str()).count(), 1);
        draft.face_confidence = "n/a".to_owned();
        assert!(
            draft
                .to_upsert_req()
                .unwrap_err()
                .text()
                .contains("must be a valid number")
        );
        draft.face_confidence.clear();
        draft.aspect_ratios = "{}:x".to_owned();
        let ratio_error = draft.to_upsert_req().unwrap_err().text();
        assert!(ratio_error.contains("Ảnh sự kiện mới") && ratio_error.contains("{}:x"));
    }

    #[test]
    fn missing_and_invalid_source_uids_are_rejected_without_saving() {
        let mut draft = AlbumDraft {
            name: "Synthetic album".to_owned(),
            ..AlbumDraft::default()
        };
        assert!(draft.to_upsert_req().is_err());
        draft.uids_text = "not a UID".to_owned();
        assert!(draft.to_upsert_req().is_err());
    }
}
