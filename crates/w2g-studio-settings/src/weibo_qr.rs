//! Weibo QR sign-in modal state, image decoding, and driver seam for Studio Settings.

use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, ClickEvent, Div, ObjectFit, RenderImage, Window, div, img, prelude::*, px};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable,
    button::Button,
    dialog::{Dialog, DialogEntrance, DialogFooter, DialogId},
    h_flex,
    spinner::Spinner,
    v_flex,
};
use image::{DynamicImage, Frame, ImageDecoder, ImageReader, Limits};
use w2g_core::credentials::CredentialBaseline;
use w2g_core::shutdown::StopEvent;
use w2g_weibo::models::WeiboError;
use w2g_weibo::qr_login::{DEFAULT_QR_POLL_INTERVAL, QrLoginResult, QrPollOutcome, WeiboQrSession};

use w2g_studio_core::icons;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, HoverIconExt as _};

const QR_MAX_EDGE: u32 = 512;
const QR_DISPLAY_SIZE: f32 = 180.;
const QR_FRAME_SIZE: f32 = 204.;

/// Keep provider messages intact and localize the Studio decode message only when drawn.
#[derive(Clone)]
pub(super) enum QrFailure {
    Decode(String),
    Detail(String),
}

impl QrFailure {
    fn display(&self) -> String {
        match self {
            Self::Decode(cause) => message("Could not decode Weibo QR image: {}", &[cause]),
            Self::Detail(detail) => detail.clone(),
        }
    }
}

/// Active visual phase of the Weibo QR sign-in modal.
#[derive(Clone)]
pub(super) enum QrDialogPhase {
    Loading,
    Waiting(Arc<RenderImage>),
    Scanned(Arc<RenderImage>),
    Saving,
    Expired,
    Failed(QrFailure),
}

/// Active QR sign-in session abstraction so UI integration tests can drive every state offline.
pub(super) trait QrSessionHandle: Send {
    fn qr_image_bytes(&self) -> &[u8];
    fn poll(&self, stop_event: &StopEvent) -> Result<QrPollOutcome, WeiboError>;
}

impl QrSessionHandle for WeiboQrSession {
    fn qr_image_bytes(&self) -> &[u8] {
        Self::qr_image_bytes(self)
    }

    fn poll(&self, stop_event: &StopEvent) -> Result<QrPollOutcome, WeiboError> {
        Self::poll(self, Some(stop_event))
    }
}

/// Factory for starting a Weibo QR sign-in session (production live client or test stub).
pub(super) trait QrSignInDriver: Send + Sync {
    fn start(&self, stop_event: &StopEvent) -> Result<Box<dyn QrSessionHandle>, WeiboError>;

    fn poll_interval(&self) -> Duration {
        DEFAULT_QR_POLL_INTERVAL
    }
}

pub(super) struct LiveWeiboQrDriver;

impl QrSignInDriver for LiveWeiboQrDriver {
    fn start(&self, stop_event: &StopEvent) -> Result<Box<dyn QrSessionHandle>, WeiboError> {
        let session = WeiboQrSession::start(Some(stop_event))?;
        Ok(Box::new(session))
    }
}

/// Retained state for an open Weibo QR sign-in dialog owned by `SettingsPane`.
pub(super) struct QrSignInFlow {
    pub(super) dialog_id: DialogId,
    pub(super) generation: u64,
    pub(super) phase: QrDialogPhase,
    pub(super) stop_event: StopEvent,
    pub(super) _task: gpui::Task<()>,
}

impl Drop for QrSignInFlow {
    fn drop(&mut self) {
        self.stop_event.set();
    }
}

/// Decode bounded Weibo QR PNG/JPEG/WebP bytes into a GPUI `RenderImage` (BGRA pixel order).
fn decode_qr_image(bytes: &[u8]) -> image::ImageResult<Arc<RenderImage>> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder()?;
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    if image.width() > QR_MAX_EDGE || image.height() > QR_MAX_EDGE {
        image = image.resize(
            QR_MAX_EDGE,
            QR_MAX_EDGE,
            image::imageops::FilterType::Nearest,
        );
    }
    let mut bgra = image.into_rgba8();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([Frame::new(bgra)])))
}

/// Events emitted from background QR polling back onto the GPUI UI task.
pub(super) enum QrStepUpdate {
    Waiting(Arc<RenderImage>),
    Scanned(Arc<RenderImage>),
    Expired,
    Confirmed(QrLoginResult, CredentialBaseline),
    Failed(QrFailure),
    Aborted,
}

/// Run the blocking QR session startup and poll loop on a background executor thread.
pub(super) fn run_qr_signin_worker(
    driver: &dyn QrSignInDriver,
    stop: &StopEvent,
    baseline: CredentialBaseline,
    tx: &async_channel::Sender<QrStepUpdate>,
) {
    let session = match driver.start(stop) {
        Ok(session) => session,
        Err(err) if err.is_aborted() => {
            let _ = tx.send_blocking(QrStepUpdate::Aborted);
            return;
        }
        Err(err) => {
            let _ = tx.send_blocking(QrStepUpdate::Failed(QrFailure::Detail(err.to_string())));
            return;
        }
    };
    let qr_image = match decode_qr_image(session.qr_image_bytes()) {
        Ok(img) => img,
        Err(err) => {
            let _ = tx.send_blocking(QrStepUpdate::Failed(QrFailure::Decode(err.to_string())));
            return;
        }
    };
    if tx
        .send_blocking(QrStepUpdate::Waiting(Arc::clone(&qr_image)))
        .is_err()
    {
        return;
    }

    let poll_interval = driver.poll_interval();
    let mut scanned_sent = false;
    loop {
        if stop.is_set() {
            let _ = tx.send_blocking(QrStepUpdate::Aborted);
            return;
        }
        match session.poll(stop) {
            Ok(QrPollOutcome::Waiting) => {}
            Ok(QrPollOutcome::Scanned) => {
                if !scanned_sent {
                    if tx
                        .send_blocking(QrStepUpdate::Scanned(Arc::clone(&qr_image)))
                        .is_err()
                    {
                        return;
                    }
                    scanned_sent = true;
                }
            }
            Ok(QrPollOutcome::Expired) => {
                let _ = tx.send_blocking(QrStepUpdate::Expired);
                return;
            }
            Ok(QrPollOutcome::Confirmed(result)) => {
                if stop.is_set() {
                    let _ = tx.send_blocking(QrStepUpdate::Aborted);
                } else {
                    let _ = tx.send_blocking(QrStepUpdate::Confirmed(result, baseline));
                }
                return;
            }
            Err(err) if err.is_aborted() => {
                let _ = tx.send_blocking(QrStepUpdate::Aborted);
                return;
            }
            Err(err) => {
                let _ = tx.send_blocking(QrStepUpdate::Failed(QrFailure::Detail(err.to_string())));
                return;
            }
        }
        if stop.wait_timeout(poll_interval) {
            let _ = tx.send_blocking(QrStepUpdate::Aborted);
            return;
        }
    }
}

/// Click/close callback signature for the Weibo QR sign-in modal.
pub(super) type DialogAction = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Render the Weibo QR sign-in modal for the active [`QrDialogPhase`].
pub(super) fn render_qr_dialog(
    dialog: Dialog,
    phase: &QrDialogPhase,
    generation: Option<u64>,
    on_refresh: DialogAction,
    on_cancel: DialogAction,
    on_close: DialogAction,
    window: &mut Window,
    cx: &mut App,
) -> Dialog {
    let _palette = w2g_studio_core::theme::paint_scope(cx);
    let polling = generation.is_some()
        && matches!(phase, QrDialogPhase::Waiting(_) | QrDialogPhase::Scanned(_));
    let busy = matches!(phase, QrDialogPhase::Loading | QrDialogPhase::Saving);
    let refresh_label = match phase {
        QrDialogPhase::Failed(_) => tr("Try Again"),
        _ => tr("Refresh QR"),
    };

    let (key, status_text, status_color) = match phase {
        QrDialogPhase::Loading => (
            "weibo-qr-loading",
            tr("Requesting Weibo QR code…").to_owned(),
            cx.theme().muted_foreground,
        ),
        QrDialogPhase::Waiting(_) => (
            "weibo-qr-waiting",
            tr("Open the Weibo mobile app and scan this QR code to sign in.").to_owned(),
            cx.theme().muted_foreground,
        ),
        QrDialogPhase::Scanned(_) => (
            "weibo-qr-scanned",
            tr("Scanned. Confirm sign-in on your phone.").to_owned(),
            cx.theme().success,
        ),
        QrDialogPhase::Saving => (
            "weibo-qr-saving",
            tr("Saving Weibo session…").to_owned(),
            cx.theme().muted_foreground,
        ),
        QrDialogPhase::Expired => (
            "weibo-qr-expired",
            tr("QR code expired. Select Refresh QR for a new code.").to_owned(),
            cx.theme().warning,
        ),
        QrDialogPhase::Failed(err) => ("weibo-qr-error", err.display(), cx.theme().danger),
    };

    let frame = render_qr_frame(phase, cx);
    let body = v_flex()
        .id("weibo-qr-dialog-body")
        .debug_selector(|| "weibo-qr-dialog-body".to_owned())
        .items_center()
        .gap_3()
        .py_2()
        .child(frame)
        .child(
            h_flex()
                .gap_2()
                .justify_center()
                .id("weibo-qr-status")
                .debug_selector(|| "weibo-qr-status".to_owned())
                .role(gpui::Role::Status)
                .aria_label(status_text.clone())
                .w_full()
                .text_center()
                .text_sm()
                .text_color(status_color)
                .whitespace_normal()
                .when(polling, |row| {
                    row.child(motion::live_pulse_dot(
                        "weibo-qr-pulse",
                        true,
                        cx.theme().primary,
                        cx,
                    ))
                })
                .child(div().min_w_0().child(status_text)),
        );

    let refresh_btn = Button::new("weibo-qr-refresh")
        .debug_selector(|| "weibo-qr-refresh".to_owned())
        .label(refresh_label)
        .disabled(busy)
        .on_click(move |event, window, cx| on_refresh(event, window, cx))
        .hover_icon(icons::REFRESH);

    let cancel_btn = Button::new("weibo-qr-cancel")
        .debug_selector(|| "weibo-qr-cancel".to_owned())
        .label(tr("Cancel"))
        .on_click(move |event, window, cx| on_cancel(event, window, cx));

    dialog
        .entrance(DialogEntrance::FadeSlide)
        .title(tr("Sign in to Weibo"))
        .centered()
        .w(px(380.))
        .keyboard(true)
        .overlay_closable(true)
        .close_button(true)
        .on_ok(|_, _, _| false)
        .on_close(move |event, window, cx| on_close(event, window, cx))
        .child(crate::view::signin_body(key, generation, body, window, cx))
        .footer(
            DialogFooter::new().child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(cancel_btn)
                    .child(refresh_btn),
            ),
        )
}

fn render_qr_frame(phase: &QrDialogPhase, cx: &App) -> gpui::Stateful<Div> {
    let border = cx.theme().border;
    let muted_bg = cx.theme().secondary;
    match phase {
        QrDialogPhase::Waiting(qr_img) | QrDialogPhase::Scanned(qr_img) => {
            // Deliberate white quiet zone: phone QR scanners require dark-on-light contrast
            // in both Light and Dark themes.
            div()
                .id("weibo-qr-image-frame")
                .debug_selector(|| "weibo-qr-image-frame".to_owned())
                .size(px(QR_FRAME_SIZE))
                .p_3()
                .flex()
                .items_center()
                .justify_center()
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(gpui::white())
                .child(
                    img(Arc::clone(qr_img))
                        .size(px(QR_DISPLAY_SIZE))
                        .object_fit(ObjectFit::Contain),
                )
        }
        QrDialogPhase::Loading | QrDialogPhase::Saving => div()
            .id("weibo-qr-loading-frame")
            .debug_selector(|| "weibo-qr-loading-frame".to_owned())
            .size(px(QR_FRAME_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(muted_bg)
            .child(Spinner::new().large()),
        QrDialogPhase::Expired => div()
            .id("weibo-qr-expired-frame")
            .debug_selector(|| "weibo-qr-expired-frame".to_owned())
            .size(px(QR_FRAME_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(muted_bg)
            .child(
                Icon::new(IconName::RefreshCw)
                    .large()
                    .text_color(cx.theme().warning),
            ),
        QrDialogPhase::Failed(_) => div()
            .id("weibo-qr-failed-frame")
            .debug_selector(|| "weibo-qr-failed-frame".to_owned())
            .size(px(QR_FRAME_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(muted_bg)
            .child(
                Icon::new(IconName::TriangleAlert)
                    .large()
                    .text_color(cx.theme().danger),
            ),
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn pending_decode_failure_uses_display_language_without_translating_its_cause(
    cx: &mut gpui::TestAppContext,
) {
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        theme,
    };

    let _guard = locale::lock_component_locale_for_test();
    let cause = match decode_qr_image(b"synthetic invalid image") {
        Err(err) => err.to_string(),
        Ok(_) => panic!("invalid image decoded"),
    };
    let failure = QrFailure::Decode(cause.clone());
    let opaque = QrFailure::Detail("Pending".to_owned());
    cx.update(|cx| {
        theme::init_kit(cx);
        for (language, label) in [
            (Language::En, "Could not decode Weibo QR image"),
            (Language::Vi, "Không thể đọc ảnh mã QR Weibo"),
        ] {
            let mut style = Style::current(cx);
            style.language = language;
            theme::update(cx, style, gpui::WindowAppearance::Dark);
            let _scope = theme::paint_scope(cx);
            assert_eq!(failure.display(), format!("{label}: {cause}"));
            assert_eq!(opaque.display(), "Pending");
        }
    });
}
