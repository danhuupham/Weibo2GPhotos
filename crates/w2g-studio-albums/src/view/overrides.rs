//! Profile-specific draft controls. The owner drops them when switching profiles.
use crate::{AlbumDraft, AlbumsPane, Stage, TriBool};
use gpui::{App, Context, Div, Entity, SharedString, Subscription, Window, div, prelude::*, rems};
use gpui_component::select::{Select, SelectEvent, SelectItem, SelectState};
use w2g_studio_core::{input::modal_open, locale::tr};

impl SelectItem for TriBool {
    type Value = Self;
    fn value(&self) -> &Self {
        self
    }
    fn title(&self) -> SharedString {
        self.label().into()
    }
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let option = match self {
            Self::Inherit => "profile-choice-inherit",
            Self::True => "profile-choice-on",
            Self::False => "profile-choice-off",
        };
        div()
            .debug_selector(move || option.into())
            .child(self.title())
    }
}

pub(crate) struct OverridePickers {
    states: [Entity<SelectState<Vec<TriBool>>>; 2],
    _subscriptions: [Subscription; 2],
}

impl OverridePickers {
    pub(super) fn new(window: &mut Window, cx: &mut Context<'_, AlbumsPane>) -> Self {
        let states = std::array::from_fn(|_| {
            cx.new(|cx| {
                SelectState::new(
                    vec![TriBool::Inherit, TriBool::True, TriBool::False],
                    None,
                    window,
                    cx,
                )
            })
        });
        let subscriptions = std::array::from_fn(|i| {
            cx.subscribe_in(
                &states[i],
                window,
                move |pane, source, event: &SelectEvent<Vec<TriBool>>, window, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        if pane.workspace_active
                            && pane.stage == Stage::Profile
                            && pane.screening_open
                            && !pane.writing
                            && pane.confirmation.is_none()
                            && !modal_open(window, cx)
                            && (pane.creating || pane.draft.original_name.is_some())
                            && pane
                                .profile_pickers
                                .as_ref()
                                .is_some_and(|current| &current.states[i] == source)
                        {
                            if i == 0 {
                                pane.draft.solo_only = *value;
                            } else {
                                pane.draft.favorite_best_photos = *value;
                            }
                        }
                        cx.notify();
                    }
                },
            )
        });
        Self {
            states,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn render(
        &self,
        draft: &AlbumDraft,
        writing: bool,
        window: &mut Window,
        cx: &mut Context<'_, AlbumsPane>,
    ) -> Div {
        let fields = [
            ("profile-solo", "Only one person", draft.solo_only),
            (
                "profile-favorite",
                "Favorite best photos",
                draft.favorite_best_photos,
            ),
        ];
        div()
            .flex()
            .flex_wrap()
            .gap_3()
            .children(
                self.states
                    .iter()
                    .zip(fields)
                    .map(|(state, (id, label, value))| {
                        if state.read(cx).selected_value() != Some(&value) {
                            state.update(cx, |select, cx| {
                                select.set_selected_value(&value, window, cx)
                            });
                        }
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(rems(14.))
                            .max_w_full()
                            .gap_1()
                            .text_sm()
                            .child(tr(label))
                            .child(
                                div()
                                    .w(w2g_studio_core::input::SHORT_CHOICE)
                                    .max_w_full()
                                    .debug_selector(move || id.into())
                                    .child(
                                        Select::new(state)
                                            .id(id)
                                            .w_full()
                                            .disabled(writing)
                                            .accessibility_label(tr(label)),
                                    ),
                            )
                    }),
            )
    }
}
