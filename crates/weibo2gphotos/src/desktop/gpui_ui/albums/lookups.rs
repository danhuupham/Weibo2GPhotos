//! On-demand Hán–Việt and Weibo lookups. Results never save a profile automatically.

use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::gpui_ui::theme::{Tone, tone};
use gpui::{Context, Div, Entity, KeyDownEvent, Subscription, div, prelude::*, px};
use gpui_component::{Disableable, checkbox::Checkbox};
use w2g_core::config_profiles::split_comma_tokens;
use w2g_weibo::find_uid::DEFAULT_FIND_UID_LIMIT;

use crate::desktop::types::{
    FindUidReq, FindUidRespDto, HanMode, SinoLookupReq, SinoLookupRespDto,
};

use super::super::input::{Input, InputChanged};
use super::{AlbumsPane, Field, button};

pub(super) struct LookupTools {
    sino_input: Entity<Input>,
    uid_input: Entity<Input>,
    sino_reverse: bool,
    han_mode: HanMode,
    org_only: bool,
    sino_busy: bool,
    uid_busy: bool,
    sino_result: Option<Result<SinoLookupRespDto, String>>,
    uid_result: Option<Result<FindUidRespDto, String>>,
}

impl LookupTools {
    pub(super) fn new(
        cx: &mut Context<'_, AlbumsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let sino_input =
            cx.new(|cx| Input::new("", "Hán characters or Vietnamese reading", false, cx));
        let uid_input = cx.new(|cx| Input::new("", "Weibo name or direct UID", false, cx));
        for input in [&sino_input, &uid_input] {
            subscriptions.push(cx.subscribe(input, |_, _, _: &InputChanged, cx| cx.notify()));
        }
        Self {
            sino_input,
            uid_input,
            sino_reverse: false,
            han_mode: HanMode::Simp,
            org_only: false,
            sino_busy: false,
            uid_busy: false,
            sino_result: None,
            uid_result: None,
        }
    }
}

impl AlbumsPane {
    fn lookup_sino(&mut self, cx: &mut Context<'_, Self>) {
        let text = self.lookups.sino_input.read(cx).text().trim().to_owned();
        if text.is_empty() || self.lookups.sino_busy {
            return;
        }
        let req = SinoLookupReq {
            text,
            reverse: self.lookups.sino_reverse,
            hanmode: Some(self.lookups.han_mode),
        };
        self.lookups.sino_busy = true;
        self.lookups.sino_result = None;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            runtime.lookup_sino_sync(&req).map_err(|err| err.message)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.lookups.sino_busy = false;
                pane.lookups.sino_result = Some(result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn lookup_uid(&mut self, cx: &mut Context<'_, Self>) {
        let term = self.lookups.uid_input.read(cx).text().trim().to_owned();
        if term.is_empty() || self.lookups.uid_busy {
            return;
        }
        let is_uid = term.bytes().all(|byte| byte.is_ascii_digit());
        let (query, uid) = if is_uid {
            (None, Some(term))
        } else {
            (Some(term), None)
        };
        let req = FindUidReq {
            query,
            uid,
            org_only: self.lookups.org_only,
            limit: DEFAULT_FIND_UID_LIMIT,
        };
        self.lookups.uid_busy = true;
        self.lookups.uid_result = None;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            runtime
                .lookup_find_uid_sync(&req)
                .map_err(|err| err.message)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.lookups.uid_busy = false;
                pane.lookups.uid_result = Some(result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_lookups(&self, cx: &mut Context<'_, Self>) -> Div {
        let can_edit = (self.creating || self.draft.original_name.is_some()) && !self.writing;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_sm().text_color(tone(Tone::Muted)).child(tr(
                "Verify results before adding them to your draft. Lookups never save a profile.",
            )))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .child(self.render_sino(can_edit, cx))
                    .child(self.render_uid(can_edit, cx)),
            )
    }

    fn render_sino(&self, can_edit: bool, cx: &mut Context<'_, Self>) -> Div {
        let enabled = !self.lookups.sino_busy;
        let reverse = self.lookups.sino_reverse;
        let mode = self.lookups.han_mode;
        let looking = if enabled {
            tr("Look up")
        } else {
            tr("Looking up…")
        };
        let can_search = !self.lookups.sino_input.read(cx).text().trim().is_empty();
        card(tr("Hán–Việt name lookup"))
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
                    .child(self.lookups.sino_input.clone()),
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
                        |pane, cx| {
                            pane.lookups.sino_reverse = false;
                            pane.lookups.sino_result = None;
                            cx.notify();
                        },
                    ))
                    .child(button(
                        "viet-to-han",
                        tr("Hán–Việt → Han"),
                        enabled,
                        reverse,
                        cx,
                        |pane, cx| {
                            pane.lookups.sino_reverse = true;
                            pane.lookups.sino_result = None;
                            cx.notify();
                        },
                    ))
                    .when(reverse, |this| {
                        this.child(button(
                            "simplified",
                            tr("Simplified"),
                            enabled,
                            mode == HanMode::Simp,
                            cx,
                            |pane, cx| {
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
                            |pane, cx| {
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
                        Self::lookup_sino,
                    )),
            )
            .when_some(self.render_sino_result(can_edit, cx), |this, result| {
                this.child(result)
            })
    }

    fn render_sino_result(&self, can_edit: bool, cx: &mut Context<'_, Self>) -> Option<Div> {
        match self.lookups.sino_result.as_ref()? {
            Err(err) => Some(error_line(err)),
            Ok(SinoLookupRespDto::Forward(result)) => {
                let text = result.text.clone();
                let han = result.input.clone();
                let has_reading = !text.trim().is_empty();
                Some(div().flex().flex_col().gap_2().text_sm()
                    .child(format!("{} → {text}", result.input))
                    .when(!result.unmatched.is_empty(), |this|
                        this.child(message("Unmatched: {}", &[&(result.unmatched.join(", "))])))
                    .child(div().flex().flex_wrap().gap_2()
                        .child(button("use-reading", tr("Use reading as album name"), can_edit && has_reading, false, cx,
                            move |pane, cx| pane.set_field(Field::Name, &text, cx)))
                        .child(button("use-han", tr("Use original Han as name note"), can_edit, false, cx,
                            move |pane, cx| pane.set_field(Field::Han, &han, cx)))))
            }
            Ok(SinoLookupRespDto::Reverse(result)) => Some(div().flex().flex_col().gap_2().text_sm()
                .child(message("Candidates for “{}”. Choose each symbol to append it to the draft Han name.", &[&result.input]))
                .when(!result.unmatched.is_empty(), |this|
                    this.child(message("Unmatched: {}", &[&(result.unmatched.join(", "))])))
                .children(result.result.iter().enumerate().map(|(entry_index, entry)| {
                    div().flex().flex_wrap().gap_2().child(entry.syllable.clone())
                        .children(entry.candidates.iter().take(8).enumerate().map(|(idx, candidate)| {
                            let han = candidate.clone();
                            button(
                                gpui::ElementId::Name(format!("sino-candidate-{entry_index}-{idx}").into()),
                                candidate.clone(), can_edit, false, cx,
                                move |pane, cx| {
                                    let name = format!("{}{han}", pane.draft.han);
                                    pane.set_field(Field::Han, &name, cx);
                                },
                            )
                        }))
                }))),
        }
    }

    fn render_uid(&self, can_edit: bool, cx: &mut Context<'_, Self>) -> Div {
        let enabled = !self.lookups.uid_busy;
        let can_search = !self.lookups.uid_input.read(cx).text().trim().is_empty();
        card(tr("Weibo UID Finder"))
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
                    .child(self.lookups.uid_input.clone()),
            )
            .child(div().flex().items_center().flex_wrap().gap_3()
                .child(Checkbox::new("uid-organizations")
                    .label(tr("Organizations only"))
                    .disabled(!enabled)
                    .checked(self.lookups.org_only)
                    .on_change(cx.listener(|pane, checked, _, cx| {
                        pane.lookups.org_only = *checked;
                        cx.notify();
                    })))
                .child(button("run-uid-lookup", if enabled { tr("Find UID") } else { tr("Searching…") },
                    enabled && can_search, false, cx, Self::lookup_uid)))
            .when_some(self.lookups.uid_result.as_ref(), |this, result| match result {
                Err(err) => this.child(error_line(err)),
                Ok(result) => this.child(Self::render_uid_result(result, can_edit, &self.draft.uids_text, cx)),
            })
    }

    fn render_uid_result(
        result: &FindUidRespDto,
        can_edit: bool,
        uids_text: &str,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let draft_uids = split_comma_tokens(uids_text);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(result.users.is_empty(), |this| {
                this.child(tr("No matching accounts."))
            })
            .children(
                result
                    .errors
                    .iter()
                    .map(|err| error_line(&format!("{}: {}", err.target, err.error))),
            )
            .children(result.users.iter().enumerate().map(|(index, user)| {
                let uid = user.uid.clone();
                let added = draft_uids.contains(&uid);
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .text_sm()
                    .border_b_1()
                    .border_color(tone(Tone::Border))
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
                    .child(button(
                        ("add-found-uid", index),
                        if added {
                            tr("Added to draft")
                        } else {
                            tr("Add UID to draft")
                        },
                        can_edit && !added,
                        false,
                        cx,
                        move |pane, cx| pane.append_uid(&uid, cx),
                    ))
            }))
    }
}

fn card(title: &'static str) -> Div {
    div()
        .flex_1()
        .min_w(px(280.))
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .border_1()
        .rounded_md()
        .border_color(tone(Tone::Border))
        .child(div().font_weight(gpui::FontWeight::BOLD).child(title))
}

fn error_line(err: &str) -> Div {
    div()
        .text_sm()
        .text_color(tone(Tone::Danger))
        .child(err.to_owned())
}

#[cfg(all(test, feature = "gpui-ui-test"))]
mod tests {
    use std::sync::Arc;

    use gpui::{
        EntityInputHandler as _, Focusable as _, KeyDownEvent, Keystroke, TestAppContext,
        VisualTestContext, px, size,
    };
    use w2g_core::config::save_config_doc;
    use w2g_core::config_profiles::ConfigDocument;
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;
    use crate::desktop::gpui_ui::albums::Stage;
    use crate::desktop::runtime::DesktopRuntime;

    #[gpui::test]
    async fn lookup_enter_ignores_ime_composition_repeats_and_modified_keys(
        cx: &mut TestAppContext,
    ) {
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
                    cx.new(|cx| AlbumsPane::new(runtime, window, cx))
                })
            })
            .await
            .expect("open AlbumsPane test window");
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        let pane = window.root(&mut cx).expect("mounted AlbumsPane");

        pane.update(&mut cx, |pane, cx| {
            pane.stage = Stage::Lookups;
            cx.notify();
        });
        cx.run_until_parked();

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
}
