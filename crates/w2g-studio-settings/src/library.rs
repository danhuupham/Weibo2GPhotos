//! Independent, in-process drafts for the four library settings pages.
pub(super) mod device;
pub(super) mod selectors;
#[cfg(all(test, windows, feature = "gpui-ui-test", debug_assertions))]
mod tests;
mod trash;
mod view;

use crate::{Section, SettingsPane};
use gpui::{App, Context, SharedString, Subscription, Window, prelude::*};
use gpui_component::input::{AnyInputState, InputEvent, InputState, TextareaState};
use w2g_core::config_profiles::{ConfigDocument, KeywordScope, split_comma_tokens};
use w2g_desktop::config_service::ConfigGroup;
use w2g_studio_core::locale::{message, tr};

struct Text {
    label: &'static str,
    initial: String,
    input: AnyInputState,
    _subscription: Subscription,
}

impl Text {
    fn new(
        group: ConfigGroup,
        label: &'static str,
        initial: String,
        lines: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Self {
        let change = move |pane: &mut SettingsPane,
                           event: &InputEvent,
                           cx: &mut Context<'_, SettingsPane>| {
            if matches!(event, InputEvent::Change) {
                pane.edit_library(group, |_| {}, cx);
            }
        };
        let (input, subscription) = if lines {
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 5)
                    .default_value(initial.clone())
            });
            let sub = cx.subscribe(&input, move |pane, _, event, cx| change(pane, event, cx));
            (AnyInputState::Textarea(input), sub)
        } else {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.clone()));
            let sub = cx.subscribe(&input, move |pane, _, event, cx| change(pane, event, cx));
            (AnyInputState::Input(input), sub)
        };
        Self {
            label,
            initial,
            input,
            _subscription: subscription,
        }
    }

    fn value(&self, cx: &App) -> SharedString {
        self.input.value(cx)
    }

    fn changed(&self, cx: &App) -> bool {
        self.value(cx) != self.initial
    }

    fn albums(&self, original: &[String], cx: &App) -> Vec<String> {
        if !self.changed(cx) {
            return original.to_vec();
        }
        self.value(cx)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

struct Scope {
    limited: bool,
    include: Text,
    exclude: Text,
}

impl Scope {
    fn new(
        only: Option<&[String]>,
        except: &[String],
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Self {
        Self {
            limited: only.is_some(),
            include: Text::new(
                ConfigGroup::Search,
                "Included albums",
                only.unwrap_or_default().join("\n"),
                true,
                window,
                cx,
            ),
            exclude: Text::new(
                ConfigGroup::Search,
                "Excluded albums",
                except.join("\n"),
                true,
                window,
                cx,
            ),
        }
    }

    fn read(
        &self,
        only: Option<&[String]>,
        except: &[String],
        cx: &App,
    ) -> (Option<Vec<String>>, Vec<String>) {
        (
            self.limited
                .then(|| self.include.albums(only.unwrap_or_default(), cx)),
            self.exclude.albums(except, cx),
        )
    }
}

struct Keyword {
    query: Text,
    scope: Scope,
    expanded: bool,
}

impl Keyword {
    fn new(
        query: &str,
        scope: &KeywordScope,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Self {
        let (only, except) = Self::filters(scope);
        Self {
            query: Text::new(
                ConfigGroup::Search,
                "Keyword",
                query.into(),
                false,
                window,
                cx,
            ),
            scope: Scope::new(only, except, window, cx),
            expanded: false,
        }
    }

    fn filters(scope: &KeywordScope) -> (Option<&[String]>, &[String]) {
        match scope {
            KeywordScope::All => (None, &[][..]),
            KeywordScope::Filtered { only, except } => (only.as_deref(), except.as_slice()),
        }
    }

    fn value(&self, original: &KeywordScope, cx: &App) -> (String, KeywordScope) {
        let (only, except) = Self::filters(original);
        let (only, except) = self.scope.read(only, except, cx);
        let scope = if only.is_none() && except.is_empty() {
            KeywordScope::All
        } else {
            KeywordScope::Filtered { only, except }
        };
        (self.query.value(cx).to_string(), scope)
    }
}

struct Override {
    threshold: Text,
    uids: Text,
}

impl Override {
    fn new(
        key: &str,
        ids: &[String],
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Self {
        Self {
            threshold: Text::new(
                ConfigGroup::Duplicates,
                "Distance",
                key.into(),
                false,
                window,
                cx,
            ),
            uids: Text::new(
                ConfigGroup::Duplicates,
                "UIDs separated by commas",
                ids.join(", "),
                false,
                window,
                cx,
            ),
        }
    }
}

struct Field {
    id: &'static str,
    text: Text,
    apply: fn(&mut ConfigDocument, &str) -> Result<(), ()>,
}

pub(super) struct Draft {
    pub(super) group: ConfigGroup,
    saved: ConfigDocument,
    values: ConfigDocument,
    fields: Vec<Field>,
    scope: Option<Scope>,
    keywords: Vec<Keyword>,
    keywords_open: bool,
    overrides: Vec<Override>,
    pub(super) dirty: bool,
    error: Option<String>,
    just_saved: bool,
}

impl Draft {
    fn new(
        group: ConfigGroup,
        doc: &ConfigDocument,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Self {
        let mut fields = Vec::new();
        macro_rules! number {
            ($section:ident.$key:ident, $label:literal) => {
                fields.push(Field {
                    id: stringify!($key),
                    text: Text::new(
                        group,
                        $label,
                        doc.$section.$key.to_string(),
                        false,
                        window,
                        cx,
                    ),
                    apply: |next, raw| {
                        next.$section.$key = raw.trim().parse().map_err(|_| ())?;
                        Ok(())
                    },
                });
            };
        }
        let mut scope = None;
        let mut keywords = Vec::new();
        let mut overrides = Vec::new();
        match group {
            ConfigGroup::Performance => {
                number!(runtime.download_ceiling, "Concurrent downloads");
                number!(runtime.upload_ceiling, "Concurrent uploads");
                number!(runtime.cpu_threads, "CPU threads");
                number!(runtime.ready_pool_mb, "Ready queue (MiB)");
                number!(discovery.wall_page_delay, "Page delay (seconds)");
                fields.push(Field {
                    id: "feed_group_id",
                    text: Text::new(
                        group,
                        "Feed group ID",
                        doc.discovery.feed_group_id.clone(),
                        false,
                        window,
                        cx,
                    ),
                    apply: |next, raw| {
                        next.discovery.feed_group_id = raw.trim().into();
                        Ok(())
                    },
                });
            }
            ConfigGroup::Photos => {
                number!(screening.face_confidence_threshold, "Face confidence (0–1)");
                number!(screening.min_face_ratio, "Minimum face ratio (0–1)");
                number!(
                    screening.multi_face_confidence_threshold,
                    "Additional face confidence (0–1)"
                );
                fields.push(Field {
                    id: "aspect_ratios",
                    text: Text::new(
                        group,
                        "Aspect ratios separated by commas",
                        doc.screening.aspect_ratios.join(", "),
                        false,
                        window,
                        cx,
                    ),
                    apply: |next, raw| {
                        next.screening.aspect_ratios = split_comma_tokens(raw);
                        Ok(())
                    },
                });
                number!(favorites.min_score, "Minimum favorite score (0–100)");
            }
            ConfigGroup::Duplicates => {
                number!(phash.same_uid_threshold, "Same UID distance");
                number!(phash.cross_uid_threshold, "Cross-UID distance");
                overrides = doc
                    .phash
                    .same_uid_overrides
                    .iter()
                    .map(|(key, ids)| Override::new(key, ids, window, cx))
                    .collect();
            }
            ConfigGroup::Search => {
                let search = &doc.search_trash;
                scope = Some(Scope::new(
                    search.include_albums.as_deref(),
                    &search.exclude_albums,
                    window,
                    cx,
                ));
                keywords = search
                    .keywords
                    .iter()
                    .map(|(query, scope)| Keyword::new(query, scope, window, cx))
                    .collect();
            }
        }
        Self {
            group,
            saved: doc.clone(),
            values: doc.clone(),
            fields,
            scope,
            keywords,
            keywords_open: false,
            overrides,
            dirty: false,
            error: None,
            just_saved: false,
        }
    }

    fn request(&self, cx: &App) -> Result<ConfigDocument, String> {
        let mut next = self.values.clone();
        for field in self.fields.iter().filter(|field| field.text.changed(cx)) {
            (field.apply)(&mut next, &field.text.value(cx))
                .map_err(|()| message("Check the value for {}.", &[&tr(field.text.label)]))?;
        }
        if let Some(scope) = &self.scope {
            let search = &mut next.search_trash;
            (search.include_albums, search.exclude_albums) =
                scope.read(search.include_albums.as_deref(), &search.exclude_albums, cx);
            search.keywords.clear();
            for row in &self.keywords {
                let original = self
                    .saved
                    .search_trash
                    .keywords
                    .get(&row.query.initial)
                    .unwrap_or(&KeywordScope::All);
                let (query, filter) = row.value(original, cx);
                if query.trim().is_empty() || search.keywords.insert(query, filter).is_some() {
                    return Err(tr("Each keyword must be unique and nonempty.").into());
                }
            }
        }
        if self.group == ConfigGroup::Duplicates {
            let map = &mut next.phash.same_uid_overrides;
            map.clear();
            for row in &self.overrides {
                let key = row.threshold.value(cx).to_string();
                let ids = if row.uids.changed(cx) {
                    split_comma_tokens(&row.uids.value(cx))
                } else {
                    self.saved
                        .phash
                        .same_uid_overrides
                        .get(&row.threshold.initial)
                        .cloned()
                        .unwrap_or_default()
                };
                if key.trim().is_empty() || map.insert(key, ids).is_some() {
                    return Err(tr("Enter each distance once and group its UIDs together.").into());
                }
            }
        }
        Ok(next)
    }

    fn changed(&self, cx: &App) -> bool {
        self.fields.iter().any(|f| f.text.changed(cx))
            || !self
                .request(cx)
                .is_ok_and(|doc| self.group.unchanged(&self.saved, &doc))
    }
}

impl SettingsPane {
    // A mode selection also saves the archive permission shared with Trash rules.
    pub(super) fn adopt_cleanup_mode(&mut self, mode: crate::ScheduledCleanup, cx: &App) {
        let Some(draft) = self
            .library
            .iter_mut()
            .find(|d| d.group == ConfigGroup::Search && d.dirty)
        else {
            return;
        };
        let saved = &mut draft.saved.search_trash;
        let edited = &mut draft.values.search_trash;
        let grant =
            w2g_platform::desktop_config::CleanupModeSettings::selected(mode).archive_allowed;
        if edited.scheduled_archive_allow_all_albums == saved.scheduled_archive_allow_all_albums {
            edited.scheduled_archive_allow_all_albums = grant;
        }
        saved.scheduled_archive_allow_all_albums = grant;
        saved.scheduled_cleanup = mode;
        edited.scheduled_cleanup = mode;
        draft.dirty = draft.changed(cx);
    }

    pub(super) fn bind_library(
        &mut self,
        doc: &ConfigDocument,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        for section in Section::ALL {
            let Section::Library(group) = section else {
                continue;
            };
            if let Some(draft) = self.library.iter_mut().find(|d| d.group == group) {
                if !draft.dirty && !group.unchanged(&draft.saved, doc) {
                    *draft = Draft::new(group, doc, window, cx);
                }
            } else {
                self.library.push(Draft::new(group, doc, window, cx));
            }
        }
    }

    fn edit_library(
        &mut self,
        group: ConfigGroup,
        edit: impl FnOnce(&mut Draft),
        cx: &mut Context<'_, Self>,
    ) {
        if self.saving_settings == Some(Section::Library(group)) {
            return;
        }
        if let Some(draft) = self.library.iter_mut().find(|d| d.group == group) {
            edit(draft);
            draft.dirty = draft.changed(cx);
            draft.error = None;
            draft.just_saved = false;
            cx.notify();
        }
    }

    pub(super) fn revert_library(
        &mut self,
        group: Option<ConfigGroup>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let mut refresh = false;
        for draft in &mut self.library {
            if group.is_none_or(|g| draft.group == g)
                && draft.dirty
                && self.saving_settings != Some(Section::Library(draft.group))
            {
                *draft = Draft::new(draft.group, &draft.saved, window, cx);
                refresh = true;
            }
        }
        if refresh {
            self.refresh(window, cx);
            cx.notify();
        }
    }

    fn library_editable(&self, group: ConfigGroup) -> bool {
        !self.runtime.is_demo()
            && self.saving_settings.is_none()
            && self.app.as_ref().is_some_and(|app| {
                app.config_error.is_none()
                    || (group == ConfigGroup::Search
                        && app.config_error.as_deref()
                            == Some(w2g_core::config_profiles::UNSUPPORTED_COLLECTION))
            })
    }

    pub(super) fn save_library(
        &mut self,
        group: ConfigGroup,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.library_editable(group) {
            return;
        }
        let Some(draft) = self
            .library
            .iter_mut()
            .find(|d| d.group == group && d.dirty)
        else {
            return;
        };
        let next = match draft.request(cx) {
            Ok(doc) => doc,
            Err(message) => {
                draft.error = Some(message);
                self.reveal_library_error(group, cx);
                cx.notify();
                return;
            }
        };
        draft.error = None;
        let expected = draft.saved.clone();
        self.begin_settings_save(Section::Library(group), cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            runtime
                .update_library_settings_sync(group, &expected, &next)
                .map(|()| next)
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |pane, window, cx| {
                pane.finish_settings_save(cx);
                if let Some(draft) = pane.library.iter_mut().find(|d| d.group == group) {
                    match result {
                        Ok(next) => {
                            *draft = Draft::new(group, &next, window, cx);
                            draft.just_saved = true;
                        }
                        Err(err) => {
                            draft.error = Some(err.message);
                            pane.reveal_library_error(group, cx);
                        }
                    }
                }
                pane.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
