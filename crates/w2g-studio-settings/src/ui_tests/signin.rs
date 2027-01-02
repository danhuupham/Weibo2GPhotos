//! Standalone GPUI UI tests for Settings sign-in flows (Weibo QR and Google Photos embedded auth).

#[path = "motion.rs"]
mod motion;

use crate::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext, Window, size};
use gpui::{div, prelude::*, px};
use w2g_core::credentials::MemoryCredentialStore;
use w2g_desktop::types::ConnectionStatus;
use w2g_studio_core::preferences::Language;
use w2g_studio_core::theme::{init_kit, paint_scope};
use w2g_studio_core::{notices::Notices, route::Workspace, theme};

#[cfg(windows)]
const CREDENTIALS: (&str, &str) = (
    "studio-notice-credentials",
    "dismiss-studio-notice-credentials",
);

#[cfg(windows)]
fn assert_notice(
    cx: &mut VisualTestContext,
    id: &'static str,
    label: &str,
    visible: bool,
) -> Option<()> {
    assert_eq!(tree(cx)?.contains(label), visible, "{id}: receipt text");
    assert_eq!(
        cx.debug_bounds(id).is_some(),
        visible,
        "{id}: receipt bounds"
    );
    Some(())
}

struct SettingsHost {
    pane: Entity<SettingsPane>,
    notices: Entity<Notices>,
    _subs: Vec<Subscription>,
}

impl Render for SettingsHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        div()
            .relative()
            .size_full()
            .child(self.pane.clone())
            .child(Notices::layer(&self.notices, cx))
    }
}

fn mount_settings_host(
    cx: &mut TestAppContext,
    store: Arc<MemoryCredentialStore>,
) -> Option<(
    Entity<SettingsPane>,
    &mut VisualTestContext,
    tempfile::TempDir,
)> {
    let temp = tempfile::tempdir().ok()?;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("fixture.sqlite3"),
        store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(init_kit);
    let (root, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        theme::update(cx, style, window.appearance());
        let focus = cx.focus_handle();
        let notices = cx.new(|cx| Notices::new(focus, window, cx));
        let pane = cx.new(|cx| SettingsPane::new(runtime, window, cx));
        let n_ref = notices.clone();
        let sub = cx.subscribe_in(
            &pane,
            window,
            move |_, _, event: &NoticeEvent, window, cx| {
                n_ref.update(cx, |n, cx| {
                    n.project(Workspace::Settings, false, window, cx);
                    n.update(event, window, cx);
                });
            },
        );
        let host = cx.new(|_| SettingsHost {
            pane: pane.clone(),
            notices,
            _subs: vec![sub],
        });
        gpui_component::Root::new(host, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(760.)));
    cx.simulate_accessibility_activation();
    redraw(cx);
    let pane = root.read_with(cx, |root, app| {
        root.view()
            .clone()
            .downcast::<SettingsHost>()
            .ok()
            .map(|host| host.read(app).pane.clone())
    })?;
    Some((pane, cx, temp))
}

fn click(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
    let bounds = cx.debug_bounds(selector)?;
    cx.simulate_click(bounds.center(), Modifiers::default());
    redraw(cx);
    Some(())
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn tree(cx: &mut VisualTestContext) -> Option<String> {
    redraw(cx);
    cx.update(|window, _| window.debug_a11y_tree_json())
}

#[cfg(windows)]
mod qr_test_driver {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use w2g_core::shutdown::StopEvent;
    use w2g_weibo::models::WeiboError;
    use w2g_weibo::qr_login::{QrLoginResult, QrPollOutcome};

    use crate::weibo_qr::{QrSessionHandle, QrSignInDriver};

    struct StubQrSession {
        png: Vec<u8>,
        outcomes: Mutex<VecDeque<Result<QrPollOutcome, WeiboError>>>,
    }

    impl QrSessionHandle for StubQrSession {
        fn qr_image_bytes(&self) -> &[u8] {
            &self.png
        }

        fn poll(&self, _stop_event: &StopEvent) -> Result<QrPollOutcome, WeiboError> {
            self.outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(WeiboError::aborted("test pause")))
        }
    }

    pub(super) struct StubQrDriver {
        pub(super) png: Vec<u8>,
        pub(super) starts: AtomicUsize,
        pub(super) last_stop: Mutex<Option<StopEvent>>,
        pub(super) serialized: String,
    }

    impl QrSignInDriver for StubQrDriver {
        fn start(&self, stop_event: &StopEvent) -> Result<Box<dyn QrSessionHandle>, WeiboError> {
            *self.last_stop.lock().unwrap() = Some(stop_event.clone());
            let attempt = self.starts.fetch_add(1, Ordering::SeqCst);
            let outcomes = match attempt {
                0 => vec![Ok(QrPollOutcome::Expired)],
                1 => vec![
                    Ok(QrPollOutcome::Scanned),
                    Err(WeiboError::aborted("pause on scanned")),
                ],
                2 => vec![Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                    self.serialized.clone(),
                    vec!["SUB".to_owned(), "SUBP".to_owned()],
                )))],
                _ => vec![Err(WeiboError::aborted("pause on waiting"))],
            };
            Ok(Box::new(StubQrSession {
                png: self.png.clone(),
                outcomes: Mutex::new(outcomes.into()),
            }))
        }

        fn poll_interval(&self) -> Duration {
            Duration::ZERO
        }
    }

    struct MutatingSession {
        png: Vec<u8>,
        serialized: String,
        store: std::sync::Arc<w2g_core::credentials::MemoryCredentialStore>,
        attempt: usize,
        manual_replacement: String,
    }

    impl QrSessionHandle for MutatingSession {
        fn qr_image_bytes(&self) -> &[u8] {
            &self.png
        }

        fn poll(&self, _stop_event: &StopEvent) -> Result<QrPollOutcome, WeiboError> {
            use w2g_core::credentials::{
                CredentialKey, delete_credential_from, save_credential_to,
            };

            match self.attempt {
                0 => {
                    let _ = delete_credential_from(self.store.as_ref(), CredentialKey::WeiboCookie);
                }
                1 => {
                    let _ = save_credential_to(
                        self.store.as_ref(),
                        CredentialKey::WeiboCookie,
                        &self.manual_replacement,
                    );
                }
                _ => {}
            }
            Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                self.serialized.clone(),
                vec!["SUB".to_owned()],
            )))
        }
    }

    pub(super) struct MutatingDriver {
        pub(super) png: Vec<u8>,
        pub(super) serialized: String,
        pub(super) store: std::sync::Arc<w2g_core::credentials::MemoryCredentialStore>,
        pub(super) manual_replacement: String,
        pub(super) starts: AtomicUsize,
    }

    impl QrSignInDriver for MutatingDriver {
        fn start(&self, _stop_event: &StopEvent) -> Result<Box<dyn QrSessionHandle>, WeiboError> {
            let attempt = self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(MutatingSession {
                png: self.png.clone(),
                serialized: self.serialized.clone(),
                store: std::sync::Arc::clone(&self.store),
                attempt,
                manual_replacement: self.manual_replacement.clone(),
            }))
        }

        fn poll_interval(&self) -> Duration {
            Duration::ZERO
        }
    }
}

#[cfg(windows)]
#[gpui::test]
fn weibo_qr_signin_dialog_handles_refresh_confirm_and_cancel(cx: &mut TestAppContext) {
    assert_eq!(
        check_weibo_qr_signin_dialog(cx),
        Some(()),
        "exercise the Weibo QR sign-in modal states, keyring save, and cancellation"
    );
}

#[cfg(windows)]
fn check_weibo_qr_signin_dialog(cx: &mut TestAppContext) -> Option<()> {
    use std::io::Cursor;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use image::{ImageFormat, Rgba, RgbaImage};
    use w2g_core::credentials::{CredentialKey, CredentialStore};

    const SECRET_SUB: &str = "_2A25StudioQrUiCanarySecret";

    let mut png = Vec::new();
    RgbaImage::from_pixel(24, 24, Rgba([0, 0, 0, 255]))
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    let serialized = serde_json::json!([
        {
            "name": "SUB",
            "value": SECRET_SUB,
            "domain": ".weibo.com",
            "path": "/",
            "expires": 4_102_444_800.0,
            "secure": true,
            "httpOnly": true
        },
        {
            "name": "SUBP",
            "value": "0033StudioQrUiSubp",
            "domain": ".weibo.com",
            "path": "/",
            "expires": 4_102_444_800.0,
            "secure": true,
            "httpOnly": false
        }
    ])
    .to_string();
    let driver = Arc::new(qr_test_driver::StubQrDriver {
        png,
        starts: AtomicUsize::new(0),
        last_stop: Mutex::new(None),
        serialized: serialized.clone(),
    });
    let store = Arc::new(MemoryCredentialStore::default());
    let (pane, cx, _temp) = mount_qr_settings_pane(cx, Arc::clone(&store), &driver)?;
    let trigger_focus = pane.read_with(cx, |pane, _| pane.qr_trigger_focus.clone());

    // Attempt 0: Expired state inside the real modal.
    click(cx, "weibo-qr-signin")?;
    assert!(cx.debug_bounds("weibo-qr-dialog-body").is_some());
    assert!(cx.debug_bounds("weibo-qr-expired-frame").is_some());
    assert!(tree(cx)?.contains("QR code expired. Select Refresh QR for a new code."));

    // Attempt 1: Refresh -> Scanned state with QR image rendered.
    click(cx, "weibo-qr-refresh")?;
    assert!(cx.debug_bounds("weibo-qr-image-frame").is_some());
    assert!(tree(cx)?.contains("Scanned. Confirm sign-in on your phone."));

    // Attempt 2: Refresh -> Confirmed -> saved to keyring, dialog closed, no secret leaked.
    click(cx, "weibo-qr-refresh")?;
    assert!(cx.debug_bounds("weibo-qr-dialog-body").is_none());
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).ok()?.as_deref(),
        Some(serialized.as_str())
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane
            .app
            .as_ref()
            .map(|app| app.auth.weibo_status)),
        Some(ConnectionStatus::Configured)
    );
    assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", true)?;
    assert!(!tree(cx)?.contains(SECRET_SUB));
    assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

    verify_qr_dialog_cancel(cx, &pane, &driver, &trigger_focus)
}

#[cfg(windows)]
fn mount_qr_settings_pane<'a>(
    cx: &'a mut TestAppContext,
    store: Arc<MemoryCredentialStore>,
    driver: &Arc<qr_test_driver::StubQrDriver>,
) -> Option<(
    Entity<SettingsPane>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
)> {
    let cloned = Arc::clone(driver);
    let injected: Arc<dyn QrSignInDriver> = cloned;
    mount_qr_settings_pane_with(cx, store, injected)
}

#[cfg(windows)]
fn mount_qr_settings_pane_with(
    cx: &mut TestAppContext,
    store: Arc<MemoryCredentialStore>,
    injected: Arc<dyn QrSignInDriver>,
) -> Option<(
    Entity<SettingsPane>,
    &mut VisualTestContext,
    tempfile::TempDir,
)> {
    let (pane, cx, temp) = mount_settings_host(cx, store)?;
    pane.update(cx, |pane, cx| {
        pane.qr_driver = injected;
        cx.notify();
    });
    redraw(cx);
    Some((pane, cx, temp))
}

#[cfg(windows)]
fn verify_qr_dialog_cancel(
    cx: &mut VisualTestContext,
    pane: &Entity<SettingsPane>,
    driver: &qr_test_driver::StubQrDriver,
    trigger_focus: &gpui::FocusHandle,
) -> Option<()> {
    const SAVED: &str = "Schedule saved.";
    const RECEIPT: &str = "studio-notice-schedule";
    pane.update(cx, |_, cx| show_notice(NoticeSource::Schedule, SAVED, cx));
    // A new same-priority receipt waits while the successful sign-in receipt
    // is displayed. Dismiss the actual card so the Schedule confirmation
    // becomes the displayed receipt before testing modal suspension.
    const SIGNED_IN: &str = "Signed in to Weibo via QR.";
    assert_notice(cx, CREDENTIALS.0, SIGNED_IN, true)?;
    assert_notice(cx, RECEIPT, SAVED, false)?;
    assert!(tree(cx)?.contains("1 more notification"));
    click(cx, CREDENTIALS.1)?;
    assert_notice(cx, CREDENTIALS.0, SIGNED_IN, false)?;
    // Deliver Kit's exit transition before interacting with another control.
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(400));
    redraw(cx);
    cx.update(Window::simulate_next_frame);
    redraw(cx);
    assert_notice(cx, RECEIPT, SAVED, true)?;
    click(cx, "weibo-qr-signin")?;
    assert!(cx.debug_bounds("weibo-qr-image-frame").is_some());
    assert!(tree(cx)?.contains("Open the Weibo mobile app and scan this QR code to sign in."));
    assert_notice(cx, RECEIPT, SAVED, false)?;
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(6));
    assert_notice(cx, RECEIPT, SAVED, false)?;
    let active_stop = driver.last_stop.lock().unwrap().clone()?;
    assert!(!active_stop.is_set());
    // Pressing Enter on the dialog body must not dismiss or cancel QR sign-in.
    click(cx, "weibo-qr-dialog-body")?;
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("weibo-qr-dialog-body").is_some());
    assert!(!active_stop.is_set());
    click(cx, "weibo-qr-cancel")?;
    assert!(cx.debug_bounds("weibo-qr-dialog-body").is_none());
    assert!(active_stop.is_set());
    assert!(pane.read_with(cx, |pane, _| pane.qr_signin.is_none()));
    assert!(cx.update(|window, _| trigger_focus.is_focused(window)));
    assert_notice(cx, RECEIPT, SAVED, true)?;
    Some(())
}

#[cfg(windows)]
#[gpui::test]
fn weibo_qr_signin_discards_stale_session_after_concurrent_clear_and_replace(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        check_weibo_qr_signin_stale_clear_and_replace(cx),
        Some(()),
        "concurrent Clear or Replace must prevent a pending Studio QR sign-in from overwriting credentials"
    );
}

#[cfg(windows)]
fn check_weibo_qr_signin_stale_clear_and_replace(cx: &mut TestAppContext) -> Option<()> {
    use std::io::Cursor;
    use std::sync::atomic::AtomicUsize;

    use image::{ImageFormat, Rgba, RgbaImage};
    use w2g_core::credentials::{CredentialKey, CredentialStore, save_credential_to};

    let mut png = Vec::new();
    RgbaImage::from_pixel(24, 24, Rgba([0, 0, 0, 255]))
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    let qr_cookie = serde_json::json!([
        {
            "name": "SUB",
            "value": "_2A25StudioQrStaleTest",
            "domain": ".weibo.com",
            "path": "/",
            "expires": 4_102_444_800.0,
            "secure": true,
            "httpOnly": true
        }
    ])
    .to_string();
    let manual_cookie = "SUB=_2A25ManualDuringPendingQr".to_owned();
    let store = Arc::new(MemoryCredentialStore::default());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, "SUB=_2A25Old").ok()?;

    let driver: Arc<dyn QrSignInDriver> = Arc::new(qr_test_driver::MutatingDriver {
        png,
        serialized: qr_cookie.clone(),
        store: Arc::clone(&store),
        manual_replacement: manual_cookie.clone(),
        starts: AtomicUsize::new(0),
    });
    let (pane, cx, _temp) = mount_qr_settings_pane_with(cx, Arc::clone(&store), driver)?;

    // Attempt 0: Cleared while pending -> stale QR discarded, keyring stays empty, no success notice.
    click(cx, "weibo-qr-signin")?;
    assert!(cx.debug_bounds("weibo-qr-failed-frame").is_some());
    assert!(tree(cx)?.contains("discarded"));
    assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", false)?;
    assert_eq!(store.get(CredentialKey::WeiboCookie).ok()?, None);
    assert_eq!(
        pane.read_with(cx, |pane, _| pane
            .app
            .as_ref()
            .map(|app| app.auth.weibo_status)),
        Some(ConnectionStatus::Visitor)
    );

    // Attempt 1: Replaced while pending -> stale QR discarded, manual cookie preserved.
    click(cx, "weibo-qr-refresh")?;
    assert!(cx.debug_bounds("weibo-qr-failed-frame").is_some());
    assert!(tree(cx)?.contains("discarded"));
    assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", false)?;
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).ok()?.as_deref(),
        Some(manual_cookie.as_str())
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane
            .app
            .as_ref()
            .map(|app| app.auth.weibo_status)),
        Some(ConnectionStatus::Configured)
    );

    // Attempt 2: Retry with unchanged baseline -> commits new QR session cleanly.
    click(cx, "weibo-qr-refresh")?;
    assert!(cx.debug_bounds("weibo-qr-dialog-body").is_none());
    assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", true)?;
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).ok()?.as_deref(),
        Some(qr_cookie.as_str())
    );
    Some(())
}

#[cfg(windows)]
mod google_test_driver {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use w2g_core::credentials::{
        CredentialKey, MemoryCredentialStore, delete_credential_from, save_credential_to,
    };
    use w2g_core::shutdown::StopEvent;
    use w2g_gphotos::auth::REQUIRED_AUTH_KEYS;
    use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
    use w2g_gphotos::error::RpcError;

    use crate::google_auth::GoogleAuthDriver;

    pub(super) fn sample_gp_cred(email: &str, token: &str) -> String {
        REQUIRED_AUTH_KEYS
            .iter()
            .map(|k| match *k {
                "Email" => format!("Email={}", email.replace('@', "%40")),
                "Token" => format!("Token={token}"),
                other => format!("{other}=v"),
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    pub(super) enum StepBehavior {
        Verify(VerifiedGooglePhotosAuth),
        Fail(RpcError),
        VerifyAfterClear {
            verified: VerifiedGooglePhotosAuth,
            store: Arc<MemoryCredentialStore>,
        },
        VerifyAfterReplace {
            verified: VerifiedGooglePhotosAuth,
            store: Arc<MemoryCredentialStore>,
            replacement: String,
        },
    }

    pub(super) struct StubGoogleDriver {
        pub(super) steps: Mutex<VecDeque<StepBehavior>>,
        pub(super) seen_tokens: Mutex<Vec<String>>,
    }

    impl GoogleAuthDriver for StubGoogleDriver {
        fn connect(
            &self,
            oauth_token: &str,
            _stop_event: &StopEvent,
        ) -> Result<VerifiedGooglePhotosAuth, RpcError> {
            self.seen_tokens
                .lock()
                .unwrap()
                .push(oauth_token.to_owned());
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected GoogleAuthDriver::connect call");
            match step {
                StepBehavior::Verify(verified) => Ok(verified),
                StepBehavior::Fail(err) => Err(err),
                StepBehavior::VerifyAfterClear { verified, store } => {
                    let _ = delete_credential_from(store.as_ref(), CredentialKey::GpAuthData);
                    Ok(verified)
                }
                StepBehavior::VerifyAfterReplace {
                    verified,
                    store,
                    replacement,
                } => {
                    let _ =
                        save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &replacement);
                    Ok(verified)
                }
            }
        }
    }
}

#[cfg(windows)]
fn mount_google_settings_pane(
    cx: &mut TestAppContext,
    store: Arc<MemoryCredentialStore>,
    driver: Arc<dyn GoogleAuthDriver>,
) -> Option<(
    Entity<SettingsPane>,
    &mut VisualTestContext,
    tempfile::TempDir,
)> {
    let (pane, cx, temp) = mount_settings_host(cx, store)?;
    pane.update(cx, |pane, cx| {
        pane.google_driver = driver;
        cx.notify();
    });
    redraw(cx);
    Some((pane, cx, temp))
}

#[cfg(windows)]
fn submit_google_token(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
    token: &str,
) -> Option<()> {
    pane.update_in(cx, |pane, window, cx| {
        if let Some(flow) = pane.google_signin.as_ref() {
            flow.token_input
                .update(cx, |input, cx| input.set_value(token, window, cx));
        }
    });
    redraw(cx);
    click(cx, "google-auth-verify")
}

#[cfg(windows)]
#[gpui::test]
fn google_photos_embedded_signin_dialog_verifies_confirms_refreshes_and_cancels(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        check_google_photos_embedded_signin_dialog(cx),
        Some(()),
        "exercise Connect Google Photos modal verification, account confirmation, mismatch warning, Back, Escape, and Cancel"
    );
}

#[cfg(windows)]
fn check_google_photos_embedded_signin_dialog(cx: &mut TestAppContext) -> Option<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use w2g_core::credentials::{CredentialKey, CredentialStore};
    use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
    use w2g_gphotos::error::RpcError;

    const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticStudioCanaryToken999";
    const MASTER_FIRST: &str = "aas_et/SyntheticStudioFirstMaster";
    const MASTER_REFRESH: &str = "aas_et/SyntheticStudioRefreshMaster";
    const MASTER_SECOND: &str = "aas_et/SyntheticStudioSecondMaster";

    let first_cred = google_test_driver::sample_gp_cred("first@example.com", MASTER_FIRST);
    let first_verified = VerifiedGooglePhotosAuth::from_verified_credential(&first_cred).ok()?;
    let first_refresh_cred =
        google_test_driver::sample_gp_cred("first@example.com", MASTER_REFRESH);
    let first_refresh =
        VerifiedGooglePhotosAuth::from_verified_credential(&first_refresh_cred).ok()?;
    let second_cred = google_test_driver::sample_gp_cred("second@example.com", MASTER_SECOND);
    let second_verified = VerifiedGooglePhotosAuth::from_verified_credential(&second_cred).ok()?;

    let driver = Arc::new(google_test_driver::StubGoogleDriver {
        steps: Mutex::new(VecDeque::from([
            google_test_driver::StepBehavior::Fail(RpcError::GoogleAuthExpired {
                message: "Google rejected the oauth_token cookie.".to_owned(),
                status_code: Some(403),
            }),
            google_test_driver::StepBehavior::Verify(first_verified.clone()),
            google_test_driver::StepBehavior::Verify(first_verified.clone()),
            google_test_driver::StepBehavior::Verify(second_verified),
            google_test_driver::StepBehavior::Verify(first_refresh.clone()),
        ])),
        seen_tokens: Mutex::new(Vec::new()),
    });
    let store = Arc::new(MemoryCredentialStore::default());
    let cloned_driver = Arc::clone(&driver);
    let injected: Arc<dyn GoogleAuthDriver> = cloned_driver;
    let (pane, cx, _temp) = mount_google_settings_pane(cx, Arc::clone(&store), injected)?;
    let trigger_focus = pane.read_with(cx, |pane, _| pane.google_trigger_focus.clone());

    // 1-2. Local validation, unconditional secret redaction, and server error handling.
    verify_google_input_errors(&pane, cx, &driver, &store, OAUTH_CANARY)?;

    // 3. Verify -> Confirming shows email, wipes input, Back returns cleanly without saving.
    click(cx, "google-auth-verify")?;
    assert!(cx.debug_bounds("google-auth-verified-card").is_some());
    assert!(cx.debug_bounds("google-auth-mismatch-warning").is_none());
    let confirm_tree = tree(cx)?;
    assert!(confirm_tree.contains("Verified Google Photos access for first@example.com."));
    assert!(!confirm_tree.contains(OAUTH_CANARY));
    assert!(!confirm_tree.contains(MASTER_FIRST));
    assert!(pane.read_with(cx, |pane, app| {
        pane.google_signin
            .as_ref()
            .is_some_and(|flow| flow.token_input.read(app).value().is_empty())
    }));
    click(cx, "google-auth-back")?;
    assert!(cx.debug_bounds("google-auth-token-input").is_some());
    assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);

    // 4. Verify again; Enter on body does not dismiss; Confirm saves & restores focus.
    submit_google_token(&pane, cx, OAUTH_CANARY)?;
    click(cx, "google-auth-dialog-body")?;
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-verified-card").is_some());
    click(cx, "google-auth-confirm")?;
    assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
    assert_eq!(
        store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
        Some(first_verified.serialized())
    );
    assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", true)?;
    assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

    // 5. Different account is blocked on shared OS keyring; Escape & same-account refresh work.
    verify_google_mismatch_blocked_escape_and_refresh(
        &pane,
        cx,
        &store,
        &trigger_focus,
        OAUTH_CANARY,
        first_verified.serialized(),
        first_refresh.serialized(),
    )
}

#[cfg(windows)]
fn verify_google_input_errors(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
    driver: &google_test_driver::StubGoogleDriver,
    store: &Arc<MemoryCredentialStore>,
    oauth_canary: &str,
) -> Option<()> {
    use w2g_core::credentials::{CredentialKey, CredentialStore};

    click(cx, "google-photos-signin")?;
    assert!(cx.debug_bounds("google-auth-dialog-body").is_some());
    assert!(cx.debug_bounds("google-auth-open-signin").is_some());
    click(cx, "google-auth-token-input")?;
    cx.simulate_input("short");
    redraw(cx);
    click(cx, "google-auth-verify")?;
    assert!(cx.debug_bounds("google-auth-error").is_some());
    assert_eq!(driver.seen_tokens.lock().unwrap().len(), 0);

    pane.update_in(cx, |pane, window, cx| {
        use gpui::EntityInputHandler as _;

        if let Some(flow) = pane.google_signin.as_ref() {
            flow.token_input.update(cx, |input, cx| {
                input.set_value(oauth_canary, window, cx);
                let utf16_len = oauth_canary.encode_utf16().count();
                let mut adjusted = None;
                let visible = input.text_for_range(0..utf16_len, &mut adjusted, window, cx);
                assert_eq!(visible.as_deref(), Some("•".repeat(utf16_len).as_str()));
            });
        }
    });
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-toggle-reveal").is_none());
    assert!(!tree(cx)?.contains(oauth_canary));
    click(cx, "google-auth-verify")?;
    assert!(tree(cx)?.contains("Google rejected the oauth_token cookie."));
    assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);
    Some(())
}

#[cfg(windows)]
fn verify_google_mismatch_blocked_escape_and_refresh(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
    store: &Arc<MemoryCredentialStore>,
    trigger_focus: &gpui::FocusHandle,
    oauth_canary: &str,
    first_serialized: &str,
    first_refresh_serialized: &str,
) -> Option<()> {
    use w2g_core::credentials::{CredentialKey, CredentialStore};

    click(cx, "google-photos-signin")?;
    submit_google_token(pane, cx, oauth_canary)?;
    assert!(cx.debug_bounds("google-auth-mismatch-warning").is_some());
    assert!(cx.debug_bounds("google-auth-confirm").is_none());
    let mismatch_tree = tree(cx)?;
    assert!(mismatch_tree.contains("first@example.com"));
    assert!(mismatch_tree.contains("shared GP_AUTH_DATA"));
    click(cx, "google-auth-cancel")?;
    assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
    assert_eq!(
        store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
        Some(first_serialized)
    );
    assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

    // Escape dismissal wipes typed token and restores trigger focus.
    click(cx, "google-photos-signin")?;
    click(cx, "google-auth-token-input")?;
    cx.simulate_input(oauth_canary);
    redraw(cx);
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
    assert!(pane.read_with(cx, |pane, _| pane.google_signin.is_none()));
    assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

    // 6. Proven same-account refresh updates the saved credential cleanly.
    click(cx, "google-photos-signin")?;
    submit_google_token(pane, cx, oauth_canary)?;
    assert!(cx.debug_bounds("google-auth-mismatch-warning").is_none());
    click(cx, "google-auth-confirm")?;
    assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
    assert_eq!(
        store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
        Some(first_refresh_serialized)
    );
    Some(())
}

#[cfg(windows)]
#[gpui::test]
fn google_photos_embedded_signin_discards_stale_connection_after_concurrent_changes(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        check_google_photos_embedded_signin_stale(cx),
        Some(()),
        "concurrent Clear or Replace must prevent a pending Connect Google Photos dialog from overwriting credentials"
    );
}

#[cfg(windows)]
fn check_google_photos_embedded_signin_stale(cx: &mut TestAppContext) -> Option<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use w2g_core::credentials::{CredentialKey, CredentialStore, save_credential_to};
    use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;

    const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticStaleUiToken12345";
    let old_cred = google_test_driver::sample_gp_cred("old@example.com", "aas_et/old");
    let manual_cred = google_test_driver::sample_gp_cred("old@example.com", "aas_et/manual_new");
    let embedded_cred =
        google_test_driver::sample_gp_cred("old@example.com", "aas_et/embedded_new");
    let verified = VerifiedGooglePhotosAuth::from_verified_credential(&embedded_cred).ok()?;

    let store = Arc::new(MemoryCredentialStore::default());
    save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &old_cred).ok()?;

    let driver: Arc<dyn GoogleAuthDriver> = Arc::new(google_test_driver::StubGoogleDriver {
        steps: Mutex::new(VecDeque::from([
            google_test_driver::StepBehavior::VerifyAfterClear {
                verified: verified.clone(),
                store: Arc::clone(&store),
            },
            google_test_driver::StepBehavior::VerifyAfterReplace {
                verified,
                store: Arc::clone(&store),
                replacement: manual_cred.clone(),
            },
        ])),
        seen_tokens: Mutex::new(Vec::new()),
    });
    let (pane, cx, _temp) = mount_google_settings_pane(cx, Arc::clone(&store), driver)?;

    // Attempt 0: Cleared while verifying -> Confirm rejects stale save, keyring stays empty.
    click(cx, "google-photos-signin")?;
    submit_google_token(&pane, cx, OAUTH_TOKEN)?;
    click(cx, "google-auth-confirm")?;
    assert!(cx.debug_bounds("google-auth-error").is_some());
    assert!(tree(cx)?.contains("discarded"));
    assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", false)?;
    assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);

    // Attempt 1: Replaced while verifying -> Confirm rejects stale save, manual credential preserved.
    save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &old_cred).ok()?;
    submit_google_token(&pane, cx, OAUTH_TOKEN)?;
    click(cx, "google-auth-confirm")?;
    assert!(cx.debug_bounds("google-auth-error").is_some());
    assert!(tree(cx)?.contains("discarded"));
    assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", false)?;
    assert_eq!(
        store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
        Some(manual_cred.as_str())
    );
    Some(())
}

#[cfg(windows)]
#[gpui::test]
fn google_photos_embedded_signin_blocks_cross_home_switch_and_clear_then_connect(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        check_google_photos_shared_store_two_homes_block(cx),
        Some(()),
        "clean secondary home sharing the OS keyring must block direct switch and Clear-then-Connect"
    );
}

#[cfg(windows)]
fn check_google_photos_shared_store_two_homes_block(cx: &mut TestAppContext) -> Option<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use w2g_core::credentials::{
        CredentialKey, CredentialStore, delete_credential_from, save_credential_to,
    };
    use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;

    const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticPopulatedLibToken1";
    let alice = VerifiedGooglePhotosAuth::from_verified_credential(
        &google_test_driver::sample_gp_cred("alice@example.com", "aas_et/alice"),
    )
    .ok()?;
    let bob = VerifiedGooglePhotosAuth::from_verified_credential(
        &google_test_driver::sample_gp_cred("bob@example.com", "aas_et/bob"),
    )
    .ok()?;

    // Home A is populated with Alice's Google Photos destination in the shared store.
    let home_a = tempfile::tempdir().ok()?;
    let db_a = w2g_db::SyncDatabase::open(home_a.path().join("state.sqlite3")).ok()?;
    db_a.albums.set_album_id("Bound", "ga-bound-1").ok()?;
    db_a.close();

    let store = Arc::new(MemoryCredentialStore::default());
    save_credential_to(
        store.as_ref(),
        CredentialKey::GpAuthData,
        alice.serialized(),
    )
    .ok()?;
    let driver: Arc<dyn GoogleAuthDriver> = Arc::new(google_test_driver::StubGoogleDriver {
        steps: Mutex::new(VecDeque::from([
            google_test_driver::StepBehavior::Verify(bob.clone()),
            google_test_driver::StepBehavior::Verify(bob),
        ])),
        seen_tokens: Mutex::new(Vec::new()),
    });
    // Studio mounts on a completely clean secondary Home B sharing the same OS keyring.
    let (pane, cx, _home_b) = mount_google_settings_pane(cx, Arc::clone(&store), driver)?;

    // 1. Direct switch to Bob from clean Home B is blocked (Alert shown, no Confirm button).
    click(cx, "google-photos-signin")?;
    submit_google_token(&pane, cx, OAUTH_TOKEN)?;
    assert!(cx.debug_bounds("google-auth-mismatch-warning").is_some());
    assert!(cx.debug_bounds("google-auth-confirm").is_none());
    assert!(tree(cx)?.contains("shared GP_AUTH_DATA"));
    click(cx, "google-auth-cancel")?;
    assert_eq!(
        store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
        Some(alice.serialized())
    );

    // 2. Clear-then-Connect from clean Home B is also blocked (keyring revision > 0).
    delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).ok()?;
    click(cx, "google-photos-signin")?;
    submit_google_token(&pane, cx, OAUTH_TOKEN)?;
    assert!(cx.debug_bounds("google-auth-mismatch-warning").is_some());
    assert!(cx.debug_bounds("google-auth-confirm").is_none());
    assert!(tree(cx)?.contains("previously cleared"));
    click(cx, "google-auth-cancel")?;
    assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);
    Some(())
}

#[cfg(windows)]
#[gpui::test]
fn google_photos_embedded_signin_saving_cannot_be_dismissed_and_shows_outcome(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        check_google_photos_saving_non_dismissible(cx),
        Some(()),
        "once keyring write starts, Saving cannot be dismissed by Escape and reports the committed result"
    );
}

#[cfg(windows)]
fn check_google_photos_saving_non_dismissible(cx: &mut TestAppContext) -> Option<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use w2g_core::credentials::{CredentialKey, CredentialStore, save_credential_to};
    use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;

    const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticBlockingSaveTok12";
    let verified = VerifiedGooglePhotosAuth::from_verified_credential(
        &google_test_driver::sample_gp_cred("commit@example.com", "aas_et/commit_tok"),
    )
    .ok()?;
    let refreshed = VerifiedGooglePhotosAuth::from_verified_credential(
        &google_test_driver::sample_gp_cred("commit@example.com", "aas_et/commit_tok_2"),
    )
    .ok()?;

    let store = Arc::new(MemoryCredentialStore::default());
    let driver: Arc<dyn GoogleAuthDriver> = Arc::new(google_test_driver::StubGoogleDriver {
        steps: Mutex::new(VecDeque::from([
            google_test_driver::StepBehavior::Verify(verified),
            google_test_driver::StepBehavior::Verify(refreshed.clone()),
        ])),
        seen_tokens: Mutex::new(Vec::new()),
    });
    let (pane, cx, _temp) = mount_google_settings_pane(cx, Arc::clone(&store), driver)?;
    let trigger_focus = pane.read_with(cx, |pane, _| pane.google_trigger_focus.clone());

    // 1. Start a blocked save, verify Saving cannot be dismissed by Escape, then trigger
    //    a concurrent keyring change so the save fails and restores dismissible Input error UI.
    let (release_err_tx, err_gate) = async_channel::bounded::<()>(1);
    pane.update(cx, |pane, _| {
        pane.google_save_gate = Some(err_gate);
    });
    click(cx, "google-photos-signin")?;
    submit_google_token(&pane, cx, OAUTH_TOKEN)?;
    click(cx, "google-auth-confirm")?;

    assert!(cx.debug_bounds("google-auth-saving-frame").is_some());
    assert!(cx.debug_bounds("google-auth-saving").is_some());
    assert!(cx.debug_bounds("google-auth-cancel").is_none());
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-saving-frame").is_some());

    // Concurrent external credential update causes Saving -> Input error recovery.
    let competing = google_test_driver::sample_gp_cred("commit@example.com", "aas_et/manual_mid");
    save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &competing).ok()?;
    release_err_tx.send_blocking(()).ok()?;
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-saving-frame").is_none());
    assert!(cx.debug_bounds("google-auth-dialog-body").is_some());
    assert!(tree(cx)?.contains("discarded"));
    // After exiting Saving on error, Escape must dismiss cleanly without locking controls.
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
    assert!(pane.read_with(cx, |pane, _| pane.google_signin.is_none()));

    // 2. Run a normal locked Saving pass (same-account refresh) and verify commit.
    let (release_ok_tx, ok_gate) = async_channel::bounded::<()>(1);
    pane.update(cx, |pane, _| {
        pane.google_save_gate = Some(ok_gate);
    });
    click(cx, "google-photos-signin")?;
    submit_google_token(&pane, cx, OAUTH_TOKEN)?;
    click(cx, "google-auth-confirm")?;
    assert!(cx.debug_bounds("google-auth-saving-frame").is_some());
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-saving-frame").is_some());

    release_ok_tx.send_blocking(()).ok()?;
    redraw(cx);
    assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
    assert_eq!(
        store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
        Some(refreshed.serialized())
    );
    assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", true)?;
    assert!(cx.update(|window, _| trigger_focus.is_focused(window)));
    Some(())
}
