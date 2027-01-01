//! User-triggered checks only. Settings rendering and demo scenarios never start a request.
use super::{note, title};
use crate::search::SectionExt;
use crate::{Section, SettingsPane};
use gpui::{Context, Div, PathPromptOptions, Window, prelude::*};
use gpui_component::{Disableable, IconName, button::Button, h_flex, v_flex};
use std::path::PathBuf;
use w2g_desktop::updates::{CURRENT_VERSION, Package, UpdateCheck, UpdateError};
use w2g_studio_core::icons;
use w2g_studio_core::{
    input::modal_open,
    locale::{message, tr},
};

pub(super) mod restart;
use restart::RestartState;

#[derive(Default)]
pub(crate) enum UpdateState {
    #[default]
    Idle,
    Checking,
    NoRelease,
    Current,
    Available(Package),
    Choosing,
    Downloading,
    Saved(PathBuf),
    Failed(UpdateError),
    RetryDownload(Package, UpdateError),
    ManualFallback(Package),
    Restart(RestartState),
}

impl UpdateState {
    fn busy(&self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Choosing
                | Self::Downloading
                | Self::Restart(RestartState::Preparing(_) | RestartState::HandingOff)
        )
    }

    fn restart_offer(&self) -> Option<&Package> {
        match self {
            Self::Available(p) if p.supports_restart() => Some(p),
            _ => None,
        }
    }

    fn show_start(&self) -> bool {
        matches!(
            self,
            Self::Idle
                | Self::NoRelease
                | Self::Current
                | Self::Saved(_)
                | Self::Failed(_)
                | Self::Restart(RestartState::Cancelled)
        ) || self.restart_offer().is_some()
    }

    fn package(&self) -> Option<&Package> {
        match self {
            Self::Available(p) | Self::RetryDownload(p, _) | Self::ManualFallback(p) => Some(p),
            _ => None,
        }
    }

    fn description(&self, demo: bool) -> String {
        if demo {
            return error_label(UpdateError::Demo).into();
        }
        match self {
            Self::Idle => tr("Check GitHub Releases for a newer stable version.").into(),
            Self::Checking => tr("Checking for a Studio update…").into(),
            Self::NoRelease => tr("No stable release has been published yet.").into(),
            Self::Current => tr("No newer stable version is available.").into(),
            Self::Available(p) if p.supports_restart() => message("Version {} is available.", &[&p.tag()]),
            Self::Available(p) => message("Version {} is available. This installation supports manual updates only.", &[&p.tag()]),
            Self::Choosing => tr("Choose a folder for the update.").into(),
            Self::Downloading => tr("Downloading and verifying the package…").into(),
            Self::Saved(path) if path.extension().is_some_and(|ext| ext == "exe") => tr("Executable verified, not installed. Quit Studio and stop CLI jobs, then back up and replace the old executable, keeping its name and location. Leave your settings and library untouched.").into(),
            Self::Saved(_) => tr("Package verified, not installed. Quit Studio and extract into a temporary folder. Back up the old program files, then replace them in the install folder. Leave your settings and library untouched.").into(),
            Self::Failed(error) | Self::RetryDownload(_, error) => error_label(*error).into(),
            Self::ManualFallback(_) => tr("Studio could not prepare an in-place update here. Choose Download update to save a verified copy instead.").into(),
            Self::Restart(state) => state.description(),
        }
    }
}

fn error_label(error: UpdateError) -> &'static str {
    match error {
        UpdateError::Demo => tr("The offline demo does not check for or download updates."),
        UpdateError::UnsupportedSystem => {
            tr("No portable Studio package is available for this platform.")
        }
        UpdateError::Network => {
            tr("The update request failed. Check your connection and try again.")
        }
        UpdateError::RetryLater => tr("GitHub is limiting requests. Try again later."),
        UpdateError::InvalidRelease => {
            tr("The release information was not valid. Nothing was installed.")
        }
        UpdateError::NoPackage => tr("This release has no Studio package for this platform."),
        UpdateError::Verification => tr("The package could not be verified. No package was saved."),
        UpdateError::InternetZone => tr(
            "Could not mark the EXE as an internet download. Choose a local NTFS folder or download it from the official GitHub Releases page.",
        ),
        UpdateError::Destination => {
            tr("Could not save the package. Choose another folder and try again.")
        }
        UpdateError::AlreadyExists => tr(
            "A file with this name already exists. Choose another folder; nothing was overwritten.",
        ),
        UpdateError::ManualOnly => tr(
            "This installation cannot update in place. Check for updates again and choose Download update.",
        ),
        UpdateError::ReleaseChanged => tr("The release changed. Check for updates again."),
        UpdateError::Busy => {
            tr("Studio or a CLI job is busy. Wait for it to finish, then try again.")
        }
        UpdateError::Handoff => tr(
            "Studio could not start the update. Check for updates again or download the package manually.",
        ),
    }
}

impl SettingsPane {
    pub(super) fn studio_updates(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let demo = self.runtime.is_demo();
        let disabled = demo || modal_open(window, cx) || self.updates.busy();
        let restart = self.one_click_updates && self.updates.show_start();
        v_flex()
            .pt_2()
            .gap_2()
            .child(title(tr("Studio updates")))
            .child(note(
                gpui::text!(
                    id = "studio-update-version",
                    message("Installed version: {}", &[&CURRENT_VERSION])
                ),
                cx,
            ))
            .child(
                note(
                    gpui::text!(id = "studio-update-status", self.update_status(demo)),
                    cx,
                )
                .id("studio-update-announcement")
                .role(gpui::Role::Status),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .when(restart, |row| row.child(self.restart_button(disabled, cx)))
                    .when(!restart && !self.updates.busy(), |row| {
                        row.child(
                            Button::new("studio-update-check")
                                .debug_selector(|| "studio-update-check".into())
                                .label(tr("Check for updates"))
                                .icon(IconName::Search)
                                .disabled(disabled)
                                .on_click(
                                    cx.listener(|pane, _, window, cx| {
                                        pane.check_update(window, cx)
                                    }),
                                ),
                        )
                    })
                    .when_some(self.cancel_button(window, cx), |row, cancel| {
                        row.child(cancel)
                    })
                    .when(!restart && self.updates.package().is_some(), |row| {
                        row.child(
                            Button::new("studio-update-download")
                                .debug_selector(|| "studio-update-download".into())
                                .label(tr("Download update"))
                                .icon(IconName::ArrowDown)
                                .disabled(disabled)
                                .on_click(cx.listener(|pane, _, window, cx| {
                                    pane.pick_update_folder(window, cx)
                                })),
                        )
                    })
                    .when(matches!(self.updates, UpdateState::Saved(_)), |row| {
                        row.child(
                            Button::new("studio-update-reveal")
                                .label(tr("Show downloaded package"))
                                .icon(icons::OPEN_PATH)
                                .disabled(disabled)
                                .on_click(cx.listener(|pane, _, window, cx| {
                                    if pane.update_controls_active(window, cx)
                                        && let UpdateState::Saved(path) = &pane.updates
                                    {
                                        cx.reveal_path(path);
                                    }
                                })),
                        )
                    }),
            )
    }

    fn update_controls_active(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        !self.runtime.is_demo()
            && !modal_open(window, cx)
            && self.visible_page.get() == Some(Section::Storage)
            && self.settings.read(cx).selected_index().page_ix == Section::Storage.index().page_ix
    }

    fn check_update(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.update_controls_active(window, cx)
            || self.updates.busy()
            || (self.one_click_updates && self.updates.show_start())
        {
            return;
        }
        self.updates = UpdateState::Checking;
        cx.notify();
        let runtime = self.runtime.clone();
        #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
        let fixture = self.manual_check_fixture.clone();
        let task = cx.background_spawn(async move {
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            if let Some(replies) = fixture {
                return replies.recv().await.unwrap_or(Err(UpdateError::Network));
            }
            runtime.check_studio_update()
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |pane, _, cx| {
                pane.updates = match result {
                    Ok(UpdateCheck::Available(p)) => UpdateState::Available(p),
                    Ok(UpdateCheck::Current) => UpdateState::Current,
                    Ok(UpdateCheck::NoRelease) => UpdateState::NoRelease,
                    Err(e) => UpdateState::Failed(e),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_update_folder(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.update_controls_active(window, cx) {
            return;
        }
        let Some(package) = self.updates.package() else {
            return;
        };
        let package = package.clone();
        let previous = std::mem::replace(&mut self.updates, UpdateState::Choosing);
        cx.notify();
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("Choose a folder for the update.").into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let choice = selection.await;
            let _ = view.update_in(cx, move |pane, window, cx| {
                match choice {
                    Ok(Ok(Some(paths)))
                        if paths.len() == 1 && pane.update_controls_active(window, cx) =>
                    {
                        pane.start_update_download(
                            package,
                            paths.into_iter().next().expect("one selected folder"),
                            window,
                            cx,
                        );
                    }
                    Ok(Ok(_)) => pane.updates = previous,
                    _ => {
                        pane.updates = UpdateState::RetryDownload(package, UpdateError::Destination)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_update_download(
        &mut self,
        package: Package,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.updates = UpdateState::Downloading;
        let runtime = self.runtime.clone();
        let request = package.clone();
        let task =
            cx.background_spawn(async move { runtime.download_studio_update(&request, &folder) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |pane, _, cx| {
                pane.updates = match result {
                    Ok(path) => UpdateState::Saved(path),
                    Err(e) => UpdateState::RetryDownload(package, e),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod tests;
