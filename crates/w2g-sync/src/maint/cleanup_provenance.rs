//! Match exact cleanup sources without treating user punctuation as delimiters.

use w2g_core::cleanup_notes::{
    ARCHIVE_SOURCES_PREFIX, MANUAL_ARCHIVE_PREFIX, TRASH_SOURCES_PREFIX,
};
use w2g_core::constants::MAX_ERROR_TEXT;

pub(super) const ARCHIVED_WITHOUT_SOURCE: &str = "archive";
const AMBIGUOUS_ARCHIVE_ORIGIN: &str = "cleanup:archive-origin-unknown:v1";

/// Source tokens use the same explicit spellings accepted by bulk restore.
fn is_trash_source(note: &str) -> bool {
    note.strip_prefix("search:")
        .or_else(|| note.strip_prefix("collection:"))
        .is_some_and(|label| !label.is_empty())
}

fn encode(prefix: &str, sources: Vec<String>) -> String {
    let sources = sources.into_iter().map(serde_json::Value::String).collect();
    format!("{prefix}{}", serde_json::Value::Array(sources))
}

pub(super) fn archive_note(sources: Vec<String>) -> String {
    encode(ARCHIVE_SOURCES_PREFIX, sources)
}

pub(super) fn trash_note(sources: Vec<String>) -> String {
    // Keep the old useful single-source display when it is unambiguous and won't be truncated.
    if let [source] = sources.as_slice()
        && legacy_trash_single(source)
    {
        return source.clone();
    }
    encode(TRASH_SOURCES_PREFIX, sources)
}

fn decode(json: &str) -> Vec<String> {
    // Bad or truncated structured records fail closed.
    serde_json::from_str::<Vec<String>>(json)
        .ok()
        .filter(|sources| sources.iter().all(|source| is_trash_source(source)))
        .unwrap_or_default()
}

fn legacy_trash_single(note: &str) -> bool {
    // Anything at the old storage cap could have been truncated. The old
    // joined form is indistinguishable from one literal label with the same punctuation.
    note.chars().count() < MAX_ERROR_TEXT
        && is_trash_source(note)
        && !note.contains(", search:")
        && !note.contains(", collection:")
}

pub(super) fn trash_sources(note: &str) -> Vec<String> {
    if let Some(json) = note.strip_prefix(TRASH_SOURCES_PREFIX) {
        decode(json)
    } else if legacy_trash_single(note) {
        vec![note.to_owned()]
    } else {
        Vec::new()
    }
}

pub(super) fn trash_note_from_archive(existing: Option<&str>) -> String {
    let Some(note) = existing else {
        return ARCHIVED_WITHOUT_SOURCE.to_owned();
    };
    let sources = if let Some(json) = note.strip_prefix(ARCHIVE_SOURCES_PREFIX) {
        let decoded = decode(json);
        if decoded.is_empty() {
            return AMBIGUOUS_ARCHIVE_ORIGIN.to_owned();
        }
        decoded
    } else if note.starts_with(MANUAL_ARCHIVE_PREFIX) {
        Vec::new()
    } else if note == "archive:manual"
        || note.starts_with("archive:manual:")
        || note.starts_with("archive:collection:")
        || note.contains(", archive:")
        || note.chars().count() >= MAX_ERROR_TEXT
    {
        return AMBIGUOUS_ARCHIVE_ORIGIN.to_owned();
    } else if let Some(label) = note
        .strip_prefix("archive:")
        .filter(|label| !label.is_empty())
    {
        vec![format!("search:{label}")]
    } else {
        Vec::new()
    };
    if sources.is_empty() {
        ARCHIVED_WITHOUT_SOURCE.to_owned()
    } else {
        trash_note(sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_joined_archive_cannot_be_reclassified_as_manual_or_split_into_guesses() {
        let note = trash_note_from_archive(Some("archive:old, archive:collection:other"));
        assert_ne!(note, ARCHIVED_WITHOUT_SOURCE);
        assert_eq!(trash_sources(&note), Vec::<String>::new());
    }

    #[test]
    fn legacy_archive_category_collisions_are_not_bulk_restore_sources() {
        for old in [
            "archive:manual",
            "archive:manual:written note",
            "archive:collection:could also be a literal keyword",
        ] {
            let note = trash_note_from_archive(Some(old));
            assert_ne!(note, ARCHIVED_WITHOUT_SOURCE);
            assert_eq!(trash_sources(&note), Vec::<String>::new());
        }
    }

    #[test]
    fn future_manual_and_search_manual_are_distinct() {
        let note = format!("{MANUAL_ARCHIVE_PREFIX}typed text");
        let manual = trash_note_from_archive(Some(&note));
        assert_eq!(manual, ARCHIVED_WITHOUT_SOURCE);
        let automated =
            trash_note_from_archive(Some(&archive_note(vec!["search:manual".to_owned()])));
        assert_eq!(trash_sources(&automated), vec!["search:manual".to_owned()]);
    }
}
