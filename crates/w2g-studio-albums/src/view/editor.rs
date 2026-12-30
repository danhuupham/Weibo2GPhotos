use crate::state::{Confirmation, Destination, Field, Stage};
use crate::view::{button, segments};
use crate::{AlbumDraft, AlbumsPane, TriBool};
use gpui::prelude::*;
use gpui::{Context, Div, Window, div, rems};
use gpui_component::accordion::Accordion;
use gpui_component::button::ButtonVariants as _;
use gpui_component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_component::{ActiveTheme as _, IconName};
use w2g_studio_core::input::studio_input;
use w2g_studio_core::locale::tr;
use w2g_studio_core::motion::HoverIconExt as _;
use w2g_studio_core::theme::{card_hover_surface, card_surface, empty_state, section_title};

fn profile_section(id: &'static str, cx: &gpui::App) -> GroupBox {
    GroupBox::new().id(id).outline().content_style(
        gpui::StyleRefinement::default()
            .bg(card_surface(cx))
            .rounded_lg()
            .p_3()
            .gap_3(),
    )
}

impl AlbumsPane {
    pub(crate) fn render_profile(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let fields = |items: &[Field], window: &mut Window, cx: &mut Context<'_, Self>| {
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .children(items.iter().map(|&kind| {
                    self.field(kind, window, cx)
                        .flex_1()
                        .min_w(rems(14.))
                        .max_w_full()
                }))
        };
        let can_edit = self.creating || self.draft.original_name.is_some();
        let name_han = fields(&[Field::Name, Field::Han], window, cx);
        let uids = self.field(Field::Uids, window, cx);
        let binding = (self.selected.is_some() && !self.creating).then(|| {
            profile_section("album-profile-destination", cx).child(self.render_binding(window, cx))
        });
        let screening_open = self.screening_open;
        let screening_title = if !screening_open && self.draft.has_screening_overrides() {
            tr("Screening and favorites · Custom")
        } else {
            tr("Screening and favorites")
        };
        let profile = profile_section("album-profile-local", cx)
            .child(section_title(if self.creating {
                tr("Create album profile")
            } else {
                tr("Edit album profile")
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.creating {
                        tr("Choose an unused title. Creating this profile does not change Google Photos.")
                    } else {
                        tr("Edits affect only this album profile. The new UID list replaces all of its Weibo sources.")
                    }),
            )
            .child(name_han)
            .child(uids);
        let screening = Accordion::new("album-profile-screening")
            .h_auto()
            .flex_none()
            .item(|item| {
                let item = item
                    .bg(card_surface(cx))
                    .hover(|style| style.bg(card_hover_surface(cx)))
                    .open(screening_open)
                    .accessibility_id("profile-toggle-screening")
                    .accessibility_label(screening_title)
                    .title(
                        div()
                            .debug_selector(|| "profile-toggle-screening".into())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(screening_title),
                    );
                if !screening_open {
                    return item;
                }
                let screening = fields(&[Field::Face, Field::Ratio, Field::Multi], window, cx);
                let favorites = fields(&[Field::Favorite, Field::Aspects], window, cx);
                item.content_style(
                    gpui::StyleRefinement::default()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .pb_3(),
                )
                .child(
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
            })
            .on_toggle_click(cx.listener(|pane, open: &[usize], _, cx| {
                pane.screening_open = !open.is_empty();
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(can_edit, |this| {
                this.track_focus(&self.save_focus.profile_fields)
                    .child(profile)
                    .children(binding)
                    .child(screening)
            })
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
                tr("No album profiles yet"),
                tr("Give the album profile a title and add its Weibo UIDs."),
                cx,
            )
            .child(
                button(
                    "empty-create-album",
                    tr("Create your first album profile"),
                    !self.writing,
                    false,
                    cx,
                    |pane, window, cx| {
                        pane.request_destination(Destination::New, window, cx);
                    },
                )
                .hover_icon(IconName::Plus),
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
            .flex_col()
            .flex_1()
            .min_w(rems(14.))
            .max_w_full()
            .items_start()
            .gap_1()
            .text_sm()
            .child(label)
            .child(
                segments(id, cx).children(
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
                            .debug_selector(move || format!("profile-{id}-{idx}"))
                        }),
                ),
            )
    }

    pub(crate) fn can_remove_profile(&self) -> bool {
        self.stage == Stage::Profile
            && self.draft.original_name.is_some()
            && self.draft.original_name == self.selected
            && !self.writing
            && self.confirmation.is_none()
    }

    pub(super) fn profile_notice(
        &self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<super::MotionOffset> {
        let notice = self
            .notice
            .as_ref()
            .filter(|_| self.stage == Stage::Profile)?;
        let (color, label) = super::album_notice_label(notice, cx);
        Some(super::notice_entrance(
            "album-profile-notice",
            div()
                .id("album-profile-notice")
                .debug_selector(|| "album-profile-notice".into())
                .role(gpui::Role::Status)
                .aria_label(label.clone())
                .flex_none()
                .text_sm()
                .text_color(color)
                .child(label),
            window,
            cx,
        ))
    }

    pub(crate) fn profile_buttons(&self, cx: &mut Context<'_, Self>) -> Div {
        let save = button(
            "save-profile",
            tr("Save profile"),
            !self.writing && self.config_error.is_none() && (self.is_dirty() || self.creating),
            false,
            cx,
            Self::save,
        )
        .primary()
        .map(w2g_studio_core::theme::save_shortcut);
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
                        tr("Remove album profile…"),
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
