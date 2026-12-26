//! Private libtest host for native OS keyboard acceptance. No Studio binary,
//! public feature, IPC endpoint, or offline-demo mode exposes this fixture.
use std::cell::RefCell;
use std::io::{BufRead as _, Write as _};
use std::rc::Rc;
use std::sync::{Arc, mpsc::TryRecvError};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Bounds, QuitMode, WindowBounds, px, size};
use gpui_component::Root;

use super::{
    DESTINATION, FIRST, JobKind, JourneyFixture, ProcessLock, SOURCE, StudioRoot, TestResult,
    assert_uploaded, db_version_token, require, require_equal,
};
use crate::desktop::shell::window::window_options;

const TITLE: &str = "Weibo2GPhotos Studio · Synthetic first sync";
const STEPS: [&str; 6] = [
    "cancelled",
    "bound",
    "preview",
    "refused",
    "pending",
    "receipt",
];

#[test]
#[ignore = "exercised separately by the Windows and X11 native input drivers"]
fn keyboard_first_sync_on_owned_desktop() -> TestResult {
    require(
        std::env::var("W2G_NATIVE_FIRST_SYNC").as_deref() == Ok("isolated-driver"),
        "Run the isolated native first-sync driver",
    )?;
    // Only single fixed checkpoint names are accepted on a private stdin pipe.
    // The driver supplies no paths, input files, credentials, or commands.
    let (commands, reader) = async_channel::bounded(1);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if !STEPS.contains(&line.as_str()) || commands.send_blocking(line).is_err() {
                break;
            }
        }
    });
    let (changed, notifications) = async_channel::bounded(1);
    let fixture = JourneyFixture::with_notify(Arc::new(move || {
        let _already_queued_or_closed = changed.try_send(());
    }))?;
    let result = Rc::new(RefCell::new(None));
    let recorded = Rc::clone(&result);
    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .with_quit_mode(if cfg!(windows) {
            QuitMode::Explicit
        } else {
            QuitMode::LastWindowClosed
        })
        .run(move |cx| {
            StudioRoot::init_kit(cx);
            StudioRoot::load_preferences(&fixture.runtime)(cx);
            let mut options = window_options(cx, false);
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(840.)),
                cx,
            )));
            if let Some(bar) = &mut options.titlebar {
                bar.title = Some(TITLE.into());
            }
            let runtime = fixture.runtime.clone();
            let opening = cx.open_window(options, move |window, cx| {
                cx.new(|cx| StudioRoot::in_kit(runtime, true, window, cx))
            });
            cx.spawn(async move |cx| {
                let outcome: TestResult = async {
                    let window = opening.await?;
                    let studio = window
                        .update(cx, |root, _, _| StudioRoot::entity(root))?
                        .ok_or("Missing mounted Studio")?;
                    // Match the shell's real state-change notification delivery;
                    // the input driver never forces or fabricates an Activity refresh.
                    let observed = studio.clone();
                    let refresh = cx.spawn(async move |cx| {
                        while notifications.recv().await.is_ok() {
                            let _ = window.update(cx, |_, window, cx| {
                                observed.update(cx, |root, cx| root.refresh_status(window, cx));
                            });
                        }
                    });
                    let result = checkpoints(fixture, reader, window, cx).await;
                    drop(refresh);
                    // On Windows the backend defers HWND/COM cleanup to the
                    // foreground dispatcher when a GPUI window is removed.
                    // Keep its message loop running until that work completes,
                    // rather than quitting with a mounted Activity window.
                    #[cfg(windows)]
                    {
                        let closed = retire_native_window(window, cx).await;
                        result?;
                        closed
                    }
                    #[cfg(not(windows))]
                    {
                        result
                    }
                }
                .await;
                *recorded.borrow_mut() = Some(outcome);
                cx.update(|app| app.quit());
            })
            .detach();
        });
    result
        .borrow_mut()
        .take()
        .ok_or("Native fixture closed before receipt")?
}

/// Retire the owned Windows fixture while its UI event loop is still alive.
/// An invisible but live HWND is insufficient: GPUI hides before scheduling
/// drag/drop revocation and native destruction on the foreground executor.
#[cfg(windows)]
async fn retire_native_window(
    window: gpui::WindowHandle<Root>,
    cx: &mut gpui::AsyncApp,
) -> TestResult {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

    let hwnd = window.update(cx, |_, window, _| -> TestResult<HWND> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| format!("Cannot read native fixture window handle: {error}"))?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return Err("Native fixture has no Win32 window".into());
        };
        let hwnd = handle.hwnd.get() as HWND;
        let mut process_id = 0;
        // SAFETY: only query the live HWND supplied by this GPUI window.
        // Windows writes a process ID through a valid local pointer.
        let window_thread = unsafe { GetWindowThreadProcessId(hwnd, &raw mut process_id) };
        // SAFETY: queries the calling thread ID; no handle or pointer is accessed.
        let current_ui = unsafe { GetCurrentThreadId() };
        require(
            window_thread == current_ui && process_id == std::process::id(),
            "Not the fixture's own native UI thread",
        )?;
        window.remove_window();
        Ok(hwnd)
    })??;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        // SAFETY: IsWindow is a read-only validity query; the old HWND can
        // become invalid after destruction and is not dereferenced.
        if unsafe { IsWindow(hwnd) } == 0 {
            require(
                cx.update(|app| app.windows().is_empty()),
                "GPUI retained a window after native destruction",
            )?;
            let mut out = std::io::stdout().lock();
            writeln!(out, "Native fixture HWND destroyed before quitting")?;
            out.flush()?;
            return Ok(());
        }
        require(
            Instant::now() < deadline,
            "Native fixture window was not destroyed",
        )?;
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
    }
}

async fn checkpoints(
    mut fixture: JourneyFixture,
    reader: async_channel::Receiver<String>,
    window: gpui::WindowHandle<Root>,
    cx: &mut gpui::AsyncApp,
) -> TestResult {
    let db = &fixture.db;
    let remote = &fixture.remote;
    let mut lock = ProcessLock::new(fixture.home.path().join(".weibo2gphotos.lock"));
    let mut preview_version = None;
    let mut pending = None;
    for wanted in STEPS {
        let command = reader.recv().await?;
        require(command == wanted, "Unexpected fixture checkpoint")?;
        match wanted {
            "cancelled" => {
                require(
                    db.albums.album_num_for_name(FIRST)?.is_some(),
                    "Keyboard Save missing",
                )?;
                require(
                    db.albums.get_album_id(FIRST)?.is_none(),
                    "Cancel bound destination",
                )?;
                remote.assert_reads(&[]);
                remote.assert_sync_calls(&[])?;
            }
            "bound" => {
                require_equal(
                    &db.albums.get_album_id(FIRST)?.as_deref(),
                    &Some(DESTINATION),
                )?;
                remote.assert_reads(&[DESTINATION]);
                preview_version = Some(db_version_token(&db.db_path));
            }
            "preview" | "refused" => {
                if wanted == "refused" {
                    wait_for_refusal(window, cx).await?;
                }
                require_equal(&Some(db_version_token(&db.db_path)), &preview_version)?;
                remote.assert_sync_calls(&[])?;
                remote.assert_reads(&[DESTINATION]);
                remote.assert_preview_reads(&[SOURCE]);
                require(
                    db.runs.get_recent_runs(1)?.is_empty(),
                    "Unexpected sync run",
                )?;
                require(db.job_runs.recent(1)?.is_empty(), "Unexpected job record")?;
                require(
                    fixture.runtime.app_state_sync().active_jobs.is_empty(),
                    "Unexpected active job",
                )?;
                if wanted == "preview" {
                    lock.acquire()?;
                } else {
                    lock.release();
                }
            }
            "pending" => {
                wait_for_worker(&fixture, cx).await?;
                let active = fixture.runtime.app_state_sync().active_jobs;
                let [job] = active.as_slice() else {
                    return Err("Expected one held worker".into());
                };
                require_equal(&job.kind, &JobKind::Sync)?;
                require_equal(&job.scope.as_deref(), &Some(FIRST))?;
                require(
                    !job.dry_run && lock.probe(),
                    "Scoped worker must own its lock",
                )?;
                let runs = db.runs.get_recent_runs(2)?;
                require(
                    runs.len() == 1 && runs[0].completed_at.is_none(),
                    "Missing pending DB run",
                )?;
                let focus = window
                    .update(cx, |_, window, app| window.focused(app))?
                    .ok_or("Mounted Activity has no keyboard focus")?;
                pending = Some((job.id, focus));
                fixture
                    .worker
                    .release
                    .take()
                    .ok_or("Missing wall controller")?
                    .send(())?;
            }
            "receipt" => {
                require(!lock.probe(), "Settled worker retained lock")?;
                let state = fixture.runtime.app_state_sync();
                require(state.active_jobs.is_empty(), "Worker did not finish")?;
                let outcome = state.last_outcome.ok_or("Missing actual receipt")?;
                require(
                    outcome.ok && outcome.scope.as_deref() == Some(FIRST),
                    "Incorrect outcome",
                )?;
                let (job_id, focus) = pending.take().ok_or("Missing pending Activity")?;
                require_equal(&outcome.id, &job_id)?;
                require_equal(
                    &window.update(cx, |_, window, app| window.focused(app))?,
                    &Some(focus),
                )?;
                assert_uploaded(&fixture)?;
            }
            _ => return Err("Unknown native fixture checkpoint".into()),
        }
        let mut out = std::io::stdout().lock();
        writeln!(out, "W2G_FIRST_SYNC_OK:{wanted}")?;
        out.flush()?;
    }
    Ok(())
}

// Wait for the real keyboard action to settle, not a timing guess or manual refresh.
async fn wait_for_refusal(window: gpui::WindowHandle<Root>, cx: &mut gpui::AsyncApp) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let refused = window.update(cx, |root, _, app| {
            StudioRoot::entity(root)
                .and_then(|studio| studio.read(app).albums.clone())
                .is_some_and(|pane| {
                    let pane = pane.read(app);
                    !pane.sync_starting
                        && matches!(&pane.notice, Some(Err(problem))
                        if problem.text().contains("Another weibo2gphotos run is already active"))
                })
        })?;
        if refused {
            return Ok(());
        }
        require(
            Instant::now() < deadline,
            "Keyboard Sync did not report lock rejection",
        )?;
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
    }
}

async fn wait_for_worker(fixture: &JourneyFixture, cx: &gpui::AsyncApp) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match fixture.wall_pending.try_recv() {
            Ok(()) => return Ok(()),
            Err(TryRecvError::Empty) if Instant::now() < deadline => {
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            }
            Err(error) => return Err(format!("Scoped worker did not reach wall: {error}").into()),
        }
    }
}
