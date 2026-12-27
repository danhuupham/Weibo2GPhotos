use crate::state::{Confirmation, Destination, Field, Stage};
use crate::view::{button, primary_button};
use crate::{AlbumDraft, AlbumsPane, TriBool};
use gpui::prelude::*;
use gpui::{Context, Div, Window, div, px};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{ActiveTheme as _, IconName, Sizable as _};
use w2g_studio_core::input::studio_input;
use w2g_studio_core::locale::tr;
use w2g_studio_core::theme::{empty_state, section_title};

impl AlbumsPane {
    pub(crate) fn render_profile(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let fields = |items: &[Field], window: &mut Window, cx: &mut Context<'_, Self>| {
            div().flex().flex_wrap().gap_3().children(
                items
                    .iter()
                    .map(|&kind| self.field(kind, window, cx).flex_1().min_w(px(224.))),
            )
        };
        let can_edit = self.creating || self.draft.original_name.is_some();
        let name_han = fields(&[Field::Name, Field::Han], window, cx);
        let uids = self.field(Field::Uids, window, cx);
        let binding =
            (self.selected.is_some() && !self.creating).then(|| self.render_binding(window, cx));
        let screening_open = self.screening_open;
        let has_overrides = self.draft.has_screening_overrides();
        let screening_toggle = div()
            .flex()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_3()
            .child(
                Button::new("profile-toggle-screening")
                    .ghost()
                    .small()
                    .icon(if screening_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label(if !screening_open && has_overrides {
                        tr("Screening and favorites · Custom")
                    } else {
                        tr("Screening and favorites")
                    })
                    .aria_expanded(screening_open)
                    .debug_selector(|| "profile-toggle-screening".into())
                    .on_click(cx.listener(|pane, _, _, cx| {
                        pane.screening_open = !pane.screening_open;
                        cx.notify();
                    })),
            );
        let content = div()
            .track_focus(&self.save_focus.profile_fields)
            .flex()
            .flex_col()
            .gap_3()
            .child(section_title(if self.creating {
                tr("Create local profile")
            } else {
                tr("Edit local profile")
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.creating {
                        tr("Choose an unused title. Creating this profile does not change Google Photos.")
                    } else {
                        tr("Saving edits only the local profile. The UID list replaces all current Weibo sources; verify every UID before saving.")
                    }),
            )
            .child(name_han)
            .child(uids)
            .children(binding)
            .child(screening_toggle)
            .when(screening_open, |form| {
                let screening = fields(&[Field::Face, Field::Ratio, Field::Multi], window, cx);
                let favorites = fields(&[Field::Favorite, Field::Aspects], window, cx);
                form.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_3()
                        .child(self.render_choice(
                            "solo",
                            tr("Solo portraits only"),
                            self.draft.solo_only,
                            |draft, value| draft.solo_only = value,
                            cx,
                        ))
                        .child(self.render_choice(
                            "favorite",
                            tr("Favorite best photos"),
                            self.draft.favorite_best_photos,
                            |draft, value| draft.favorite_best_photos = value,
                            cx,
                        )),
                )
                .child(screening)
                .child(favorites)
            });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(can_edit, |this| this.child(content))
            .when(!can_edit, |this| {
                if self.is_settled_empty_library() {
                    this.child(self.render_empty_library_cta(cx))
                } else if self.loading && self.albums.is_empty() {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("Checking Studio status…")),
                    )
                } else {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("Select an album, or choose New.")),
                    )
                }
            })
    }

    #[must_use]
    pub const fn is_settled_empty_library(&self) -> bool {
        self.albums.is_empty() && !self.creating && !self.loading && self.config_error.is_none()
    }

    pub fn render_empty_library_cta(&self, cx: &mut Context<'_, Self>) -> Div {
        div().child(
            empty_state(
                IconName::FolderOpen,
                tr("No albums yet"),
                tr("Create a local album profile with a title and Weibo UIDs to get started."),
                cx,
            )
            .child(
                primary_button(
                    "empty-create-album",
                    tr("Create your first album"),
                    !self.writing,
                    cx,
                    |pane, window, cx| {
                        pane.request_destination(Destination::New, window, cx);
                    },
                )
                .icon(IconName::Plus),
            ),
        )
    }

    pub(crate) fn field(
        &self,
        kind: Field,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let input = studio_input(
            &self.fields[kind as usize],
            kind.label(),
            kind.hint(),
            self.writing,
            window,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_1()
            .text_sm()
            .child(tr(kind.label()))
            .child(input)
    }

    fn render_choice(
        &self,
        id: &'static str,
        label: &'static str,
        current: TriBool,
        update: fn(&mut AlbumDraft, TriBool),
        cx: &mut Context<'_, Self>,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_sm()
            .flex_1()
            .min_w(px(310.))
            .child(div().mr_2().child(label))
            .children(
                [TriBool::Inherit, TriBool::True, TriBool::False]
                    .into_iter()
                    .enumerate()
                    .map(|(idx, value)| {
                        button(
                            (id, idx),
                            value.label(),
                            !self.writing,
                            current == value,
                            cx,
                            move |pane, _, cx| {
                                update(&mut pane.draft, value);
                                cx.notify();
                            },
                        )
                    }),
            )
    }

    pub(crate) fn can_remove_profile(&self) -> bool {
        self.stage == Stage::Profile
            && self.draft.original_name.is_some()
            && self.draft.original_name == self.selected
            && !self.writing
            && self.confirmation.is_none()
    }

    pub(crate) fn profile_buttons(&self, cx: &mut Context<'_, Self>) -> Div {
        let save = primary_button(
            "save-profile",
            tr("Save profile"),
            !self.writing && self.config_error.is_none() && (self.is_dirty() || self.creating),
            cx,
            Self::save,
        );
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let save = save.debug_selector(|| "save-profile".into());
        div()
            .track_focus(&self.save_focus.profile_actions)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(save)
            .child(button(
                "revert-profile",
                if self.creating {
                    tr("Cancel new profile")
                } else {
                    tr("Revert")
                },
                !self.writing && (self.is_dirty() || self.creating),
                false,
                cx,
                |pane, window, cx| {
                    if pane.creating {
                        pane.select(pane.selected.clone(), window, cx);
                        pane.load_covers(cx);
                    } else {
                        pane.revert(window, cx);
                    }
                },
            ))
            .when_some(self.draft.original_name.clone(), |this, name| {
                this.child(div().flex_1()).child(
                    button(
                        "remove-profile",
                        tr("Remove local profile…"),
                        self.can_remove_profile(),
                        false,
                        cx,
                        move |pane, _, cx| {
                            if pane.can_remove_profile()
                                && pane.draft.original_name.as_ref() == Some(&name)
                            {
                                pane.review_id = pane.review_id.wrapping_add(1);
                                pane.confirmation = Some(Confirmation::Remove {
                                    id: pane.review_id,
                                    name: name.clone(),
                                });
                                cx.notify();
                            }
                        },
                    )
                    .when(self.can_remove_profile(), |remove| {
                        remove
                            .track_focus(&self.remove_focus)
                            .text_color(cx.theme().danger)
                    })
                    .debug_selector(|| "remove-profile".into()),
                )
            })
    }
}
