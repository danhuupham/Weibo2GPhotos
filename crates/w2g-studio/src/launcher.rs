//! Keyboard command palette. The root owns opening/closing and routes typed actions.

use std::time::Duration;
use w2g_studio_core::locale::{message, tr};

use gpui::{
    Action, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable as _, IntoElement,
    KeyBinding, KeyDownEvent, Render, Role, ScrollHandle, SharedString, Task, Window, actions, div,
    point, prelude::*, px, rems,
};
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, IconName, IndexPath, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    command::{Command, CommandItem, CommandState},
    empty::{Empty, EmptyDescription, EmptyHeader},
    h_flex,
    kbd::Kbd,
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    v_flex,
};
use w2g_core::text::vietnamese_fold;

use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{AlbumConfigDto, HanMode, SinoLookupReq, SinoLookupRespDto};
use w2g_studio_core::clipboard::CopyFeedback;
use w2g_studio_core::icons;
use w2g_studio_core::input::content_viewport;
use w2g_studio_core::motion::{
    self, HoverIcon, MotionOffset, STAGGER_CAP_LAUNCHER, SlideFadeSample,
};
use w2g_studio_core::route::{LauncherJob, StudioRoute, Workspace};
use w2g_studio_core::theme::{shortcut_hint, toggle_action};

const fn launcher_job_text(job: LauncherJob) -> &'static str {
    match job {
        LauncherJob::FullSync => "Run full sync",
        LauncherJob::StopSync { .. } => "Stop sync gracefully",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LauncherAction {
    Navigate(StudioRoute),
    Sync(LauncherJob),
    InspectSyncPlan,
    ToggleTheme,
    Refresh,
    Activity,
    Close,
}

struct Entry {
    text: SharedString,
    action: LauncherAction,
}

impl Entry {
    fn shell_shortcut(&self) -> Option<SharedString> {
        match &self.action {
            LauncherAction::Navigate(StudioRoute::Workspace(page)) => Workspace::MAIN
                .iter()
                .position(|workspace| workspace == page)
                .map(|ix| format!("Alt+{}", ix + 1).into()),
            LauncherAction::Activity => Some("Ctrl+J".into()),
            LauncherAction::Refresh => Some(
                if cfg!(target_os = "macos") {
                    "Cmd+R"
                } else {
                    "Ctrl+R"
                }
                .into(),
            ),
            _ => None,
        }
    }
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
        && (matches(launcher_job_text(job)) || matches(tr(launcher_job_text(job))))
    {
        entries.push(Entry {
            text: tr(launcher_job_text(job)).into(),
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
    let theme_label = tr("Toggle color scheme");
    if matches("Toggle color scheme")
        || matches(theme_label)
        || matches("toggle theme dark mode light mode")
        || matches("Cycle color scheme")
        || matches("Cycle Appearance Theme")
        || matches(tr("Cycle Appearance Theme"))
    {
        entries.push(Entry {
            text: theme_label.into(),
            action: LauncherAction::ToggleTheme,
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
            w2g_studio_settings::search_sections(&query).map(|section| Entry {
                text: message("Settings · {}", &[&section.navigation_label()]).into(),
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
    open_epoch: gpui::EntityId,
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
    entering: bool,
    dismissed: bool,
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
                if launcher.dismissed {
                    return;
                }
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
            entering: !cx.reduce_motion(),
            dismissed: false,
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

    pub(super) fn dismiss(&mut self) {
        // The dialog still owns this view during its exit, but no longer owns a lookup.
        self.dismissed = true;
        self.translation_task = None;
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
        if self.dismissed
            || self.command.read(cx).query(cx).as_ref() != query
            || self.query.as_ref() == query
        {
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
        if !self.dismissed
            && choice.open_epoch == cx.entity_id()
            && choice.generation == self.generation
            && self.command.read(cx).query(cx) == self.query
            && self
                .entries
                .iter()
                .any(|entry| entry.action == choice.action)
        {
            cx.emit(choice.action.clone());
        }
    }

    fn command(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Command {
        // Each opening creates a new Launcher. Sample before Kit measures or recycles rows,
        // outside the results generation that changes on config reads and query edits.
        let open_epoch = cx.entity_id();
        let mut entrance = [SlideFadeSample::default(); STAGGER_CAP_LAUNCHER];
        if self.entering {
            for (ix, slot) in entrance.iter_mut().enumerate().take(self.entries.len()) {
                *slot = motion::stagger_enter(
                    format!("launcher-row-{}-{ix}", open_epoch.as_u64()),
                    ix,
                    STAGGER_CAP_LAUNCHER,
                    Duration::from_millis(14),
                    point(Default::default(), window.rem_size() * 0.2),
                    motion::fast_enter_transition(cx),
                    window,
                    cx,
                );
            }
            self.entering = entrance.iter().any(|slot| !slot.settled);
        }
        let selected_ix = self
            .command
            .read(cx)
            .selected_index()
            .map_or(0, |path| path.row);
        let target = cx.weak_entity();
        let generation = self.generation;
        // Kit caps the results list, not the dialog. Reserve its frame and title,
        // input, status lane and shortcut footer before sizing the scroll region.
        let rem = window.rem_size();
        let available = content_viewport(window).height - px(104.) - rem * 11.;
        // GPUI snaps the line and each py_1p5 edge independently. Kit's virtual
        // list applies p_1 once around the whole set of rows.
        let line = window.pixel_snap(rem * 1.25);
        let row = line + window.pixel_snap(rem * 0.375) * 2.;
        let insets = rem * 0.5;
        let rows = ((available - insets) / row).floor().clamp(3., 11.);
        Command::new(&self.command)
            .placeholder(tr("Search Studio, or use hv: for Hán–Việt"))
            .aria_label(tr("Search Studio"))
            .filterable(false)
            .bordered(true)
            .line_height(line)
            .max_h(row * rows + insets)
            .items(self.entries.iter().enumerate().map(|(ix, entry)| {
                let icon = match &entry.action {
                    LauncherAction::Navigate(route) => HoverIcon::from(route.workspace().icon()),
                    LauncherAction::Sync(LauncherJob::FullSync) => {
                        HoverIcon::from(icons::START_SYNC)
                    }
                    LauncherAction::Sync(LauncherJob::StopSync { .. }) => {
                        HoverIcon::from(Icon::new(icons::STOP))
                    }
                    LauncherAction::Refresh => HoverIcon::from(icons::REFRESH),
                    LauncherAction::ToggleTheme => HoverIcon::from(toggle_action(cx).0),
                    LauncherAction::Activity => HoverIcon::from(Icon::new(icons::ACTIVITY)),
                    LauncherAction::InspectSyncPlan => HoverIcon::from(icons::INSPECT_PLAN),
                    LauncherAction::Close => HoverIcon::from(IconName::Close),
                };
                let item = CommandItem::new()
                    .label(entry.text.clone())
                    .action(Box::new(ChooseEntry {
                        open_epoch,
                        generation,
                        action: entry.action.clone(),
                    }));
                let label = entry.text.clone();
                let hint = self
                    .query
                    .is_empty()
                    .then(|| entry.shell_shortcut())
                    .flatten();
                let sample = entrance.get(ix).copied().unwrap_or_default();
                let id = SharedString::from(format!("launcher-icon-{generation}-{ix}"));
                item.child(move |window, cx| {
                    let selected = ix == selected_ix;
                    let (icon, hover) = icon.clone().bind(id.clone(), window, cx);
                    let content = h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(icon.size_4().text_color(if selected {
                            cx.theme().accent_foreground
                        } else {
                            cx.theme().muted_foreground
                        }))
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .when_some(hint.clone(), |row, hint| {
                            row.child(Kbd::label(hint).outline())
                        });
                    result_surface(ix, selected, window, cx)
                        .id(id.clone())
                        .on_hover(hover)
                        .child(MotionOffset::new(
                            content.opacity(sample.opacity),
                            sample.offset,
                        ))
                })
            }))
            .on_query(move |query, window, cx| {
                let _ = target.update(cx, |launcher, cx| launcher.update_query(query, window, cx));
            })
            // The reserved status slot owns the loading and no-match messages.
            .empty(|_, _, _| gpui::Empty.into_any_element())
    }
}

// Kit selects on both pointer hover and keyboard navigation, painting its accent
// immediately. Cover just that fill during the glide; keep Kit's hit target and role.
fn result_surface(ix: usize, selected: bool, window: &mut Window, cx: &mut App) -> Div {
    let row = h_flex().relative().flex_1().min_w_0();
    if cx.reduce_motion() {
        return row;
    }
    let target = if selected {
        cx.theme().accent
    } else {
        cx.theme().popover
    };
    let fill = motion::transition(
        gpui::ElementId::from(("launcher-highlight", ix)),
        target,
        motion::fast_enter_transition(cx),
        window,
        cx,
    );
    row.when(fill != target, |row| {
        // Match Command's px_2 / py_1p5 row and the inset of the bordered list.
        let radius = (cx.theme().radius_lg - window.rem_size() * 0.25 - px(1.)).max(px(0.));
        row.child(
            div()
                .absolute()
                .left(rems(-0.5))
                .right(rems(-0.5))
                .top(rems(-0.375))
                .bottom(rems(-0.375))
                .rounded(radius)
                .bg(fill),
        )
    })
}

impl EventEmitter<LauncherAction> for Launcher {}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = w2g_studio_core::theme::paint_scope(cx);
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
                    .child(self.command(window, cx)),
            )
            .when(lookup_mode, |el| {
                el.child(self.render_lookup(compact, window, cx))
            })
            .when(
                self.config_warning.is_some()
                    || (!lookup_mode && (self.loading_albums || self.entries.is_empty())),
                |view| view.child(self.render_status(lookup_mode, cx)),
            )
            .child(
                h_flex()
                    .debug_selector(|| "launcher-shortcut-footer".into())
                    .flex_none()
                    .flex_wrap()
                    .gap_x_3()
                    .gap_y_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(shortcut_hint("↑/↓", tr("Navigate")))
                    .child(shortcut_hint("Enter", tr("Open or run")))
                    // Command owns its query field; use its public state API rather
                    // than overlaying a button on the editor or copying the query.
                    .child(
                        Button::new("launcher-clear-query")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip(tr("Clear search"))
                            .accessibility_label(tr("Clear search"))
                            .debug_selector(|| "launcher-clear-query".into())
                            .disabled(self.query.is_empty() || self.dismissed)
                            .on_click(cx.listener(|launcher, _, window, cx| {
                                if launcher.dismissed {
                                    return;
                                }
                                launcher.command.update(cx, |command, cx| {
                                    command.set_query("", window, cx);
                                    command.focus(window, cx);
                                });
                            })),
                    )
                    .child(
                        Button::new("launcher-close")
                            .ghost()
                            .small()
                            .accessibility_label(tr("Close"))
                            .child(shortcut_hint("Esc", tr("Close")))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(LauncherAction::Close))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_40()
                            .text_right()
                            .child(tr("hv: sends lookup text to HVDic (hvdic.thivien.net).")),
                    ),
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

    fn render_lookup(&self, compact: bool, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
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
                    let generation = self.generation;
                    let id = ("copy-han-viet", generation);
                    let receipt = window.use_keyed_state(id, cx, |_, _| CopyFeedback::default());
                    let copied = receipt.read(cx).copied("lookup");
                    let label = if copied { tr("Copied") } else { tr("Copy") };
                    slot.child(
                        Button::new(id)
                            .debug_selector(|| "copy-han-viet".into())
                            .w_32()
                            .label(label)
                            .accessibility_label(label)
                            .icon(if copied { IconName::Check } else { icons::COPY })
                            .on_click(cx.listener(move |launcher, _, _, cx| {
                                if !launcher.dismissed
                                    && launcher.generation == generation
                                    && launcher.command.read(cx).query(cx) == launcher.query
                                    && let Lookup::Ready(text) = &launcher.lookup
                                {
                                    receipt.update(cx, |state, cx| {
                                        state.copy("lookup", text.clone(), cx)
                                    });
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
mod tests;

#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;
