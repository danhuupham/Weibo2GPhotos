//! Shared domain status enumerations and cross-crate metadata row models.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::constants::{
    CAPTION_APPLIED, CAPTION_FAILED, PHOTO_DUPLICATE, PHOTO_FAILED, PHOTO_GIF, PHOTO_INVALID_RATIO,
    PHOTO_MULTI_FACE, PHOTO_NO_FACE, PHOTO_PENDING, PHOTO_TRASHED, PHOTO_UPLOADED, POST_DONE,
    POST_FAILED, POST_PENDING, POST_SKIPPED,
};

/// Error returned when parsing a database or screening status string fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown status: {0}")]
pub struct ParseStatusError(pub String);

macro_rules! impl_status_str {
    ($enum:ident, $doc:expr, { $($variant:ident => $str:tt),+ $(,)? }) => {
        impl $enum {
            #[doc = $doc]
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $str,)+
                }
            }
        }

        impl fmt::Display for $enum {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $enum {
            type Err = ParseStatusError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($str => Ok(Self::$variant),)+
                    other => Err(ParseStatusError(other.to_owned())),
                }
            }
        }
    };
}

/// Normalize terminal cursor strings (`None`, `""`, `"0"`) to `None`.
#[must_use]
pub fn normalize_cursor_str(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() || text == "0" {
        None
    } else {
        Some(text.to_owned())
    }
}

/// Primary face (left, top, width, height) in fractions of the full image.
pub type NormalizedFaceBox = (f64, f64, f64, f64);

/// Persisted photo lifecycle stored in `photos.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoStatus {
    Pending,
    Uploaded,
    Trashed,
    Duplicate,
    Gif,
    NoFace,
    MultiFace,
    InvalidRatio,
    Failed,
}

impl PhotoStatus {
    /// Return `true` when this photo status is terminal and leaves the pending queue.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending)
    }
}

impl_status_str!(
    PhotoStatus,
    "Return the canonical persisted string value stored in `photos.status`.",
    {
        Pending => PHOTO_PENDING,
        Uploaded => PHOTO_UPLOADED,
        Trashed => PHOTO_TRASHED,
        Duplicate => PHOTO_DUPLICATE,
        Gif => PHOTO_GIF,
        NoFace => PHOTO_NO_FACE,
        MultiFace => PHOTO_MULTI_FACE,
        InvalidRatio => PHOTO_INVALID_RATIO,
        Failed => PHOTO_FAILED,
    }
);

/// Persisted post lifecycle stored in `posts.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostStatus {
    Pending,
    Done,
    Skipped,
    Failed,
}

impl_status_str!(
    PostStatus,
    "Return the canonical persisted string value stored in `posts.status`.",
    {
        Pending => POST_PENDING,
        Done => POST_DONE,
        Skipped => POST_SKIPPED,
        Failed => POST_FAILED,
    }
);

/// Persisted caption lifecycle stored in `photos.caption_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaptionStatus {
    #[default]
    #[serde(rename = "")]
    Pending,
    #[serde(rename = "applied")]
    Applied,
    #[serde(rename = "failed")]
    Failed,
}

impl_status_str!(
    CaptionStatus,
    "Return the canonical persisted string value stored in `photos.caption_status`.",
    {
        Pending => "",
        Applied => CAPTION_APPLIED,
        Failed => CAPTION_FAILED,
    }
);

/// Persisted sync-run outcome stored in `sync_runs.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Completed,
    Interrupted,
    Failed,
}

impl_status_str!(
    RunStatus,
    "Return the canonical persisted string value stored in `sync_runs.status`.",
    {
        Completed => "completed",
        Interrupted => "interrupted",
        Failed => "failed",
    }
);

/// Uploaded photo needing Google Photos caption application.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionPhotoRow {
    pub uid: String,
    pub pid: String,
    pub post_id: String,
    pub dedup_key: String,
    pub media_key: Option<String>,
    pub filename: Option<String>,
    pub album_name: Option<String>,
    pub caption_status: CaptionStatus,
    pub caption_attempts: i64,
    pub content: Option<String>,
    pub posted_at: Option<String>,
    pub source: Option<String>,
    pub bid: Option<String>,
}

/// Uploaded photo missing a Google Photos `dedup_key`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingDedupPhotoRow {
    pub uid: String,
    pub pid: String,
    pub filename: String,
}

/// Uploaded photo qualifying for Google Photos favorite marking.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FavoritePhotoRow {
    pub uid: String,
    pub pid: String,
    pub post_id: String,
    pub dedup_key: String,
    pub media_key: Option<String>,
    pub filename: Option<String>,
    pub album_name: Option<String>,
    pub photo_score: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_cursor_strings() {
        assert_eq!(normalize_cursor_str(None), None);
        assert_eq!(normalize_cursor_str(Some("")), None);
        assert_eq!(normalize_cursor_str(Some("   ")), None);
        assert_eq!(normalize_cursor_str(Some("0")), None);
        assert_eq!(normalize_cursor_str(Some(" 0 \n")), None);
        assert_eq!(
            normalize_cursor_str(Some(" 123456 ")),
            Some("123456".to_owned())
        );
    }

    #[test]
    fn roundtrips_status_enums() {
        for status in [
            PhotoStatus::Pending,
            PhotoStatus::Uploaded,
            PhotoStatus::Trashed,
            PhotoStatus::Duplicate,
            PhotoStatus::Gif,
            PhotoStatus::NoFace,
            PhotoStatus::MultiFace,
            PhotoStatus::InvalidRatio,
            PhotoStatus::Failed,
        ] {
            assert_eq!(status.to_string(), status.as_str());
            assert_eq!(status.as_str().parse::<PhotoStatus>().unwrap(), status);
        }
        assert!(!PhotoStatus::Pending.is_terminal());
        assert!(PhotoStatus::Uploaded.is_terminal());

        for status in [
            PostStatus::Pending,
            PostStatus::Done,
            PostStatus::Skipped,
            PostStatus::Failed,
        ] {
            assert_eq!(status.to_string(), status.as_str());
            assert_eq!(status.as_str().parse::<PostStatus>().unwrap(), status);
        }

        for status in [
            CaptionStatus::Pending,
            CaptionStatus::Applied,
            CaptionStatus::Failed,
        ] {
            assert_eq!(status.to_string(), status.as_str());
            assert_eq!(status.as_str().parse::<CaptionStatus>().unwrap(), status);
        }

        for status in [
            RunStatus::Completed,
            RunStatus::Interrupted,
            RunStatus::Failed,
        ] {
            assert_eq!(status.to_string(), status.as_str());
            assert_eq!(status.as_str().parse::<RunStatus>().unwrap(), status);
        }

        assert_eq!(
            "bogus".parse::<PhotoStatus>(),
            Err(ParseStatusError("bogus".to_owned()))
        );
    }
}
