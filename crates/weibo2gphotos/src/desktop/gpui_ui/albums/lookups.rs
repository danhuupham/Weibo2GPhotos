//! On-demand Hán–Việt and Weibo lookups. Results never save a profile automatically.

use crate::desktop::gpui_ui::locale::{message, tr};
use gpui::{
    App, Context, Div, Entity, KeyDownEvent, Role, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable,
    checkbox::Checkbox,
    group_box::{GroupBox, GroupBoxVariants as _},
    input::{InputEvent, InputState},
};
use w2g_core::config_profiles::split_comma_tokens;
use w2g_weibo::find_uid::DEFAULT_FIND_UID_LIMIT;

use crate::desktop::types::{
    FindUidReq, FindUidRespDto, HanMode, SinoLookupReq, SinoLookupRespDto,
};

use super::super::studio_input;
use super::{AlbumsPane, Field, Stage, button};

type LookupOutcome<R> = Result<R, String>;

struct LookupResponse<Q, R> {
    id: u64,
    request: Q,
    outcome: LookupOutcome<R>,
}

// A read-only result can outlive the draft; a rendered edit cannot.
#[derive(Clone)]
struct LookupAction {
    result_id: u64,
    draft_generation: u64,
    original_name: Option<String>,
}

impl LookupAction {
    fn result_element_id(&self, kind: &str) -> gpui::ElementId {
        gpui::ElementId::Name(format!("{kind}-{}-{}", self.result_id, self.draft_generation).into())
    }
}

pub(super) struct LookupTools {
    sino_input: Entity<InputState>,
    uid_input: Entity<InputState>,
    sino_reverse: bool,
    han_mode: HanMode,
    org_only: bool,
    sino_busy: bool,
    uid_busy: bool,
    request_id: u64,
    draft_generation: u64,
    sino_result: Option<LookupResponse<SinoLookupReq, SinoLookupRespDto>>,
    uid_result: Option<LookupResponse<FindUidReq, FindUidRespDto>>,
}

impl LookupTools {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<'_, AlbumsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let sino_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Hán characters or Vietnamese reading"))
        });
        let uid_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Weibo name or direct UID")));
        for input in [&sino_input, &uid_input] {
            subscriptions.push(cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        Self {
            sino_input,
            uid_input,
            sino_reverse: false,
            han_mode: HanMode::Simp,
            org_only: false,
            sino_busy: false,
            uid_busy: false,
            request_id: 0,
            draft_generation: 0,
            sino_result: None,
            uid_result: None,
        }
    }

    /// Invalidate edit callbacks without discarding results the user may reuse.
    pub(super) fn draft_replaced(&mut self) {
        self.draft_generation = self.draft_generation.wrapping_add(1);
    }

    fn next_request_id(&mut self) -> u64 {
        self.request_id = self.request_id.wrapping_add(1);
        self.request_id
    }

    fn sino_request(&self, cx: &App) -> Option<SinoLookupReq> {
        let raw = self.sino_input.read(cx).value();
        let text = raw.trim();
        (!text.is_empty()).then(|| SinoLookupReq {
            text: text.to_owned(),
            reverse: self.sino_reverse,
            hanmode: Some(self.han_mode),
        })
    }

    fn uid_request(&self, cx: &App) -> Option<FindUidReq> {
        let raw = self.uid_input.read(cx).value();
        let term = raw.trim();
        if term.is_empty() {
            return None;
        }
        let term = term.to_owned();
        let (query, uid) = if term.bytes().all(|byte| byte.is_ascii_digit()) {
            (None, Some(term))
        } else {
            (Some(term), None)
        };
        Some(FindUidReq {
            query,
            uid,
            org_only: self.org_only,
            limit: DEFAULT_FIND_UID_LIMIT,
        })
    }

    fn current_sino(&self, cx: &App) -> Option<&LookupResponse<SinoLookupReq, SinoLookupRespDto>> {
        let result = self.sino_result.as_ref()?;
        (self.sino_request(cx).as_ref() == Some(&result.request)).then_some(result)
    }

    fn current_uid(&self, cx: &App) -> Option<&LookupResponse<FindUidReq, FindUidRespDto>> {
        let result = self.uid_result.as_ref()?;
        (self.uid_request(cx).as_ref() == Some(&result.request)).then_some(result)
    }
}

impl AlbumsPane {
    fn lookup_sino(&mut self, cx: &mut Context<'_, Self>) {
        let runtime = self.runtime.clone();
        self.start_sino_lookup(cx, move |req, cx| {
            cx.background_spawn(
                async move { runtime.lookup_sino_sync(&req).map_err(|err| err.message) },
            )
        });
    }

    fn start_sino_lookup(
        &mut self,
        cx: &mut Context<'_, Self>,
        lookup: impl FnOnce(
            SinoLookupReq,
            &mut Context<'_, Self>,
        ) -> Task<LookupOutcome<SinoLookupRespDto>>,
    ) {
        if self.lookups.sino_busy {
            return;
        }
        let Some(request) = self.lookups.sino_request(cx) else {
            return;
        };
        let id = self.lookups.next_request_id();
        self.lookups.sino_busy = true;
        self.lookups.sino_result = None;
        let task = lookup(request.clone(), cx);
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.lookups.sino_busy = false;
                if pane.lookups.sino_request(cx).as_ref() == Some(&request) {
                    pane.lookups.sino_result = Some(LookupResponse {
                        id,
                        request,
                        outcome,
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn lookup_uid(&mut self, cx: &mut Context<'_, Self>) {
        let runtime = self.runtime.clone();
        self.start_uid_lookup(cx, move |req, cx| {
            cx.background_spawn(async move {
                runtime
                    .lookup_find_uid_sync(&req)
                    .map_err(|err| err.message)
            })
        });
    }

    fn start_uid_lookup(
        &mut self,
        cx: &mut Context<'_, Self>,
        lookup: impl FnOnce(FindUidReq, &mut Context<'_, Self>) -> Task<LookupOutcome<FindUidRespDto>>,
    ) {
        if self.lookups.uid_busy {
            return;
        }
        let Some(request) = self.lookups.uid_request(cx) else {
            return;
        };
        let id = self.lookups.next_request_id();
        self.lookups.uid_busy = true;
        self.lookups.uid_result = None;
        let task = lookup(request.clone(), cx);
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.lookups.uid_busy = false;
                if pane.lookups.uid_request(cx).as_ref() == Some(&request) {
                    pane.lookups.uid_result = Some(LookupResponse {
                        id,
                        request,
                        outcome,
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn can_edit_from_lookup(&self) -> bool {
        self.stage == Stage::Lookups
            && self.confirmation.is_none()
            && !self.writing
            && (self.creating || self.draft.original_name.is_some())
    }

    fn lookup_action(&self, result_id: u64) -> LookupAction {
        LookupAction {
            result_id,
            draft_generation: self.lookups.draft_generation,
            original_name: self.draft.original_name.clone(),
        }
    }

    fn is_lookup_owner_current(&self, action: &LookupAction) -> bool {
        self.can_edit_from_lookup()
            && self.lookups.draft_generation == action.draft_generation
            && self.draft.original_name == action.original_name
    }

    fn can_apply_sino(&self, action: &LookupAction, cx: &App) -> bool {
        self.is_lookup_owner_current(action)
            && self
                .lookups
                .current_sino(cx)
                .is_some_and(|result| result.id == action.result_id)
    }

    fn use_lookup_name(
        &mut self,
        action: &LookupAction,
        field: Field,
        value: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.can_apply_sino(action, cx) {
            self.set_field(field, value, window, cx);
        }
    }

    fn add_found_uid(
        &mut self,
        action: &LookupAction,
        uid: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.is_lookup_owner_current(action)
            && self
                .lookups
                .current_uid(cx)
                .is_some_and(|result| result.id == action.result_id)
        {
            self.append_uid(uid, window, cx);
        }
    }

    pub(super) fn render_lookups(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let can_edit = self.can_edit_from_lookup();
        let sino = self.render_sino(can_edit, window, cx);
        let uid = self.render_uid(can_edit, window, cx);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(
                        "Verify results before adding them to your draft. Lookups never save a profile.",
                    )),
            )
            .child(div().flex().flex_wrap().gap_4().child(sino).child(uid))
    }

    fn render_sino(
        &self,
        can_edit: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> GroupBox {
        let enabled = !self.lookups.sino_busy;
        let reverse = self.lookups.sino_reverse;
        let mode = self.lookups.han_mode;
        let looking = if enabled {
            tr("Look up")
        } else {
            tr("Looking up…")
        };
        let can_search = !self.lookups.sino_input.read(cx).value().trim().is_empty();
        let sino_input = studio_input(
            &self.lookups.sino_input,
            "Hán characters or Vietnamese reading",
            "Hán characters or Vietnamese reading",
            false,
            window,
            cx,
        );
        GroupBox::new()
            .id("album-sino-lookup")
            .title(tr("Hán–Việt name lookup"))
            .outline()
            .flex_1()
            .min_w(px(280.))
            .child(div().text_sm().child(tr(
                "Sends the entered name to the Hán–Việt dictionary only when you choose Look up.",
            )))
            .child(
                div()
                    .on_key_down(cx.listener(|pane, event: &KeyDownEvent, _, cx| {
                        if !event.is_held
                            && !event.keystroke.modifiers.modified()
                            && event.keystroke.key == "enter"
                            && !pane.lookups.sino_input.read(cx).is_composing()
                        {
                            cx.stop_propagation();
                            pane.lookup_sino(cx);
                        }
                    }))
                    .child(sino_input),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "han-to-viet",
                        tr("Han → Hán–Việt"),
                        enabled,
                        !reverse,
                        cx,
                        |pane, _, cx| {
                            pane.lookups.sino_reverse = false;
                            pane.lookups.sino_result = None;
                            cx.notify();
                        },
                    ))
                    .child(
                        button(
                            "viet-to-han",
                            tr("Hán–Việt → Han"),
                            enabled,
                            reverse,
                            cx,
                            |pane, _, cx| {
                                pane.lookups.sino_reverse = true;
                                pane.lookups.sino_result = None;
                                cx.notify();
                            },
                        )
                        .debug_selector(|| "lookup-viet-to-han".into()),
                    )
                    .when(reverse, |this| {
                        this.child(button(
                            "simplified",
                            tr("Simplified"),
                            enabled,
                            mode == HanMode::Simp,
                            cx,
                            |pane, _, cx| {
                                pane.lookups.han_mode = HanMode::Simp;
                                pane.lookups.sino_result = None;
                                cx.notify();
                            },
                        ))
                        .child(button(
                            "traditional",
                            tr("Traditional"),
                            enabled,
                            mode == HanMode::Trad,
                            cx,
                            |pane, _, cx| {
                                pane.lookups.han_mode = HanMode::Trad;
                                pane.lookups.sino_result = None;
                                cx.notify();
                            },
                        ))
                    })
                    .child(button(
                        "run-sino-lookup",
                        looking,
                        enabled && can_search,
                        false,
                        cx,
                        |pane, _, cx| pane.lookup_sino(cx),
                    )),
            )
            .when_some(self.render_sino_result(can_edit, cx), |this, result| {
                this.child(result)
            })
    }

    fn render_sino_result(
        &self,
        can_edit: bool,
        cx: &mut Context<'_, Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let response = self.lookups.current_sino(cx)?;
        let action = self.lookup_action(response.id);
        let body = div()
            .id(action.result_element_id("sino-result"))
            .track_focus(&self.save_focus.sino_result)
            .flex()
            .flex_col()
            .gap_2()
            .text_sm();
        match &response.outcome {
            Err(err) => Some(body.child(error_line(err, cx))),
            Ok(SinoLookupRespDto::Forward(result)) => {
                let text = result.text.clone();
                let han = result.input.clone();
                let has_reading = !text.trim().is_empty();
                let reading_action = action.clone();
                Some(
                    body.child(format!("{} → {text}", result.input))
                        .when(!result.unmatched.is_empty(), |this| {
                            this.child(message("Unmatched: {}", &[&(result.unmatched.join(", "))]))
                        })
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    button(
                                        "use-reading",
                                        tr("Use reading as album name"),
                                        can_edit && has_reading,
                                        false,
                                        cx,
                                        move |pane, window, cx| {
                                            pane.use_lookup_name(
                                                &reading_action,
                                                Field::Name,
                                                &text,
                                                window,
                                                cx,
                                            );
                                        },
                                    )
                                    .debug_selector(|| "lookup-use-reading".into()),
                                )
                                .child(button(
                                    "use-han",
                                    tr("Use original Han as name note"),
                                    can_edit,
                                    false,
                                    cx,
                                    move |pane, window, cx| {
                                        pane.use_lookup_name(&action, Field::Han, &han, window, cx);
                                    },
                                )),
                        ),
                )
            }
            Ok(SinoLookupRespDto::Reverse(result)) => Some(
                body.child(message(
                    "Candidates for “{}”. Choose each symbol to append it to the draft Han name.",
                    &[&result.input],
                ))
                .when(!result.unmatched.is_empty(), |this| {
                    this.child(message("Unmatched: {}", &[&(result.unmatched.join(", "))]))
                })
                .children(
                    result
                        .result
                        .iter()
                        .enumerate()
                        .map(|(entry_index, entry)| {
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(entry.syllable.clone())
                                .children(entry.candidates.iter().take(8).enumerate().map(
                                    |(idx, candidate)| {
                                        let han = candidate.clone();
                                        let action = action.clone();
                                        button(
                                            gpui::ElementId::Name(
                                                format!("sino-candidate-{entry_index}-{idx}")
                                                    .into(),
                                            ),
                                            candidate.clone(),
                                            can_edit,
                                            false,
                                            cx,
                                            move |pane, window, cx| {
                                                if pane.can_apply_sino(&action, cx) {
                                                    let name = format!("{}{han}", pane.draft.han);
                                                    pane.set_field(Field::Han, &name, window, cx);
                                                }
                                            },
                                        )
                                    },
                                ))
                        }),
                ),
            ),
        }
    }

    fn render_uid(
        &self,
        can_edit: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> GroupBox {
        let enabled = !self.lookups.uid_busy;
        let can_search = !self.lookups.uid_input.read(cx).value().trim().is_empty();
        let uid_input = studio_input(
            &self.lookups.uid_input,
            "Weibo name or direct UID",
            "Weibo name or direct UID",
            false,
            window,
            cx,
        );
        GroupBox::new()
            .id("album-uid-lookup")
            .title(tr("Weibo UID Finder"))
            .outline()
            .flex_1()
            .min_w(px(280.))
            .child(div().text_sm().child(tr("Search Weibo by exact UID or name. Check the account details, then add the source explicitly.")))
            .child(
                div()
                    .on_key_down(cx.listener(|pane, event: &KeyDownEvent, _, cx| {
                        if !event.is_held
                            && !event.keystroke.modifiers.modified()
                            && event.keystroke.key == "enter"
                            && !pane.lookups.uid_input.read(cx).is_composing()
                        {
                            cx.stop_propagation();
                            pane.lookup_uid(cx);
                        }
                    }))
                    .child(uid_input),
            )
            .child(div().flex().items_center().flex_wrap().gap_3()
                .child(Checkbox::new("uid-organizations")
                    .label(tr("Organizations only"))
                    .disabled(!enabled)
                    .checked(self.lookups.org_only)
                    .debug_selector(|| "lookup-uid-organizations".into())
                    .on_change(cx.listener(|pane, checked, _, cx| {
                        pane.lookups.org_only = *checked;
                        pane.lookups.uid_result = None;
                        cx.notify();
                    })))
                .child(button("run-uid-lookup", if enabled { tr("Find UID") } else { tr("Searching…") },
                    enabled && can_search, false, cx, |pane, _, cx| pane.lookup_uid(cx))))
            .when_some(self.lookups.current_uid(cx), |this, response| match &response.outcome {
                Err(err) => this.child(error_line(err, cx)),
                Ok(result) => this.child(Self::render_uid_result(
                    result,
                    &self.lookup_action(response.id),
                    can_edit,
                    &self.draft.uids_text,
                    cx,
                ).track_focus(&self.save_focus.uid_result)),
            })
    }

    fn render_uid_result(
        result: &FindUidRespDto,
        action: &LookupAction,
        can_edit: bool,
        uids_text: &str,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Stateful<Div> {
        let draft_uids = split_comma_tokens(uids_text);
        div()
            .id(action.result_element_id("uid-result"))
            .flex()
            .flex_col()
            .gap_2()
            .when(
                result.users.is_empty() && result.errors.is_empty(),
                |this| {
                    this.child(
                        div()
                            .id("uid-no-matches")
                            .role(Role::Status)
                            .aria_label(tr("No matching accounts."))
                            .debug_selector(|| "lookup-uid-no-matches".into())
                            .child(tr("No matching accounts.")),
                    )
                },
            )
            .when(!result.errors.is_empty(), |this| {
                this.child(
                    div()
                        .debug_selector(|| "lookup-uid-errors".into())
                        .children(
                            result.errors.iter().map(|err| {
                                error_line(&format!("{}: {}", err.target, err.error), cx)
                            }),
                        ),
                )
            })
            .children(result.users.iter().enumerate().map(|(index, user)| {
                let uid = user.uid.clone();
                let added = draft_uids.contains(&uid);
                let action = action.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .text_sm()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(format!("{} · UID {}", user.screen_name, user.uid))
                    .child(format!(
                        "{} followers · {}{}",
                        user.followers_count,
                        user.verification,
                        if user.following { " · following" } else { "" },
                    ))
                    .when(!user.verified_reason.is_empty(), |this| {
                        this.child(user.verified_reason.clone())
                    })
                    .when(!user.description.is_empty(), |this| {
                        this.child(user.description.clone())
                    })
                    .when_some(user.album.clone(), |this, album| {
                        this.child(message("Already linked: {}", &[&album]))
                    })
                    .child(
                        button(
                            ("add-found-uid", index),
                            if added {
                                tr("Added to draft")
                            } else {
                                tr("Add UID to draft")
                            },
                            can_edit && !added,
                            false,
                            cx,
                            move |pane, window, cx| pane.add_found_uid(&action, &uid, window, cx),
                        )
                        .debug_selector(move || format!("lookup-add-uid-{index}")),
                    )
            }))
    }
}

fn error_line(err: &str, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().danger)
        .child(err.to_owned())
}

#[cfg(test)]
#[cfg(feature = "gpui-ui-test")]
mod tests {
    use super::super::test_window::{TestAlbumWindow, mount_album};
    use std::sync::Arc;

    use gpui::{
        EntityInputHandler as _, Focusable as _, KeyDownEvent, Keystroke, TestAppContext,
        VisualTestContext, px, size,
    };
    use w2g_core::config::save_config_doc;
    use w2g_core::config_profiles::ConfigDocument;
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;
    use crate::desktop::runtime::DesktopRuntime;

    async fn open_lookup_with_draft(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, TestAlbumWindow) {
        let temp = tempfile::tempdir().expect("isolated Studio home");
        let config = temp.path().join("config.toml");
        save_config_doc(&config, &ConfigDocument::default()).expect("seed config");
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            config,
            temp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let window = cx
            .update(|cx| {
                gpui_component::init(cx);
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    cx.new(|cx| {
                        mount_album(window, cx, |window, cx| {
                            AlbumsPane::new(runtime, window, cx)
                        })
                    })
                })
            })
            .await
            .expect("open AlbumsPane test window");
        let window = TestAlbumWindow(window);
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(size(px(1440.), px(900.)));
        visual.run_until_parked();
        window
            .update(&mut visual, |pane, _, cx| {
                pane.stage = Stage::Lookups;
                pane.creating = true;
                cx.notify();
            })
            .expect("mounted AlbumsPane");
        visual.run_until_parked();
        (temp, window)
    }

    #[gpui::test]
    async fn lookup_enter_ignores_ime_composition_repeats_and_modified_keys(
        cx: &mut TestAppContext,
    ) {
        let (_temp, window) = open_lookup_with_draft(cx).await;
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let pane = window.root(&cx).expect("mounted AlbumsPane");
        let (sino_input, uid_input) = pane.read_with(&cx, |pane, _| {
            (
                pane.lookups.sino_input.clone(),
                pane.lookups.uid_input.clone(),
            )
        });
        for (input, label) in [(&sino_input, "sino"), (&uid_input, "uid")] {
            cx.update(|window, app| {
                input.update(app, |field, cx| {
                    field.focus_handle(cx).focus(window, cx);
                    field.replace_and_mark_text_in_range(None, "shanghai", None, window, cx);
                    assert!(field.is_composing(), "{label}: preedit must be marked");
                });
            });
            cx.run_until_parked();
            let enter = Keystroke::parse("enter").expect("enter keystroke");
            cx.simulate_event(KeyDownEvent {
                keystroke: enter.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.update(|window, app| {
                input.update(app, |field, cx| {
                    field.replace_text_in_range(None, "上海", window, cx);
                    assert!(!field.is_composing());
                });
            });
            cx.simulate_event(KeyDownEvent {
                keystroke: enter,
                is_held: true,
                prefer_character_input: false,
            });
            cx.simulate_event(KeyDownEvent {
                keystroke: Keystroke::parse("ctrl-enter").expect("ctrl-enter keystroke"),
                is_held: false,
                prefer_character_input: false,
            });
            pane.read_with(&cx, |pane, _| {
                assert!(
                    !pane.lookups.sino_busy && !pane.lookups.uid_busy,
                    "{label}: composing, held, and modified Enter must not trigger lookup"
                );
            });
        }
    }

    #[cfg(debug_assertions)]
    mod scope {
        use super::*;
        use crate::desktop::gpui_ui::albums::Confirmation;
        use crate::desktop::types::{
            AlbumConfigDto, AlbumOverrides, ConfigViewDto, FindUidErrorDto, FindUidUserDto,
            HanTranscriptResult,
        };

        #[gpui::test]
        async fn uid_lookups_drop_outdated_results_and_reject_outdated_add_actions(
            cx: &mut TestAppContext,
        ) {
            let (_temp, window) = open_lookup_with_draft(cx).await;
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let pane = window.root(&cx).expect("mounted AlbumsPane");
            let input = pane.read_with(&cx, |pane, _| pane.lookups.uid_input.clone());
            edit_query(&mut cx, &input, "First account");
            let pending = hold_uid_lookup(&mut cx, &pane, "First account", false);
            edit_query(&mut cx, &input, "  Second account  ");
            pending
                .try_send(Ok(uid_match("111111")))
                .expect("release first lookup");
            cx.run_until_parked();
            pane.read_with(&cx, |pane, _| {
                assert!(!pane.lookups.uid_busy);
                assert!(
                    pane.lookups.uid_result.is_none(),
                    "discard even before render"
                );
                assert_eq!(pane.draft.uids_text, "");
            });
            assert!(cx.debug_bounds("lookup-add-uid-0").is_none());

            let pending = hold_uid_lookup(&mut cx, &pane, "Second account", false);
            pending
                .try_send(Ok(uid_match("222222")))
                .expect("release unfiltered results");
            cx.run_until_parked();
            verify_filter_requires_new_uid_lookup(&mut cx, &pane);
        }

        fn verify_filter_requires_new_uid_lookup(
            cx: &mut VisualTestContext,
            pane: &Entity<AlbumsPane>,
        ) {
            let old_action = pane
                .read_with(cx, |pane, app| {
                    pane.lookups
                        .current_uid(app)
                        .map(|result| pane.lookup_action(result.id))
                })
                .expect("unfiltered result is current");
            assert!(cx.debug_bounds("lookup-add-uid-0").is_some());
            click_control(cx, "lookup-uid-organizations");
            assert!(cx.debug_bounds("lookup-add-uid-0").is_none());
            let pending = hold_uid_lookup(cx, pane, "Second account", true);
            pending
                .try_send(Ok(uid_match("333333")))
                .expect("release filtered results");
            cx.run_until_parked();

            pane.update_in(cx, |pane, window, cx| {
                pane.add_found_uid(&old_action, "222222", window, cx);
                assert!(
                    pane.draft.uids_text.is_empty(),
                    "the obsolete button callback is harmless"
                );
            });
            click_control(cx, "lookup-add-uid-0");
            pane.read_with(cx, |pane, _| assert_eq!(pane.draft.uids_text, "333333"));
        }

        #[gpui::test]
        async fn uid_lookup_distinguishes_no_match_from_errors(cx: &mut TestAppContext) {
            let (_temp, window) = open_lookup_with_draft(cx).await;
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let pane = window.root(&cx).expect("mounted AlbumsPane");
            let input = pane.read_with(&cx, |pane, _| pane.lookups.uid_input.clone());
            edit_query(&mut cx, &input, "Account");
            let pending = hold_uid_lookup(&mut cx, &pane, "Account", false);
            pending
                .try_send(Ok(FindUidRespDto {
                    users: Vec::new(),
                    errors: vec![FindUidErrorDto {
                        target: "Account".into(),
                        error: "Synthetic lookup failed".into(),
                    }],
                }))
                .expect("release error-only results");
            cx.run_until_parked();
            assert!(cx.debug_bounds("lookup-uid-errors").is_some());
            assert!(cx.debug_bounds("lookup-uid-no-matches").is_none());
            assert!(cx.debug_bounds("lookup-add-uid-0").is_none());

            let pending = hold_uid_lookup(&mut cx, &pane, "Account", false);
            pending
                .try_send(Ok(FindUidRespDto::default()))
                .expect("release empty results");
            cx.run_until_parked();
            assert!(cx.debug_bounds("lookup-uid-errors").is_none());
            assert!(cx.debug_bounds("lookup-uid-no-matches").is_some());
        }

        #[gpui::test]
        async fn sino_lookup_only_changes_draft_from_the_current_reading(cx: &mut TestAppContext) {
            let (_temp, window) = open_lookup_with_draft(cx).await;
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let pane = window.root(&cx).expect("mounted AlbumsPane");
            let input = pane.read_with(&cx, |pane, _| pane.lookups.sino_input.clone());
            edit_query(&mut cx, &input, "上海");
            let pending = hold_sino_lookup(&mut cx, &pane, "上海");
            edit_query(&mut cx, &input, "北京");
            pending
                .try_send(Ok(reading("上海", "Thượng Hải")))
                .expect("release old reading");
            cx.run_until_parked();
            pane.read_with(&cx, |pane, _| {
                assert!(!pane.lookups.sino_busy);
                assert!(pane.lookups.sino_result.is_none());
                assert_eq!(pane.draft.name, "");
            });
            assert!(cx.debug_bounds("lookup-use-reading").is_none());

            let pending = hold_sino_lookup(&mut cx, &pane, "北京");
            pending
                .try_send(Ok(reading("北京", "Bắc Kinh")))
                .expect("release current reading");
            cx.run_until_parked();
            click_control(&mut cx, "lookup-use-reading");
            pane.read_with(&cx, |pane, _| assert_eq!(pane.draft.name, "Bắc Kinh"));
            click_control(&mut cx, "lookup-viet-to-han");
            assert!(cx.debug_bounds("lookup-use-reading").is_none());
        }

        #[gpui::test]
        async fn lookup_actions_require_the_draft_they_were_rendered_for(cx: &mut TestAppContext) {
            let (_temp, window) = open_lookup_with_draft(cx).await;
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let pane = window.root(&cx).expect("mounted AlbumsPane");
            prepare_both_lookups(&mut cx, &pane);
            let old_actions = current_actions(&cx, &pane);
            switch_draft_while_pressing_add(&mut cx, &pane);

            let actions = current_actions(&cx, &pane);
            assert_eq!(actions.0.result_id, old_actions.0.result_id);
            assert_eq!(actions.1.result_id, old_actions.1.result_id);
            pane.update_in(&mut cx, |pane, window, cx| {
                assert_lookup_actions_blocked(pane, &old_actions, window, cx);
                pane.stage = Stage::Profile;
                assert_lookup_actions_blocked(pane, &actions, window, cx);
                pane.stage = Stage::Lookups;
                pane.confirmation = Some(Confirmation::Remove {
                    id: 1,
                    name: "Fixture B".into(),
                });
                assert_lookup_actions_blocked(pane, &actions, window, cx);
                pane.revert(window, cx);
                // Even a clean revert of the same saved album replaces its draft.
                assert_lookup_actions_blocked(pane, &actions, window, cx);
            });
            cx.run_until_parked();

            click_control(&mut cx, "lookup-use-reading");
            click_control(&mut cx, "lookup-add-uid-0");
            pane.read_with(&cx, |pane, _| {
                assert_eq!(pane.selected.as_deref(), Some("Fixture B"));
                assert_eq!(pane.draft.name, "Bắc Kinh");
                assert_eq!(pane.draft.uids_text, "100002, 333333");
                assert_eq!(pane.baseline.name, "Fixture B");
                assert_eq!(pane.baseline.uids_text, "100002");
            });
        }

        #[gpui::test]
        async fn passive_roster_refresh_keeps_a_pressed_lookup_action(cx: &mut TestAppContext) {
            let (_temp, window) = open_lookup_with_draft(cx).await;
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let pane = window.root(&cx).expect("mounted AlbumsPane");
            prepare_both_lookups(&mut cx, &pane);
            let (_, before) = current_actions(&cx, &pane);
            let prior_focus = cx.update(|window, app| window.focused(app));
            let position = press_add(&mut cx);
            // Kit buttons intentionally do not steal keyboard focus on mouse down.
            assert_eq!(cx.update(|window, app| window.focused(app)), prior_focus);

            pane.update_in(&mut cx, |pane, window, cx| {
                let albums = pane.albums.clone();
                reload_fixture_roster(pane, albums, window, cx);
            });
            cx.run_until_parked();
            let (_, after) = current_actions(&cx, &pane);
            assert_eq!(after.draft_generation, before.draft_generation);
            assert_eq!(after.result_id, before.result_id);
            assert_eq!(after.original_name.as_deref(), Some("Fixture A"));
            assert_eq!(cx.update(|window, app| window.focused(app)), prior_focus);
            release_add(&mut cx, position);
            pane.read_with(&cx, |pane, _| {
                assert_eq!(pane.draft.uids_text, "100001, 333333");
                assert_eq!(pane.baseline.uids_text, "100001");
            });

            pane.update_in(&mut cx, |pane, window, cx| {
                pane.revert(window, cx);
                let unchanged = pane.lookup_action(after.result_id);
                let mut albums = pane.albums.clone();
                let selected = albums.first_mut().expect("Fixture A");
                assert_eq!(selected.name, "Fixture A");
                selected.uids = vec!["100003".into()];
                reload_fixture_roster(pane, albums, window, cx);
                pane.add_found_uid(&unchanged, "333333", window, cx);
                assert_eq!(pane.selected.as_deref(), Some("Fixture A"));
                assert_eq!(pane.draft.uids_text, "100003");
                assert!(!pane.is_lookup_owner_current(&unchanged));
            });
        }

        fn reload_fixture_roster(
            pane: &mut AlbumsPane,
            albums: Vec<AlbumConfigDto>,
            window: &mut Window,
            cx: &mut Context<'_, AlbumsPane>,
        ) {
            pane.set_roster(
                ConfigViewDto {
                    config_path: "config.toml".into(),
                    error: None,
                    albums,
                },
                None,
                window,
                cx,
            );
            cx.notify();
        }

        fn prepare_both_lookups(cx: &mut VisualTestContext, pane: &Entity<AlbumsPane>) {
            pane.update_in(cx, |pane, window, cx| {
                pane.albums = [("Fixture A", "100001"), ("Fixture B", "100002")]
                    .into_iter()
                    .map(|(name, uid)| AlbumConfigDto {
                        name: name.into(),
                        han: None,
                        uids: vec![uid.into()],
                        overrides: AlbumOverrides::default(),
                    })
                    .collect();
                pane.select(Some("Fixture A".into()), window, cx);
            });
            let (sino, uid) = pane.read_with(cx, |pane, _| {
                (
                    pane.lookups.sino_input.clone(),
                    pane.lookups.uid_input.clone(),
                )
            });
            edit_query(cx, &sino, "北京");
            edit_query(cx, &uid, "Account");
            hold_sino_lookup(cx, pane, "北京")
                .try_send(Ok(reading("北京", "Bắc Kinh")))
                .expect("provide synthetic reading");
            hold_uid_lookup(cx, pane, "Account", false)
                .try_send(Ok(uid_match("333333")))
                .expect("provide synthetic UID result");
            cx.run_until_parked();
        }

        fn current_actions(
            cx: &VisualTestContext,
            pane: &Entity<AlbumsPane>,
        ) -> (LookupAction, LookupAction) {
            pane.read_with(cx, |pane, app| {
                (
                    pane.lookup_action(pane.lookups.current_sino(app).expect("reading").id),
                    pane.lookup_action(pane.lookups.current_uid(app).expect("UID result").id),
                )
            })
        }

        fn press_add(cx: &mut VisualTestContext) -> gpui::Point<gpui::Pixels> {
            let position = cx
                .debug_bounds("lookup-add-uid-0")
                .expect("the Add control is visible")
                .center();
            cx.simulate_event(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position,
                modifiers: gpui::Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            });
            cx.run_until_parked();
            position
        }

        fn release_add(cx: &mut VisualTestContext, position: gpui::Point<gpui::Pixels>) {
            assert!(
                cx.debug_bounds("lookup-add-uid-0")
                    .expect("the reused Add control is visible")
                    .contains(&position),
                "release must still hit the control"
            );
            cx.simulate_event(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position,
                modifiers: gpui::Modifiers::none(),
                click_count: 1,
            });
            cx.run_until_parked();
        }

        fn switch_draft_while_pressing_add(cx: &mut VisualTestContext, pane: &Entity<AlbumsPane>) {
            let position = press_add(cx);
            pane.read_with(cx, |pane, _| assert_eq!(pane.draft.uids_text, "100001"));
            pane.update_in(cx, |pane, window, cx| {
                pane.select(Some("Fixture B".into()), window, cx);
            });
            cx.run_until_parked();
            release_add(cx, position);
            pane.read_with(cx, |pane, _| assert_eq!(pane.draft.uids_text, "100002"));
        }

        fn assert_lookup_actions_blocked(
            pane: &mut AlbumsPane,
            (reading, uid): &(LookupAction, LookupAction),
            window: &mut Window,
            cx: &mut Context<'_, AlbumsPane>,
        ) {
            pane.use_lookup_name(reading, Field::Name, "Bắc Kinh", window, cx);
            pane.add_found_uid(uid, "333333", window, cx);
            assert_eq!(pane.draft.name, "Fixture B");
            assert_eq!(pane.draft.uids_text, "100002");
        }

        fn edit_query(cx: &mut VisualTestContext, input: &Entity<InputState>, text: &str) {
            cx.update(|window, app| {
                input.update(app, |field, cx| {
                    let length = field.value().encode_utf16().count();
                    field.replace_text_in_range(Some(0..length), text, window, cx);
                });
            });
            cx.run_until_parked();
        }

        fn hold_uid_lookup(
            cx: &mut VisualTestContext,
            pane: &Entity<AlbumsPane>,
            expected_query: &str,
            org_only: bool,
        ) -> async_channel::Sender<LookupOutcome<FindUidRespDto>> {
            let (reply, held) = async_channel::bounded(1);
            pane.update(cx, |pane, cx| {
                pane.start_uid_lookup(cx, |request, cx| {
                    assert_eq!(request.query.as_deref(), Some(expected_query));
                    assert_eq!(request.org_only, org_only);
                    cx.background_spawn(async move {
                        held.recv()
                            .await
                            .unwrap_or_else(|_| Err("fixture reply channel closed".into()))
                    })
                });
                assert!(pane.lookups.uid_busy);
            });
            cx.run_until_parked();
            reply
        }

        fn hold_sino_lookup(
            cx: &mut VisualTestContext,
            pane: &Entity<AlbumsPane>,
            expected: &str,
        ) -> async_channel::Sender<LookupOutcome<SinoLookupRespDto>> {
            let (reply, held) = async_channel::bounded(1);
            pane.update(cx, |pane, cx| {
                pane.start_sino_lookup(cx, |request, cx| {
                    assert_eq!(request.text, expected);
                    assert!(!request.reverse);
                    cx.background_spawn(async move {
                        held.recv()
                            .await
                            .unwrap_or_else(|_| Err("fixture reply channel closed".into()))
                    })
                });
                assert!(pane.lookups.sino_busy);
            });
            cx.run_until_parked();
            reply
        }

        fn uid_match(uid: &str) -> FindUidRespDto {
            FindUidRespDto {
                users: vec![FindUidUserDto {
                    uid: uid.into(),
                    screen_name: "Synthetic account".into(),
                    followers_count: 0,
                    following: false,
                    verification: String::new(),
                    verified_reason: String::new(),
                    description: String::new(),
                    album: None,
                }],
                errors: Vec::new(),
            }
        }

        fn reading(input: &str, text: &str) -> SinoLookupRespDto {
            SinoLookupRespDto::Forward(HanTranscriptResult {
                input: input.into(),
                result: Vec::new(),
                text: text.into(),
                unmatched: Vec::new(),
            })
        }

        fn click_control(cx: &mut VisualTestContext, selector: &'static str) {
            let target = cx.debug_bounds(selector).expect("lookup action visible");
            cx.simulate_click(target.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        }
    }
}
