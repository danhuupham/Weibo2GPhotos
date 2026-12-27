//! Keyboard command palette. The root owns opening/closing and routes typed actions.

use crate::desktop::gpui_ui::locale::{message, tr};
use std::time::Duration;

use gpui::{
    Action, App, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle, Focusable as _,
    IntoElement, KeyBinding, KeyDownEvent, Render, Role, ScrollHandle, SharedString, Task, Window,
    actions, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, IconName, IndexPath, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants as _},
    command::{Command, CommandItem, CommandState},
    empty::{Empty, EmptyDescription, EmptyHeader},
    h_flex,
    kbd::Kbd,
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    v_flex,
};
use w2g_core::text::vietnamese_fold;

use super::{StudioRoute, Workspace};
use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::types::{AlbumConfigDto, HanMode, SinoLookupReq, SinoLookupRespDto};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LauncherJob {
    FullSync,
    StopSync { job_id: u64 },
}

impl LauncherJob {
    const fn text(self) -> &'static str {
        match self {
            Self::FullSync => "Run full sync",
            Self::StopSync { .. } => "Stop sync gracefully",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LauncherAction {
    Navigate(StudioRoute),
    Sync(LauncherJob),
    InspectSyncPlan,
    CycleTheme,
    Refresh,
    Activity,
    Close,
}

struct Entry {
    text: SharedString,
    action: LauncherAction,
}

fn matching_entries(
    query: &str,
    albums: Option<&[AlbumConfigDto]>,
    job: Option<LauncherJob>,
) -> Vec<Entry> {
    let query = vietnamese_fold(query.trim());
    let matches = |text: &str| query.is_empty() || vietnamese_fold(text).contains(&query);
    let mut entries = Workspace::MAIN
        .into_iter()
        .filter(|workspace| matches(workspace.label()) || matches(tr(workspace.label())))
        .map(|workspace| Entry {
            text: tr(workspace.label()).into(),
            action: LauncherAction::Navigate(StudioRoute::Workspace(workspace)),
        })
        .collect::<Vec<_>>();
    if let Some(job) = job
        && (matches(job.text()) || matches(tr(job.text())))
    {
        entries.push(Entry {
            text: tr(job.text()).into(),
            action: LauncherAction::Sync(job),
        });
    }
    if matches("Inspect sync plan") || matches(tr("Inspect sync plan")) {
        entries.push(Entry {
            text: tr("Inspect sync plan").into(),
            action: LauncherAction::InspectSyncPlan,
        });
    }
    if matches("Activity") || matches(tr("Activity")) || matches("jobs diagnostics") {
        entries.push(Entry {
            text: tr("Activity").into(),
            action: LauncherAction::Activity,
        });
    }
    let theme_label = tr("Cycle color scheme");
    if matches("Cycle color scheme")
        || matches("Cycle Appearance Theme")
        || matches(tr("Cycle Appearance Theme"))
        || matches(theme_label)
        || matches("cycle theme dark light system")
    {
        entries.push(Entry {
            text: theme_label.into(),
            action: LauncherAction::CycleTheme,
        });
    }
    entries.extend(
        albums
            .unwrap_or_default()
            .iter()
            .filter(|album| {
                matches(&album.name)
                    || album.han.as_deref().is_some_and(matches)
                    || album.uids.iter().any(|uid| matches(uid))
            })
            .flat_map(|album| {
                [
                    Entry {
                        text: message("Open album photos · {}", &[&album.name]).into(),
                        action: LauncherAction::Navigate(StudioRoute::PhotosAlbum(
                            album.name.clone(),
                        )),
                    },
                    Entry {
                        text: message("Edit album · {}", &[&album.name]).into(),
                        action: LauncherAction::Navigate(StudioRoute::SelectAlbum(
                            album.name.clone(),
                        )),
                    },
                ]
            }),
    );
    // Keep an album that matches the same search ahead of the refresh command.
    let refresh = "Refresh Studio";
    if matches(refresh) || matches(tr(refresh)) {
        entries.push(Entry {
            text: tr(refresh).into(),
            action: LauncherAction::Refresh,
        });
    }
    // Only use the fallback after the saved album lookup settles.
    if entries.is_empty() && albums.is_some() {
        entries.extend(
            super::settings::search_sections(&query).map(|section| Entry {
                text: message("Settings · {}", &[&section.label()]).into(),
                action: LauncherAction::Navigate(StudioRoute::Settings(section)),
            }),
        );
    }
    entries
}

actions!(studio_launcher, [MoveUp, MoveDown, Close]);

#[derive(Action, Clone, PartialEq)]
#[action(namespace = studio_launcher, no_json, no_register)]
struct ChooseEntry {
    generation: usize,
    action: LauncherAction,
}

#[derive(Default)]
enum Lookup {
    #[default]
    Idle,
    Loading,
    Ready(String),
    Failed(String),
}

pub(super) struct Launcher {
    runtime: DesktopRuntime,
    command: Entity<CommandState>,
    entries: Vec<Entry>,
    albums: Vec<AlbumConfigDto>,
    job: Option<LauncherJob>,
    query: SharedString,
    generation: usize,
    config_warning: Option<String>,
    config_focus: FocusHandle,
    config_scroll: ScrollHandle,
    loading_albums: bool,
    lookup: Lookup,
    lookup_focus: FocusHandle,
    lookup_scroll: ScrollHandle,
    translation_task: Option<Task<()>>,
}

impl Launcher {
    pub(super) fn bind_keys(cx: &mut App) {
        let command = Some("StudioLauncher > Command");
        // Kit normally wraps selection and clears a nonempty query on Escape.
        // Studio clamps the ends and a single Escape always closes.
        let toggle = if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        };
        cx.bind_keys([
            KeyBinding::new(toggle, Close, Some("StudioLauncher")),
            KeyBinding::new("up", MoveUp, command),
            KeyBinding::new("down", MoveDown, command),
            KeyBinding::new("escape", Close, command),
            KeyBinding::new("escape", Close, Some("StudioLauncher")),
        ]);
    }

    pub(super) fn new(
        runtime: DesktopRuntime,
        job: Option<LauncherJob>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let command = cx.new(|cx| CommandState::new(window, cx));
        let local = runtime.clone();
        let read = cx.background_spawn(async move { local.get_config_sync() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            let _ = this.update_in(cx, |launcher, _, cx| {
                launcher.loading_albums = false;
                launcher.albums = config.albums;
                launcher.config_warning = config.error;
                if !is_lookup_query(&launcher.query) {
                    launcher.refresh_entries();
                }
                cx.notify();
            });
        })
        .detach();
        Self {
            runtime,
            command,
            entries: matching_entries("", None, job),
            albums: Vec::new(),
            job,
            query: SharedString::default(),
            generation: 0,
            config_warning: None,
            config_focus: cx.focus_handle().tab_stop(true),
            config_scroll: ScrollHandle::new(),
            loading_albums: true,
            lookup: Lookup::Idle,
            lookup_focus: cx.focus_handle().tab_stop(true),
            lookup_scroll: ScrollHandle::new(),
            translation_task: None,
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.command.focus_handle(cx).focus(window, cx);
    }

    fn refresh_entries(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries = if is_lookup_query(&self.query) {
            Vec::new()
        } else {
            matching_entries(
                &self.query,
                (!self.loading_albums).then_some(self.albums.as_slice()),
                self.job,
            )
        };
    }

    fn update_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Kit reports edits after releasing its command-state borrow. Ignore an
        // older notification if the field has already changed again.
        if self.command.read(cx).query(cx).as_ref() != query || self.query.as_ref() == query {
            return;
        }
        self.query = query.into();
        self.translation_task = None;
        self.lookup = Lookup::Idle;
        self.lookup_scroll.set_offset(gpui::Point::default());
        self.refresh_entries();
        if let Some(term) = lookup_term(query).filter(|term| !term.is_empty()) {
            self.lookup = Lookup::Loading;
            self.start_lookup(term.to_owned(), window, cx);
        }
        cx.notify();
    }

    fn start_lookup(&mut self, text: String, window: &Window, cx: &mut Context<'_, Self>) {
        let generation = self.generation;
        let runtime = self.runtime.clone();
        let timer = cx.background_executor().timer(Duration::from_millis(220));
        let task = cx.background_spawn(async move {
            timer.await;
            let reverse = !text
                .chars()
                .any(|ch| matches!(ch, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'));
            runtime.lookup_sino_sync(&SinoLookupReq {
                text,
                reverse,
                hanmode: Some(HanMode::Simp),
            })
        });
        self.translation_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |launcher, _, cx| {
                if launcher.generation != generation
                    || launcher.command.read(cx).query(cx) != launcher.query
                {
                    return;
                }
                launcher.lookup = match result {
                    Ok(result) => Lookup::Ready(translation_summary(result)),
                    Err(err) => Lookup::Failed(err.message),
                };
                cx.notify();
            });
        }));
    }

    fn move_selection(&self, down: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        let command = self.command.read(cx);
        if self.entries.is_empty() || command.query(cx) != self.query {
            return;
        }
        let selected = command.selected_index().map_or(0, |path| path.row);
        let next = if down {
            selected.saturating_add(1).min(self.entries.len() - 1)
        } else {
            selected.saturating_sub(1)
        };
        self.command.update(cx, |command, cx| {
            command.set_selected_index(Some(IndexPath::new(next)), window, cx);
        });
    }

    fn choose(&self, choice: &ChooseEntry, cx: &mut Context<'_, Self>) {
        if choice.generation == self.generation
            && self.command.read(cx).query(cx) == self.query
            && self
                .entries
                .iter()
                .any(|entry| entry.action == choice.action)
        {
            cx.emit(choice.action.clone());
        }
    }

    fn command(&self, cx: &Context<'_, Self>) -> Command {
        let target = cx.weak_entity();
        let generation = self.generation;
        Command::new(&self.command)
            .placeholder(tr("Search Studio, or use hv: for Hán–Việt"))
            .aria_label(tr("Search Studio"))
            .filterable(false)
            .bordered(true)
            .max_h(px(364.))
            .items(self.entries.iter().map(|entry| {
                let icon = match &entry.action {
                    LauncherAction::Navigate(route) => route.workspace().icon(),
                    LauncherAction::Sync(_) | LauncherAction::Refresh => IconName::RefreshCw,
                    LauncherAction::CycleTheme => IconName::Palette,
                    LauncherAction::Activity => IconName::Calendar,
                    LauncherAction::InspectSyncPlan => IconName::Search,
                    LauncherAction::Close => IconName::Close,
                };
                CommandItem::new()
                    .icon(icon)
                    .label(entry.text.clone())
                    .action(Box::new(ChooseEntry {
                        generation,
                        action: entry.action.clone(),
                    }))
            }))
            .on_query(move |query, window, cx| {
                let _ = target.update(cx, |launcher, cx| launcher.update_query(query, window, cx));
            })
            // The reserved status slot owns the loading and no-match messages.
            .empty(|_, _, _| gpui::Empty.into_any_element())
    }
}

impl EventEmitter<LauncherAction> for Launcher {}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = super::theme::paint_scope(cx);
        let compact = window.viewport_size().height <= px(720.);
        let lookup_mode = is_lookup_query(&self.query);
        v_flex()
            .id("studio-launcher")
            .debug_selector(|| "studio-launcher".into())
            .key_context("StudioLauncher")
            .on_action(cx.listener(|launcher, _: &MoveUp, window, cx| {
                launcher.move_selection(false, window, cx);
            }))
            .on_action(cx.listener(|launcher, _: &MoveDown, window, cx| {
                launcher.move_selection(true, window, cx);
            }))
            .on_action(cx.listener(|launcher, choice: &ChooseEntry, _, cx| {
                // GPUI delivers the item's typed action after releasing
                // CommandState; never resolve a deferred row index.
                launcher.choose(choice, cx);
            }))
            .on_action(cx.listener(|_, _: &Close, _, cx| cx.emit(LauncherAction::Close)))
            .w_full()
            .max_w(px(700.))
            .min_h_0()
            .max_h_full()
            .gap_2p5()
            .child(
                // GPUI retains mouse-down by element ID. Do not let a
                // release click a different row after the model changes.
                div()
                    .id(("launcher-results-generation", self.generation))
                    .debug_selector(|| "launcher-command-box".into())
                    .min_h_0()
                    .child(self.command(cx)),
            )
            .when(lookup_mode, |el| el.child(self.render_lookup(compact, cx)))
            .child(self.render_status(lookup_mode, cx))
            .child(
                v_flex()
                    .debug_selector(|| "launcher-shortcut-footer".into())
                    .gap_1p5()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        h_flex()
                            .flex_wrap()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_x_3()
                                    .gap_y_1()
                                    .child(shortcut_hint("↑/↓", tr("Navigate")))
                                    .child(shortcut_hint("Enter", tr("Open or run")))
                                    .child(shortcut_hint("Esc", tr("Close"))),
                            )
                            .child(
                                Button::new("launcher-close")
                                    .xsmall()
                                    .ghost()
                                    .label(tr("Close"))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(LauncherAction::Close);
                                    })),
                            ),
                    )
                    .child(tr("hv: sends lookup text to HVDic (hvdic.thivien.net).")),
            )
    }
}

impl Launcher {
    fn render_status(&self, lookup_mode: bool, cx: &App) -> Div {
        // A local read may finish with an error, not just an empty album list.
        // Fit both outcomes in the same lane without moving the command or footer.
        let slot = v_flex().relative().h_8().flex_none().justify_center();
        if let Some(warning) = &self.config_warning {
            return slot
                .child(
                    launcher_viewport(
                        "launcher-config-status",
                        tr("Configuration"),
                        &self.config_scroll,
                        Some(&self.config_focus),
                        cx,
                    )
                    .child(
                        Alert::warning("launcher-config-warning", warning.clone())
                            .xsmall()
                            .py_1()
                            .title(tr("Configuration")),
                    ),
                )
                .vertical_scrollbar(&self.config_scroll);
        }
        slot.when(!lookup_mode && self.loading_albums, |slot| {
            slot.child(pending_bar(
                "launcher-loading-albums",
                tr("Loading saved album titles…"),
            ))
        })
        .when(
            !lookup_mode && !self.loading_albums && self.entries.is_empty(),
            |slot| {
                slot.child(Empty::new().p_0().header(EmptyHeader::new().description(
                    EmptyDescription::new().child(gpui::text!(tr("No matching command or album."))),
                )))
            },
        )
    }

    fn render_lookup(&self, compact: bool, cx: &Context<'_, Self>) -> Div {
        let text = match &self.lookup {
            Lookup::Idle => Some(tr("Type Han characters or Vietnamese syllables after hv:.")),
            Lookup::Loading => None,
            Lookup::Ready(text) | Lookup::Failed(text) => Some(text.as_str()),
        };
        let settled = matches!(self.lookup, Lookup::Ready(_) | Lookup::Failed(_));
        let viewport = launcher_viewport(
            "launcher-lookup-viewport",
            tr("Hán–Việt name lookup"),
            &self.lookup_scroll,
            settled.then_some(&self.lookup_focus),
            cx,
        )
        .p_1()
        .pr_4()
        .when_else(
            matches!(self.lookup, Lookup::Loading),
            |view| {
                view.child(pending_bar(
                    "launcher-han-viet-pending",
                    tr("Looking up Hán–Việt…"),
                ))
            },
            |view| {
                view.children(text.map(|text| {
                    div()
                        .whitespace_normal()
                        .child(gpui::text!(text.to_owned()))
                }))
            },
        );
        v_flex()
            .h(gpui::rems(if compact { 7.5 } else { 10.5 }))
            .min_h_0()
            .gap_2()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(viewport)
                    .vertical_scrollbar(&self.lookup_scroll),
            )
            .child(div().flex().items_center().h_8().flex_none().when(
                matches!(self.lookup, Lookup::Ready(_)),
                |slot| {
                    slot.child(
                        Button::new("copy-han-viet")
                            .debug_selector(|| "copy-han-viet".into())
                            .small()
                            .outline()
                            .label(tr("Copy"))
                            .on_click(cx.listener(|launcher, _, _, cx| {
                                if let Lookup::Ready(text) = &launcher.lookup {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                }
                            })),
                    )
                },
            ))
    }
}

fn launcher_viewport(
    id: &'static str,
    label: &'static str,
    scroll: &ScrollHandle,
    focus: Option<&FocusHandle>,
    cx: &App,
) -> gpui::Stateful<Div> {
    let ring = cx.theme().ring;
    div()
        .id(id)
        .debug_selector(move || id.into())
        .size_full()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .rounded_md()
        .border_1()
        .border_color(gpui::transparent_black())
        .when_some(focus, |view, focus| {
            let scroll = scroll.clone();
            view.role(Role::Region)
                .aria_label(label)
                .track_focus(focus)
                .focus_visible(move |view| view.border_color(ring))
                .on_key_down(move |event, window, cx| page_scroll(&scroll, event, window, cx))
        })
}

fn page_scroll(scroll: &ScrollHandle, event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    if event.keystroke.modifiers.modified() {
        return;
    }
    let page = scroll.bounds().size.height;
    let delta = match event.keystroke.key.as_str() {
        "pageup" => page,
        "pagedown" => -page,
        _ => return,
    };
    let mut offset = scroll.offset();
    offset.y = (offset.y + delta).clamp(-scroll.max_offset().y, px(0.));
    scroll.set_offset(offset);
    cx.stop_propagation();
    window.refresh();
}

fn shortcut_hint(key: &'static str, label: &'static str) -> Div {
    h_flex().gap_1().child(Kbd::label(key)).child(label)
}

fn pending_bar(id: &'static str, label: &str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Status)
        .aria_label(label.to_owned())
        .h_5()
        .flex()
        .items_center()
        .child(Skeleton::new().w(px(148.)).max_w_full().h_3().rounded_sm())
}

fn is_lookup_query(query: &str) -> bool {
    lookup_term(query).is_some()
}

fn lookup_term(query: &str) -> Option<&str> {
    let query = query.trim_start();
    query
        .get(..3)
        .filter(|prefix| prefix.eq_ignore_ascii_case("hv:"))
        .and_then(|_| query.get(3..))
        .map(str::trim)
}

fn translation_summary(value: SinoLookupRespDto) -> String {
    match value {
        SinoLookupRespDto::Forward(result) if result.text.trim().is_empty() => {
            tr("No reading found.").into()
        }
        SinoLookupRespDto::Forward(result) => result.text,
        SinoLookupRespDto::Reverse(result) if result.result.is_empty() => {
            tr("No Han candidates found.").into()
        }
        SinoLookupRespDto::Reverse(result) => result
            .result
            .into_iter()
            .map(|entry| {
                let sample: Vec<_> = entry
                    .candidates
                    .iter()
                    .take(3)
                    .map(String::as_str)
                    .collect();
                format!("{}: {}", entry.syllable, sample.join("/"))
            })
            .collect::<Vec<_>>()
            .join(" · "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::types::AlbumOverrides;

    #[test]
    fn plan_command_does_not_require_an_available_job_or_dispatch_live_sync() {
        let entries = matching_entries("inspect sync plan", Some(&[]), None);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action, LauncherAction::InspectSyncPlan);
    }

    #[test]
    fn folded_query_keeps_exact_saved_album_and_never_widens_to_all() {
        let rows = vec![AlbumConfigDto {
            name: "Ảnh Đà Lạt, 2026".into(),
            han: Some("山".into()),
            uids: vec!["1234".into()],
            overrides: AlbumOverrides::default(),
        }];
        for query in ["da lat", "山", "1234"] {
            let entries = matching_entries(query, Some(&rows), Some(LauncherJob::FullSync));
            assert_eq!(entries.len(), 2);
            assert_eq!(
                entries[0].action,
                LauncherAction::Navigate(StudioRoute::PhotosAlbum("Ảnh Đà Lạt, 2026".into()))
            );
            assert_eq!(
                entries[1].action,
                LauncherAction::Navigate(StudioRoute::SelectAlbum("Ảnh Đà Lạt, 2026".into()))
            );
        }
        assert_eq!(
            matching_entries(
                "stop",
                Some(&rows),
                Some(LauncherJob::StopSync { job_id: 7 })
            )[0]
            .action,
            LauncherAction::Sync(LauncherJob::StopSync { job_id: 7 })
        );
    }

    #[test]
    fn refresh_is_available_during_lookup_without_displacing_a_matching_album() {
        let name = "Refresh Studio";
        let album = AlbumConfigDto {
            name: name.into(),
            han: None,
            uids: Vec::new(),
            overrides: AlbumOverrides::default(),
        };
        let actions = |albums| {
            matching_entries(name, albums, None)
                .into_iter()
                .map(|entry| entry.action)
                .collect::<Vec<_>>()
        };
        assert_eq!(actions(None), [LauncherAction::Refresh]);
        assert_eq!(
            actions(Some(&[album])),
            [
                LauncherAction::Navigate(StudioRoute::PhotosAlbum(name.into())),
                LauncherAction::Navigate(StudioRoute::SelectAlbum(name.into())),
                LauncherAction::Refresh,
            ]
        );
    }

    #[test]
    fn settings_fallback_does_not_append_to_existing_album_results() {
        use super::super::settings::Section;

        for query in ["cleanup mode", "don dep"] {
            assert!(matching_entries(query, None, None).is_empty(), "{query}");
            let entries = matching_entries(query, Some(&[]), None);
            assert_eq!(entries.len(), 1, "{query}");
            assert_eq!(
                entries[0].action,
                LauncherAction::Navigate(StudioRoute::Settings(Section::Schedule))
            );
        }
        let albums = [AlbumConfigDto {
            name: "Cleanup mode".into(),
            han: None,
            uids: vec!["1234".into()],
            overrides: AlbumOverrides::default(),
        }];
        let entries = matching_entries("cleanup mode", Some(&albums), None);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].action,
            LauncherAction::Navigate(StudioRoute::PhotosAlbum("Cleanup mode".into()))
        );
        assert_eq!(
            entries[1].action,
            LauncherAction::Navigate(StudioRoute::SelectAlbum("Cleanup mode".into()))
        );
    }

    #[test]
    fn han_viet_prefix_keeps_its_exact_opt_in_and_original_term() {
        assert_eq!(lookup_term("  HV:    Đà Lạt  "), Some("Đà Lạt"));
        assert_eq!(lookup_term("hv:山"), Some("山"));
        assert_eq!(lookup_term("hv:   "), Some(""));
        assert_eq!(lookup_term("hvdic:山"), None);
        assert_eq!(lookup_term("山"), None);
    }
}

#[cfg(all(test, feature = "gpui-ui-test"))]
mod interaction_tests {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    #[cfg(debug_assertions)]
    use gpui::{Bounds, Modifiers, MouseButton, Pixels, point, size};
    use gpui::{TestAppContext, VisualTestContext};
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;
    use crate::desktop::types::{AlbumOverrides, AlbumUpsertReq};

    #[gpui::test]
    fn studio_commands_match_both_languages_in_vietnamese(cx: &mut TestAppContext) {
        use super::super::{
            preferences::{Language, Style},
            theme,
        };

        cx.update(|cx| {
            gpui_component::init(cx);
            let _palette = theme::paint_scope(cx);
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            theme::update(cx, style, gpui::WindowAppearance::Dark);

            let scheme = "Chuyển chế độ màu";
            for (query, label, action) in [
                ("refresh studio", "Làm mới Studio", LauncherAction::Refresh),
                ("lam moi studio", "Làm mới Studio", LauncherAction::Refresh),
                ("activity", "Hoạt động", LauncherAction::Activity),
                ("hoat dong", "Hoạt động", LauncherAction::Activity),
                ("cycle color scheme", scheme, LauncherAction::CycleTheme),
                ("chuyen che do mau", scheme, LauncherAction::CycleTheme),
                ("cycle appearance theme", scheme, LauncherAction::CycleTheme),
                ("doi giao dien sang toi", scheme, LauncherAction::CycleTheme),
            ] {
                let entries = matching_entries(query, Some(&[]), None);
                assert_eq!(entries.len(), 1, "{query}");
                assert_eq!(entries[0].action, action);
                assert_eq!(entries[0].text.as_ref(), label);
            }

            let all = matching_entries("", Some(&[]), None);
            for action in [
                LauncherAction::Activity,
                LauncherAction::CycleTheme,
                LauncherAction::Refresh,
            ] {
                assert!(all.iter().any(|entry| entry.action == action));
            }
            assert!(matching_entries("unmatched fixture query", Some(&[]), None).is_empty());
        });
    }

    #[gpui::test]
    async fn album_keyboard_actions_preserve_exact_title_and_default_to_photos(
        cx: &mut TestAppContext,
    ) {
        let tmp = tempfile::tempdir().expect("create an isolated Studio profile for the launcher");
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_owned(),
            tmp.path().join("config.toml"),
            tmp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let title = "Ảnh Đà Lạt, 2026";
        for (name, uid) in [(title, "1000000001"), ("Ảnh Hà Nội", "1000000002")] {
            runtime
                .upsert_album_sync(AlbumUpsertReq {
                    original_name: None,
                    name: name.into(),
                    han: None,
                    uids: vec![uid.to_owned()],
                    overrides: AlbumOverrides::default(),
                })
                .expect("seed the exact local album profile");
        }

        let window = cx
            .update(move |cx| {
                gpui_component::init(cx);
                Launcher::bind_keys(cx);
                cx.open_window(gpui::WindowOptions::default(), |w, cx| {
                    let launcher = cx.new(|cx| {
                        Launcher::new(runtime, Some(LauncherJob::StopSync { job_id: 7 }), w, cx)
                    });
                    launcher.update(cx, |launcher, cx| launcher.focus(w, cx));
                    launcher
                })
            })
            .await
            .expect("open the headless launcher window");
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let launcher = window
            .root(&mut cx)
            .expect("mount the launcher root entity");
        let actions = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&actions);
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&launcher, move |_, event, _| {
                observed.borrow_mut().push(event.clone());
            })
        });
        assert_old_stop_is_rejected(&launcher, &actions, &mut cx);
        #[cfg(debug_assertions)]
        assert_eq!(
            assert_old_mouse_press_is_rejected(&launcher, &actions, &mut cx, title),
            Some(()),
            "paint the palette and retain its focused control"
        );
        #[cfg(not(debug_assertions))]
        cx.update(|window, cx| {
            let command = launcher.read(cx).command.clone();
            command.update(cx, |command, cx| command.set_query("da lat", window, cx));
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("up enter");
        cx.run_until_parked();
        assert_eq!(
            std::mem::take(&mut *actions.borrow_mut()),
            [LauncherAction::Navigate(StudioRoute::PhotosAlbum(
                title.into()
            ))]
        );
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(
            std::mem::take(&mut *actions.borrow_mut()),
            [LauncherAction::Navigate(StudioRoute::SelectAlbum(
                title.into()
            ))]
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(*actions.borrow(), [LauncherAction::Close]);
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn pending_album_lookup_keeps_static_commands_without_claiming_no_matches(
        cx: &mut TestAppContext,
    ) {
        let (_temp, launcher, cx) = mount_offline_launcher(cx).expect("mount an offline launcher");
        let actions = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&actions);
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&launcher, move |_, action, _| {
                observed.borrow_mut().push(action.clone());
            })
        });

        // Hold the local configuration response without doing any online lookups.
        launcher.update(cx, |palette, cx| {
            palette.loading_albums = true;
            palette.refresh_entries();
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("up enter");
        cx.run_until_parked();
        assert_eq!(
            std::mem::take(&mut *actions.borrow_mut()),
            [LauncherAction::Navigate(StudioRoute::Workspace(
                Workspace::Dashboard
            ))]
        );
        cx.update(|window, cx| {
            let command = launcher.read(cx).command.clone();
            command.update(cx, |command, cx| {
                command.set_query("cleanup mode", window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(!launcher.read(cx).command.read(cx).is_loading());
            assert!(launcher.read(cx).entries.is_empty());
        });
        assert!(cx.debug_bounds("launcher-loading-albums").is_some());
        let pending = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("collect the pending launcher tree");
        assert!(pending.contains("Loading saved album titles…"));
        assert!(!pending.contains("No matching command or album."));
        assert!(actions.borrow().is_empty());
        let pending_shell = launcher_geometry(cx).expect("measure the pending album lookup");

        launcher.update(cx, |palette, cx| {
            palette.loading_albums = false;
            palette.refresh_entries();
            cx.notify();
        });
        launcher.read_with(cx, |palette, _| {
            assert_eq!(palette.entries.len(), 1);
            assert_eq!(
                palette.entries[0].action,
                LauncherAction::Navigate(StudioRoute::Settings(
                    super::super::settings::Section::Schedule
                ))
            );
        });
        cx.update(|window, cx| {
            let command = launcher.read(cx).command.clone();
            command.update(cx, |command, cx| {
                command.set_query("fixture absence", window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("launcher-loading-albums").is_none());
        let settled = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("collect the completed launcher tree");
        assert!(settled.contains("No matching command or album."));
        assert!(!settled.contains("Loading saved album titles…"));
        assert!(actions.borrow().is_empty());
        assert_eq!(
            launcher_geometry(cx).expect("measure the completed album lookup"),
            pending_shell
        );

        launcher.update(cx, |palette, cx| {
            palette.config_warning = Some("Fixture invalid configuration detail.\n".repeat(40));
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            launcher_geometry(cx).expect("measure the configuration warning"),
            pending_shell
        );
        let warning = cx
            .debug_bounds("launcher-config-status")
            .expect("bounded warning");
        assert!(warning.bottom() <= pending_shell[2].top());
        let tree = cx.update(|window, _| window.debug_a11y_tree_json());
        assert!(tree.is_some_and(|tree| tree.contains("Fixture invalid configuration detail.")));
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn han_viet_lookup_keeps_results_and_copy_in_place(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::{
            locale,
            preferences::{Language, Style},
            theme,
        };

        let _locale = locale::lock_component_locale_for_test();
        let (_temp, launcher, cx) = mount_offline_launcher(cx).expect("mount an offline launcher");

        // Model provider replies locally; never start an external lookup in this fixture.
        for (lookup, text, pending) in [
            (Lookup::Loading, "Looking up Hán–Việt…", true),
            (
                Lookup::Failed("Fixture lookup error".into()),
                "Fixture lookup error",
                false,
            ),
            (
                Lookup::Ready("No reading found.".into()),
                "No reading found.",
                false,
            ),
        ] {
            launcher.update(cx, |palette, cx| {
                palette.query = "hv:山".into();
                palette.refresh_entries();
                palette.lookup = lookup;
                assert!(palette.translation_task.is_none());
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(
                cx.debug_bounds("launcher-han-viet-pending").is_some(),
                pending
            );
            let result = cx.update(|window, _| window.debug_a11y_tree_json());
            assert!(result.is_some_and(|tree| tree.contains(text)));
        }

        let long = "Fixture Hán–Việt reading for an offline result.\n".repeat(40);
        for (width, height, language, text_size, query) in [
            (960., 560., Language::Vi, 18, "hv:"),
            (1440., 900., Language::En, 14, "HV:"),
        ] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = language;
                style.size = text_size;
                theme::update(app, style, window.appearance());
                // This mounted Launcher has no Kit Root to apply the theme's rem size.
                window.set_rem_size(px(f32::from(text_size)));
                let command = launcher.read(app).command.clone();
                // Empty hv: terms exercise Kit's query wiring without any provider call.
                command.update(app, |command, cx| command.set_query(query, window, cx));
            });
            cx.run_until_parked();
            launcher.read_with(cx, |palette, _| {
                assert_eq!(palette.query.as_ref(), query);
                assert!(palette.translation_task.is_none());
                assert!(matches!(palette.lookup, Lookup::Idle));
            });
            set_fixture_lookup(&launcher, cx, Lookup::Loading);
            let shell = launcher_geometry(cx).expect("measure the pending lookup");
            let viewport = cx
                .debug_bounds("launcher-lookup-viewport")
                .expect("pending result viewport");
            assert!(cx.debug_bounds("launcher-han-viet-pending").is_some());
            assert!(cx.debug_bounds("copy-han-viet").is_none());
            assert!(viewport.bottom() <= shell[2].top());
            assert!(shell[2].bottom() <= px(height));

            set_fixture_lookup(&launcher, cx, Lookup::Failed(long.clone()));
            assert_eq!(
                launcher_geometry(cx).expect("measure the failed lookup"),
                shell
            );
            assert_eq!(cx.debug_bounds("launcher-lookup-viewport"), Some(viewport));
            assert!(cx.debug_bounds("copy-han-viet").is_none());

            set_fixture_lookup(&launcher, cx, Lookup::Ready(long.clone()));
            assert_eq!(
                launcher_geometry(cx).expect("measure the completed lookup"),
                shell
            );
            assert_eq!(cx.debug_bounds("launcher-lookup-viewport"), Some(viewport));
            assert!(cx.debug_bounds("launcher-han-viet-pending").is_none());
            let copy = cx.debug_bounds("copy-han-viet").expect("ready Copy");
            assert!(viewport.bottom() <= copy.top() && copy.bottom() <= shell[2].top());

            cx.simulate_click(viewport.center(), Modifiers::default());
            let focus = launcher.read_with(cx, |palette, _| palette.lookup_focus.clone());
            assert!(cx.update(|window, _| focus.is_focused(window)));
            cx.simulate_keystrokes("pagedown");
            let scroll = launcher.read_with(cx, |palette, _| palette.lookup_scroll.offset().y);
            assert!(scroll < px(0.), "keyboard reaches overflowing results");

            cx.simulate_click(copy.center(), Modifiers::default());
            let copied = cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(copied.as_deref(), Some(long.as_str()));
        }
    }

    #[cfg(debug_assertions)]
    fn mount_offline_launcher(
        cx: &mut TestAppContext,
    ) -> std::io::Result<(tempfile::TempDir, Entity<Launcher>, &mut VisualTestContext)> {
        let tmp = tempfile::tempdir()?;
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_owned(),
            tmp.path().join("config.toml"),
            tmp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(|app| {
            gpui_component::init(app);
            Launcher::bind_keys(app);
        });
        let (launcher, cx) = cx.add_window_view(|window, cx| {
            let mut style = super::super::preferences::Style::current(cx);
            style.language = super::super::preferences::Language::En;
            style.reduce_motion = true;
            super::super::theme::update(cx, style, window.appearance());
            Launcher::new(runtime, None, window, cx)
        });
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        cx.update(|window, app| {
            launcher.update(app, |launcher, cx| launcher.focus(window, cx));
        });
        cx.run_until_parked();
        Ok((tmp, launcher, cx))
    }

    #[cfg(debug_assertions)]
    fn launcher_geometry(cx: &mut VisualTestContext) -> Result<[Bounds<Pixels>; 3], &'static str> {
        let [shell, command, footer] = [
            "studio-launcher",
            "launcher-command-box",
            "launcher-shortcut-footer",
        ]
        .map(|selector| cx.debug_bounds(selector).ok_or(selector));
        Ok([shell?, command?, footer?])
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn lookup_tab_and_escape_work_in_studio(cx: &mut TestAppContext) {
        use super::super::StudioRoot;

        let temp = tempfile::tempdir().expect("isolated Studio launcher fixture");
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_owned(),
            temp.path().join("config.toml"),
            temp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(StudioRoot::init_kit);
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, false, window, cx));
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.simulate_accessibility_activation();
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("mounted Studio");
        let previous_focus = studio.read_with(cx, |studio, _| studio.focus.clone());
        cx.update(|window, app| {
            window.activate_window();
            previous_focus.focus(window, app);
            studio.update(app, |studio, cx| {
                studio.toggle_launcher(window, cx);
            });
        });
        cx.run_until_parked();
        let launcher = studio.read_with(cx, |studio, _| {
            studio.launcher.as_ref().expect("open launcher").0.clone()
        });
        cx.update(|window, app| {
            let command = launcher.read(app).command.clone();
            command.update(app, |command, cx| command.set_query("hv:", window, cx));
        });
        cx.run_until_parked();
        set_fixture_lookup(&launcher, cx, Lookup::Ready("Fixture result".to_owned()));
        let result_focus = launcher.read_with(cx, |palette, _| palette.lookup_focus.clone());
        let query_focus = launcher.read_with(cx, |palette, app| palette.command.focus_handle(app));
        assert!(cx.update(|window, _| query_focus.is_focused(window)));
        cx.simulate_keystrokes("tab");
        assert!(cx.update(|window, _| result_focus.is_focused(window)));
        let label = cx.update(|_, app| {
            let _palette = super::super::theme::paint_scope(app);
            tr("Hán–Việt name lookup")
        });
        let tree = cx.update(|window, _| window.debug_a11y_tree_json());
        assert!(tree.is_some_and(|tree| tree.contains(label)));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        studio.read_with(cx, |studio, _| assert!(studio.launcher.is_none()));
        assert!(cx.update(|window, _| previous_focus.is_focused(window)));
    }

    #[cfg(debug_assertions)]
    fn set_fixture_lookup(launcher: &Entity<Launcher>, cx: &mut VisualTestContext, lookup: Lookup) {
        launcher.update(cx, |palette, cx| {
            assert!(palette.translation_task.is_none());
            palette.lookup = lookup;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn assert_old_stop_is_rejected(
        launcher: &Entity<Launcher>,
        actions: &RefCell<Vec<LauncherAction>>,
        cx: &mut VisualTestContext,
    ) {
        let stop = LauncherAction::Sync(LauncherJob::StopSync { job_id: 7 });
        let generation = launcher.read_with(cx, |launcher, _| {
            assert!(launcher.entries.iter().any(|entry| entry.action == stop));
            launcher.generation
        });
        let abandoned = ChooseEntry {
            generation,
            action: stop.clone(),
        };
        cx.simulate_input("stop");
        cx.run_until_parked();
        launcher.read_with(cx, |launcher, _| {
            // The exact action still matches, so membership alone cannot make
            // the stale activation test pass.
            assert_eq!(launcher.entries.len(), 1);
            assert_eq!(launcher.entries[0].action, stop);
            assert_ne!(launcher.generation, generation);
        });
        cx.update(|window, cx| window.dispatch_action(Box::new(abandoned), cx));
        cx.run_until_parked();
        assert!(
            actions.borrow().is_empty(),
            "reject the earlier result generation"
        );
    }

    #[cfg(debug_assertions)]
    fn assert_old_mouse_press_is_rejected(
        launcher: &Entity<Launcher>,
        actions: &RefCell<Vec<LauncherAction>>,
        cx: &mut VisualTestContext,
        album_title: &str,
    ) -> Option<()> {
        let stop = LauncherAction::Sync(LauncherJob::StopSync { job_id: 7 });
        let command = launcher.read_with(cx, |launcher, _| launcher.command.clone());
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let command_box = cx.debug_bounds("launcher-command-box")?;
        // Only one result is listed: take a point inside the bottom row.
        // The fresh click below first proves that it is the actual Stop hitbox.
        let row_point = point(
            command_box.origin.x + px(80.),
            command_box.bottom() - px(16.),
        );
        let modifiers = Modifiers::default();
        cx.simulate_click(row_point, modifiers);
        cx.run_until_parked();
        assert_eq!(std::mem::take(&mut *actions.borrow_mut()), [stop]);

        cx.simulate_mouse_down(row_point, MouseButton::Left, modifiers);
        // MouseDown moves focus to the stock Command frame, not the search input.
        let focus = cx.update(|window, cx| window.focused(cx))?;
        cx.update(|window, cx| {
            command.update(cx, |command, cx| command.set_query("da lat", window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(
                focus.is_focused(window),
                "requery preserves the Kit palette focus after a pointer press"
            );
        });
        let album_route = LauncherAction::Navigate(StudioRoute::PhotosAlbum(album_title.into()));
        launcher.read_with(cx, |launcher, _| {
            assert_eq!(launcher.entries[0].action, album_route);
        });
        cx.simulate_mouse_up(row_point, MouseButton::Left, modifiers);
        cx.run_until_parked();
        assert!(
            actions.borrow().is_empty(),
            "do not release an old press onto a different row"
        );

        // An ordinary fresh click at the exact same physical slot still works.
        cx.simulate_click(row_point, modifiers);
        cx.run_until_parked();
        assert_eq!(std::mem::take(&mut *actions.borrow_mut()), [album_route]);
        Some(())
    }
}
