use super::{BackendError, ConfigDocument, ConfigError, ConfigService};
use w2g_platform::desktop_config::edit_library_settings;

/// The settings edited together on one Studio page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigGroup {
    Performance,
    Photos,
    Duplicates,
    Search,
}

impl ConfigGroup {
    fn copy(self, from: &ConfigDocument, to: &mut ConfigDocument) {
        match self {
            Self::Performance => {
                to.runtime.clone_from(&from.runtime);
                to.discovery.clone_from(&from.discovery);
            }
            Self::Photos => {
                to.screening.clone_from(&from.screening);
                to.favorites.clone_from(&from.favorites);
                to.metadata.clone_from(&from.metadata);
            }
            Self::Duplicates => to.phash.clone_from(&from.phash),
            Self::Search => to.search_trash.clone_from(&from.search_trash),
        }
    }

    /// Compare only this page. Search order determines which queries get budget first.
    #[must_use]
    pub fn unchanged(self, saved: &ConfigDocument, actual: &ConfigDocument) -> bool {
        match self {
            Self::Performance => {
                saved.runtime == actual.runtime && saved.discovery == actual.discovery
            }
            Self::Photos => {
                saved.screening == actual.screening
                    && saved.favorites == actual.favorites
                    && saved.metadata == actual.metadata
            }
            Self::Duplicates => saved.phash == actual.phash,
            Self::Search => {
                saved.search_trash == actual.search_trash
                    && saved
                        .search_trash
                        .keywords
                        .keys()
                        .eq(actual.search_trash.keywords.keys())
            }
        }
    }
}

impl ConfigService {
    pub(crate) fn save_library_settings(
        &self,
        group: ConfigGroup,
        expected: &ConfigDocument,
        draft: &ConfigDocument,
    ) -> Result<(), BackendError> {
        self.require_live()?;
        let _guard = w2g_core::lock_mutex(&self.write_lock);
        let _os = self.config_os_lock()?;
        const CHANGED: &str = "These settings changed on disk. Revert the draft and try again.";
        edit_library_settings(&self.config_path, |current| {
            if !group.unchanged(expected, current) {
                return Err(ConfigError::Validation(CHANGED.to_owned()));
            }
            let mode = current.search_trash.scheduled_cleanup;
            group.copy(draft, current);
            // Only the schedule editor can select a different cleanup mode.
            current.search_trash.scheduled_cleanup = mode;
            Ok(())
        })
        .map_err(|err| match err {
            ConfigError::Validation(message) if message == CHANGED => {
                BackendError::conflict(message)
            }
            other => BackendError::bad_request(other.to_string()),
        })?;
        self.invalidate_cache();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BackendErrorKind;
    use w2g_core::config::load_config_doc;
    use w2g_core::config_profiles::KeywordScope;

    #[test]
    fn duplicate_settings_ignore_legacy_trash_flag_without_rewriting_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let service = ConfigService::new(
            tmp.path().into(),
            path.clone(),
            tmp.path().join("test.sqlite3"),
        );
        let original = "# keep legacy input\n[safety]\ntrash_displaced_duplicates = false\n[phash]\nsame_uid_threshold = 1 # threshold\ncross_uid_threshold = 4\n";
        std::fs::write(&path, original).unwrap();
        let saved = load_config_doc(&path).unwrap();
        let mut draft = saved.clone();
        draft.phash.same_uid_threshold = 2;
        // An obsolete flag changed after the draft was opened is not a
        // conflict, and editing this page preserves its unrelated raw text.
        let changed = original.replace("false", "true");
        std::fs::write(&path, &changed).unwrap();
        service
            .save_library_settings(ConfigGroup::Duplicates, &saved, &draft)
            .unwrap();
        assert_eq!(load_config_doc(&path).unwrap(), draft);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            changed.replace("1 # threshold", "2 # threshold")
        );
    }

    #[test]
    fn library_edits_preserve_other_drafts_and_refuse_stale_or_invalid_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let service = ConfigService::new(
            tmp.path().into(),
            path.clone(),
            tmp.path().join("test.sqlite3"),
        );
        let original = "\u{feff}# keep\r\n[runtime]\r\ncpu_threads = 3 # threads\r\n[search_trash]\r\ninclude_albums = []\r\n[search_trash.keywords]\r\nz = 'all' # first\r\na = 'all'\r\n";
        std::fs::write(&path, original).unwrap();
        let saved = load_config_doc(&path).unwrap();
        let mut draft = saved.clone();
        draft.runtime.cpu_threads = 5;
        draft.search_trash.include_albums = None;
        draft.search_trash.collections.push("Receipts".into());
        draft.search_trash.keywords.insert(
            "query".into(),
            KeywordScope::Filtered {
                only: Some(vec![]),
                except: vec!["A".into()],
            },
        );
        service
            .save_library_settings(ConfigGroup::Performance, &saved, &draft)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original.replace("3 #", "5 #")
        );
        service
            .save_library_settings(ConfigGroup::Search, &saved, &draft)
            .unwrap();
        let latest = load_config_doc(&path).unwrap();
        assert_eq!(latest, draft);
        assert!(
            latest
                .search_trash
                .keywords
                .keys()
                .map(String::as_str)
                .eq(["z", "a", "query"])
        );
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("z = 'all' # first\r\n")
        );
        let bytes = std::fs::read(&path).unwrap();
        draft.runtime.cpu_threads = 500;
        assert_eq!(
            service
                .save_library_settings(ConfigGroup::Performance, &saved, &draft)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        assert!(
            service
                .save_library_settings(ConfigGroup::Performance, &latest, &draft)
                .is_err()
        );
        let mut reordered = latest.clone();
        reordered.search_trash.keywords.swap_indices(0, 1);
        assert!(
            service
                .save_library_settings(ConfigGroup::Search, &reordered, &draft)
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
