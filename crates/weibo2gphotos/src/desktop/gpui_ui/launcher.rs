//! Keyboard command palette. The root owns opening/closing and routes typed actions.

use std::time::Duration;

use crate::desktop::gpui_ui::theme::{paint_scope, rgb};
use gpui::{
    App, ClipboardItem, Context, Entity, EventEmitter, Focusable, KeyBinding, Render, Role,
    ScrollStrategy, Subscription, Task, UniformListScrollHandle, Window, actions, div, prelude::*,
    px, uniform_list,
};
use w2g_core::text::vietnamese_fold;

use super::input::{Input, InputChanged};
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
    CycleTheme,
    Close,
}

struct Entry {
    text: String,
    action: LauncherAction,
}

fn matching_entries(
    query: &str,
    albums: &[AlbumConfigDto],
    job: Option<LauncherJob>,
) -> Vec<Entry> {
    let query = vietnamese_fold(query.trim());
    let matches = |text: &str| query.is_empty() || vietnamese_fold(text).contains(&query);
    let mut entries = Workspace::MAIN
        .into_iter()
        .filter(|workspace| matches(workspace.label()))
        .map(|workspace| Entry {
            text: workspace.label().to_owned(),
            action: LauncherAction::Navigate(StudioRoute::Workspace(workspace)),
        })
        .collect::<Vec<_>>();
    if let Some(job) = job
        && matches(job.text())
    {
        entries.push(Entry {
            text: job.text().to_owned(),
            action: LauncherAction::Sync(job),
        });
    }
    let theme_label = "Cycle Appearance Theme";
    if matches(theme_label) || matches("cycle theme dark light system") {
        entries.push(Entry {
            text: theme_label.to_owned(),
            action: LauncherAction::CycleTheme,
        });
    }
    entries.extend(
        albums
            .iter()
            .filter(|album| {
                matches(&album.name)
                    || album.han.as_deref().is_some_and(matches)
                    || album.uids.iter().any(|uid| matches(uid))
            })
            .flat_map(|album| {
                [
                    Entry {
                        text: format!("Open album photos · {}", album.name),
                        action: LauncherAction::Navigate(StudioRoute::PhotosAlbum(
                            album.name.clone(),
                        )),
                    },
                    Entry {
                        text: format!("Edit album · {}", album.name),
                        action: LauncherAction::Navigate(StudioRoute::SelectAlbum(
                            album.name.clone(),
                        )),
                    },
                ]
            }),
    );
    entries
}

actions!(studio_launcher, [MoveUp, MoveDown, Activate, Close]);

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
    input: Entity<Input>,
    entries: Vec<Entry>,
    albums: Vec<AlbumConfigDto>,
    job: Option<LauncherJob>,
    selected: usize,
    scroll: UniformListScrollHandle,
    config_warning: Option<String>,
    loading: bool,
    lookup: Lookup,
    translation_task: Option<Task<()>>,
    _input_change: Subscription,
}

impl Launcher {
    pub(super) fn bind_keys(cx: &mut App) {
        let scope = Some("StudioLauncher > StudioInput");
        cx.bind_keys([
            KeyBinding::new("up", MoveUp, scope),
            KeyBinding::new("down", MoveDown, scope),
            KeyBinding::new("enter", Activate, scope),
            KeyBinding::new("escape", Close, Some("StudioLauncher")),
        ]);
    }

    pub(super) fn new(
        runtime: DesktopRuntime,
        job: Option<LauncherJob>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input =
            cx.new(|cx| Input::new("", "Search Studio, or use hv: for Hán–Việt", false, cx));
        let subscription = cx.subscribe(&input, |launcher, _, _: &InputChanged, cx| {
            launcher.update_query(cx);
        });
        let local = runtime.clone();
        let read = cx.background_spawn(async move { local.get_config_sync() });
        cx.spawn(async move |this, cx| {
            let config = read.await;
            let _ = this.update(cx, |launcher, cx| {
                launcher.loading = false;
                launcher.albums = config.albums;
                launcher.config_warning = config.error;
                if !is_lookup_query(launcher.input.read(cx).text()) {
                    launcher.update_query(cx);
                }
                cx.notify();
            });
        })
        .detach();
        Self {
            runtime,
            input,
            entries: matching_entries("", &[], job),
            albums: Vec::new(),
            job,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            config_warning: None,
            loading: true,
            lookup: Lookup::Idle,
            translation_task: None,
            _input_change: subscription,
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        let focus = self.input.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    fn update_query(&mut self, cx: &mut Context<'_, Self>) {
        self.translation_task = None;
        self.lookup = Lookup::Idle;
        self.selected = 0;
        let query = self.input.read(cx).text().trim().to_owned();
        if let Some(text) = lookup_term(&query) {
            self.entries.clear();
            let text = text.to_owned();
            if !text.is_empty() {
                self.lookup = Lookup::Loading;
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
                self.translation_task = Some(cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |launcher, cx| {
                        launcher.lookup = match result {
                            Ok(result) => Lookup::Ready(translation_summary(result)),
                            Err(err) => Lookup::Failed(err.message),
                        };
                        cx.notify();
                    });
                }));
            }
        } else {
            self.entries = matching_entries(&query, &self.albums, self.job);
            if !self.entries.is_empty() {
                self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
        }
        cx.notify();
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<'_, Self>) {
        if self.entries.is_empty() {
            return;
        }
        self.selected = if down {
            self.selected.saturating_add(1).min(self.entries.len() - 1)
        } else {
            self.selected.saturating_sub(1)
        };
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn activate(&self, selected: usize, cx: &mut Context<'_, Self>) {
        if let Some(entry) = self.entries.get(selected) {
            cx.emit(entry.action.clone());
        }
    }

    fn list(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        uniform_list(
            "launcher-commands",
            self.entries.len(),
            cx.processor(|launcher, rows: std::ops::Range<usize>, _, cx| {
                let _palette = paint_scope(cx);
                rows.map(|ix| {
                    let entry = &launcher.entries[ix];
                    div()
                        .id(ix)
                        .role(Role::ListBoxOption)
                        .aria_selected(ix == launcher.selected)
                        .when(ix == launcher.selected, |row| {
                            row.aria_active_descendant().bg(rgb(0x0034_577f))
                        })
                        .h(px(34.))
                        .px_2()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0x002a_4056)))
                        .on_click(cx.listener(move |launcher, _, _, cx| launcher.activate(ix, cx)))
                        .child(entry.text.clone())
                })
                .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .h_full()
    }
}

impl EventEmitter<LauncherAction> for Launcher {}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        div()
            .size_full()
            .bg(rgb(0x0016_1f29))
            .p_3()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("studio-launcher")
                    .role(Role::Dialog)
                    .aria_label("Studio quick launcher")
                    .key_context("StudioLauncher")
                    .on_action(cx.listener(|launcher, _: &MoveUp, _, cx| {
                        launcher.move_selection(false, cx);
                    }))
                    .on_action(cx.listener(|launcher, _: &MoveDown, _, cx| {
                        launcher.move_selection(true, cx);
                    }))
                    .on_action(cx.listener(|launcher, _: &Activate, _, cx| {
                        launcher.activate(launcher.selected, cx);
                    }))
                    .on_action(cx.listener(|_, _: &Close, _, cx| cx.emit(LauncherAction::Close)))
                    .w_full()
                    .max_w(px(700.))
                    .max_h(px(580.))
                    .m_3()
                    .p_3()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .rounded_lg()
                    .bg(rgb(0x0026_3746))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_xl().child("Quick launcher"))
                            .child(
                                div()
                                    .id("launcher-close")
                                    .role(Role::Button)
                                    .focusable()
                                    .tab_stop(true)
                                    .child("Close")
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(LauncherAction::Close)),
                                    ),
                            ),
                    )
                    .child(self.input.clone())
                    .child(
                        div()
                            .text_sm()
                            .child("↑/↓ Navigate · Enter Open · Esc Close")
                            .child(
                                div().child("hv: sends lookup text to HVDic (hvdic.thivien.net)."),
                            ),
                    )
                    .children(
                        self.config_warning
                            .as_ref()
                            .map(|warning| div().child(format!("Configuration: {warning}"))),
                    )
                    .when(self.loading, |el| el.child("Loading saved album titles…"))
                    .when(is_lookup_query(self.input.read(cx).text()), |el| {
                        el.child(self.render_lookup(cx))
                    })
                    .when(!self.entries.is_empty(), |el| {
                        el.child(
                            div()
                                .id("launcher-results")
                                .role(Role::ListBox)
                                .aria_label("Commands and albums")
                                .flex_1()
                                .min_h_0()
                                .child(self.list(cx)),
                        )
                    })
                    .when(
                        self.entries.is_empty()
                            && !is_lookup_query(self.input.read(cx).text())
                            && !self.loading,
                        |el| el.child("No matching command or album."),
                    ),
            )
    }
}

impl Launcher {
    fn render_lookup(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let text = match &self.lookup {
            Lookup::Idle => "Type Han characters or Vietnamese syllables after hv:.",
            Lookup::Loading => "Looking up Hán–Việt…",
            Lookup::Ready(text) | Lookup::Failed(text) => text.as_str(),
        };
        div().flex().gap_2().child(text.to_owned()).when(
            matches!(self.lookup, Lookup::Ready(_)),
            |el| {
                el.child(
                    div()
                        .id("copy-han-viet")
                        .role(Role::Button)
                        .focusable()
                        .tab_stop(true)
                        .child("Copy")
                        .on_click(cx.listener(|launcher, _, _, cx| {
                            if let Lookup::Ready(text) = &launcher.lookup {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            }
                        })),
                )
            },
        )
    }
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
            "No reading found.".into()
        }
        SinoLookupRespDto::Forward(result) => result.text,
        SinoLookupRespDto::Reverse(result) if result.result.is_empty() => {
            "No Han candidates found.".into()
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
    fn folded_query_keeps_exact_saved_album_and_never_widens_to_all() {
        let rows = vec![AlbumConfigDto {
            name: "Ảnh Đà Lạt, 2026".into(),
            han: Some("山".into()),
            uids: vec!["1234".into()],
            overrides: AlbumOverrides::default(),
        }];
        for query in ["da lat", "山", "1234"] {
            let entries = matching_entries(query, &rows, Some(LauncherJob::FullSync));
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
            matching_entries("stop", &rows, Some(LauncherJob::StopSync { job_id: 7 }))[0].action,
            LauncherAction::Sync(LauncherJob::StopSync { job_id: 7 })
        );
    }
}

#[cfg(all(test, feature = "gpui-ui-test"))]
mod interaction_tests {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use gpui::{TestAppContext, VisualTestContext};
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;
    use crate::desktop::types::{AlbumOverrides, AlbumUpsertReq};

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
        for (name, uid) in [(title, "1000000001"), ("Ảnh Hà Nội", "2000000001")] {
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
                Launcher::bind_keys(cx);
                cx.open_window(gpui::WindowOptions::default(), |w, cx| {
                    let launcher = cx.new(|cx| Launcher::new(runtime, None, cx));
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
        cx.simulate_input("da lat");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            std::mem::take(&mut *actions.borrow_mut()),
            [LauncherAction::Navigate(StudioRoute::PhotosAlbum(
                title.into()
            ))]
        );
        cx.simulate_keystrokes("down enter");
        assert_eq!(
            *actions.borrow(),
            [LauncherAction::Navigate(StudioRoute::SelectAlbum(
                title.into()
            ))]
        );
    }
}
