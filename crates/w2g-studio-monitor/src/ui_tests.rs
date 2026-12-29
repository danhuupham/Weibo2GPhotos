//! GPUI UI tests for `w2g-studio-monitor`.

mod album_status;
mod dashboard;

pub(crate) fn tick(cx: &mut gpui::VisualTestContext, millis: u64) -> usize {
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(millis));
    let callbacks = cx.update(|window, app| window.simulate_next_frame(app));
    cx.run_until_parked();
    callbacks
}

pub(crate) fn runtime(home: &std::path::Path) -> w2g_desktop::runtime::DesktopRuntime {
    use std::sync::Arc;
    w2g_desktop::runtime::DesktopRuntime::with_credential_store(
        home.to_owned(),
        home.join("config.toml"),
        home.join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    )
}
