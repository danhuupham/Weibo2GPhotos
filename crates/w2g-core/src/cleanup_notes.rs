//! Structured provenance prefixes shared by cleanup storage and archive state checks.

pub const ARCHIVE_SOURCES_PREFIX: &str = "cleanup:archive:v1:";
pub const TRASH_SOURCES_PREFIX: &str = "cleanup:trash:v1:";
pub const MANUAL_ARCHIVE_PREFIX: &str = "cleanup:manual-archive:v1:";

/// Archived library items retain their uploaded status and carry a local archive note.
#[must_use]
pub fn is_archive_note(note: &str) -> bool {
    note.starts_with("archive:")
        || note.starts_with(ARCHIVE_SOURCES_PREFIX)
        || note.starts_with(MANUAL_ARCHIVE_PREFIX)
}

/// Structured provenance must not be truncated like a diagnostic message.
#[must_use]
pub fn is_structured_cleanup_note(note: &str) -> bool {
    note.starts_with(ARCHIVE_SOURCES_PREFIX) || note.starts_with(TRASH_SOURCES_PREFIX)
}
