//! Read-only Sync Run Plan inspector shared by the launcher and a saved album.
use gpui::{App, Context, Div, IntoElement, Render, Role, Stateful, Window, div, prelude::*, px};
use gpui_component::{
    WindowExt as _, dialog::DialogEntrance, label::Label, skeleton::Skeleton, v_flex,
};
use w2g_sync::run_plan::{DiscoveryForecast, PlanSelection, PlannedAlbum, SyncRunPlan};

use crate::locale::{Language, message, tr};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{BackendError, BackendErrorKind};

pub fn open(
    runtime: DesktopRuntime,
    selection: Option<(String, Vec<String>)>,
    on_close: impl Fn(&mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
        return false;
    }
    let view = cx.new(|cx: &mut Context<'_, PlanView>| {
        let task = cx.background_spawn(async move { runtime.inspect_saved_sync_plan(selection) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                view.result = Some(result);
                cx.notify();
            });
        })
        .detach();
        PlanView { result: None }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let _palette = crate::theme::paint_scope(cx);
        let on_close = on_close.clone();
        dialog
            .entrance(DialogEntrance::FadeSlide)
            .title(tr("Inspect sync plan"))
            .centered()
            .width(px(560.))
            .on_close(move |_, window, cx| {
                let on_close = on_close.clone();
                window.defer(cx, move |_, cx| on_close(cx));
            })
            .child(view.clone())
    });
    true
}

struct PlanView {
    result: Option<Result<SyncRunPlan, BackendError>>,
}

impl Render for PlanView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = crate::theme::paint_scope(cx);
        let content = v_flex()
            .id("sync-plan-content")
            .debug_selector(|| "sync-plan-content".into())
            .w_full()
            .gap_3()
            .text_sm();
        match &self.result {
            None => content.child(
                div()
                    .id("sync-plan-loading")
                    .role(Role::Status)
                    .aria_label(tr("Reading sync plan"))
                    .w_full()
                    .child(Skeleton::new().w_full().h_5().rounded_md()),
            ),
            Some(Err(error)) => content.child(Label::new(message(
                "Could not read the plan: {}",
                &[&error_detail(error, super::theme::language())],
            ))),
            Some(Ok(plan)) => {
                content
                    .child(Label::new(tr(plan.selection.label())))
                    .child(Label::new(tr(
                        "Based on saved settings and library records. Weibo was not scanned and Google Photos access was not checked. Future photos and uploads are unknown.",
                    )))
                    .child(Label::new(discovery_limit(plan)))
                    .when(plan.scoped && plan.selection == PlanSelection::AllConfigured, |body| {
                        body.child(Label::new(tr("Full-run permissions are restricted for this selection.")))
                    })
                    .when(plan.albums.is_empty(), |body| {
                        body.child(Label::new(tr("No sources selected; nothing will run.")))
                    })
                    .children(plan.albums.iter().enumerate().map(|(index, album)| album_section(index, album)))
                    .when(!plan.exclusions.is_empty(), |body| {
                        body.child(Label::new(message(
                            "Excluded Weibo UIDs: {}",
                            &[&plan.exclusions.join(", ")],
                        )))
                    })
            }
        }
    }
}

fn album_section(index: usize, album: &PlannedAlbum) -> Stateful<Div> {
    let destination = &album.destination;
    v_flex()
        .id(("sync-plan-album", index))
        .gap_1()
        .child(Label::new(album.local_name.clone()))
        .when_some(album.local_number, |body, number| {
            body.child(Label::new(message("Album profile number: {}", &[&number])))
        })
        .child(Label::new(message(
            "Weibo source UIDs: {}",
            &[&album.uids.join(", ")],
        )))
        .child(Label::new(tr(destination.status.label())))
        .when_some(destination.primary_id.as_ref(), |body, id| {
            body.child(Label::new(message(
                "Primary Google Photos album ID: {}",
                &[id],
            )))
        })
        .children(destination.shards.iter().enumerate().map(|(index, shard)| {
            Label::new(message(
                "Google Photos album ID for {}–{}: {}",
                &[&shard.start_year, &shard.end_year, &shard.remote_id],
            ))
            .id(("sync-plan-shard", index))
        }))
        .child(Label::new(album.pending_rows.map_or_else(
            || tr("Pending count unavailable.").to_owned(),
            |count| message("Recorded pending rows: {}", &[&count]),
        )))
        .children(album.actions.iter().map(|action| {
            let decision = tr(action.decision.label());
            let label = if action.requested {
                message(
                    "{}: {} · {}",
                    &[
                        &tr(action.operation.label()),
                        &decision,
                        &tr(action.reason.label()),
                    ],
                )
            } else {
                message(
                    "{}: {} (not requested) · {}",
                    &[
                        &tr(action.operation.label()),
                        &decision,
                        &tr(action.reason.label()),
                    ],
                )
            };
            Label::new(label).id(action.operation.key())
        }))
}

/// Map a typed album-preview or sync-plan backend error to its static localization key.
#[must_use]
pub fn album_command_error_key(error: &BackendError) -> Option<&'static str> {
    use BackendErrorKind::{Conflict, Unavailable};
    const LABELS: &[(BackendErrorKind, &str)] = &[
        (
            Conflict,
            "The saved sources changed. Refresh the album and review it again.",
        ),
        (Conflict, "Check cancelled."),
        (Unavailable, "Check cancelled."),
        (Unavailable, "Unavailable in the offline Studio demo."),
        (Unavailable, "Check your Weibo connection and try again."),
        (Unavailable, "Could not read the Weibo wall."),
    ];
    LABELS
        .iter()
        .find(|(kind, key)| *kind == error.kind && *key == error.message)
        .map(|(_, key)| *key)
}

fn error_detail(error: &BackendError, language: Language) -> &str {
    album_command_error_key(error).map_or(error.message.as_str(), |key| language.translate(key))
}

fn discovery_limit(plan: &SyncRunPlan) -> String {
    match plan.future_discovery {
        DiscoveryForecast::NotRequested => tr("No discovery is planned.").to_owned(),
        DiscoveryForecast::UnknownUntilDiscovery => plan.max_wall_pages_per_uid.map_or_else(
            || tr("Image-wall pages per account: unlimited").to_owned(),
            |pages| message("Image-wall pages per account: at most {}", &[&pages]),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_conflict_is_localized_but_unrecognized_diagnostics_stay_raw() {
        let source = "The saved sources changed. Refresh the album and review it again.";
        let translated = "Danh sách nguồn đã thay đổi. Hãy làm mới album và kiểm tra lại.";
        let conflict = BackendError::conflict(source);
        assert_eq!(error_detail(&conflict, Language::En), source);
        assert_eq!(error_detail(&conflict, Language::Vi), translated);
        // Matching English prose alone cannot turn an unrelated diagnostic into a catalog key.
        let unknown = BackendError::internal(source);
        assert_eq!(error_detail(&unknown, Language::Vi), source);
        let unknown = BackendError::bad_request("Synthetic unreadable snapshot");
        assert_eq!(error_detail(&unknown, Language::Vi), unknown.message);
    }
}
