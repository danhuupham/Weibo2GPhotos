use super::controls::{can_force, can_start, stop_request};
use super::metrics::{backlog_eta, daily_rate, storage_size, upload_tick_count};
use super::overview::overview_due;
use super::*;
use w2g_desktop::types::{ActiveJobDto, JobKind};
use w2g_desktop::types::{AuthStatusDto, JobProgressDto, LiveWatchStatusDto, ScheduleDto};
use w2g_studio_core::input::number;

#[test]
fn library_figures_keep_grouping_and_scale_to_terabytes() {
    assert_eq!(backlog_eta(0.0001), "ETA 1 min");
    assert_eq!(backlog_eta(0.5), "ETA 12.0 h");
    assert_eq!(backlog_eta(1.5), "ETA 1.5 d");
    assert_eq!(number(2_734_501), "2,734,501");
    assert_eq!(storage_size(17_900_000), "17.9 MB");
    assert_eq!(storage_size(4_530_000_000), "4.53 GB");
    assert_eq!(storage_size(6_120_000_000_000), "6.12 TB");
}

#[test]
fn daily_throughput_groups_after_rounding_to_tenths() {
    assert_eq!(daily_rate(0.), "0.0");
    assert_eq!(daily_rate(999.97), "1,000.0");
    assert_eq!(daily_rate(1_977.9), "1,977.9");
}

#[test]
fn overview_reloads_when_idle_but_not_during_a_job() {
    assert!(overview_due(true, true, false));
    assert!(overview_due(true, false, true));
    assert!(overview_due(false, true, true));
    assert!(!overview_due(false, true, false));
    assert!(!overview_due(false, false, true));
}

#[test]
fn stop_keeps_job_identity_and_is_graceful_by_default() {
    let request = stop_request(42, false);
    assert_eq!((request.force, request.job_id), (false, Some(42)));
    let confirmed = stop_request(42, true);
    assert_eq!((confirmed.force, confirmed.job_id), (true, Some(42)));
}

fn fixture_app() -> AppStateDto {
    AppStateDto {
        active_jobs: Vec::new(),
        active_job: None,
        maintenance_job: None,
        last_outcome: None,
        external_lock_holder: None,
        db_exists: false,
        db_path: String::new(),
        config_path: String::new(),
        config_error: None,
        auth: AuthStatusDto::default(),
        schedule: ScheduleDto::default(),
        live_watch: LiveWatchStatusDto::default(),
        album_count: 0,
        rev: 0,
        db_version: String::new(),
    }
}

#[test]
fn copied_diagnostics_omit_provider_text_and_do_not_repeat_a_maintenance_job() {
    use w2g_studio_core::diagnostics::diagnostics;
    let mut app = fixture_app();
    let private = "private-fixture";
    app.db_path = private.to_owned();
    app.auth.gp_auth_detail = private.to_owned();
    let job = ActiveJobDto {
        id: 777,
        kind: JobKind::Vacuum,
        scope: None,
        started_at: private.to_owned(),
        stop_requested: true,
        dry_run: false,
        progress: JobProgressDto {
            album: Some(private.to_owned()),
            uid: Some(private.to_owned()),
            message: private.to_owned(),
            photos_failed: 3,
            ..JobProgressDto::default()
        },
    };
    app.active_job = Some(job.clone());
    app.maintenance_job = Some(job);
    app.last_outcome = Some(w2g_desktop::types::LastJobOutcomeDto {
        id: 778,
        kind: JobKind::Sync,
        ok: true,
        interrupted: false,
        details: None,
        scope: None,
        started_at: String::new(),
        finished_at: String::new(),
        local_summary: None,
        summary: format!("Synced: 2 uploaded, 3 matched, 1 failed {private}"),
        error: None,
    });
    let report = diagnostics(&app);
    assert!(report.contains("outcome=completed") && report.contains("job-level error=false"));
    assert!(!report.contains("success=") && !report.contains("uploaded"));
    assert_eq!(report.matches("Vacuum").count(), 1);
    assert!(report.contains("stopping=true") && !report.contains("failed=3"));
    assert!(!report.contains(private) && !report.contains("777"));

    let last = app.last_outcome.as_mut().unwrap();
    last.ok = false;
    last.interrupted = true;
    let stopped = diagnostics(&app);
    assert!(stopped.contains("job-level error=false") && stopped.contains("outcome=cancelled"));
    assert!(!stopped.contains(private));
}

#[test]
fn stop_confirmation_does_not_follow_a_replaced_or_maintenance_job() {
    let mut app = fixture_app();
    let mut job = ActiveJobDto {
        id: 42,
        kind: JobKind::Sync,
        scope: None,
        started_at: String::new(),
        stop_requested: false,
        dry_run: false,
        progress: JobProgressDto::default(),
    };
    assert!(can_start(&app));
    app.active_job = Some(job.clone());
    assert!(!can_start(&app));
    assert!(!can_force(&app, 42));
    job.stop_requested = true;
    app.active_job = Some(job.clone());
    assert!(can_force(&app, 42));
    job.id = 43;
    app.active_job = Some(job.clone());
    assert!(!can_force(&app, 42));
    job.kind = JobKind::Vacuum;
    app.active_job = None;
    app.maintenance_job = Some(job);
    assert!(!can_force(&app, 43));
    assert!(!can_start(&app));
}

#[test]
fn upload_tick_count_keeps_integer_steps_for_small_peaks() {
    assert_eq!(upload_tick_count(1), 2);
    assert_eq!(upload_tick_count(2), 3);
    assert_eq!(upload_tick_count(4), 5);
    assert_eq!(upload_tick_count(9), 6);
    assert_eq!(upload_tick_count(10), 6);
    assert_eq!(upload_tick_count(50), 5);
}

#[test]
fn time_ranges_keep_their_existing_meaning() {
    assert_eq!(RANGES[0], ("12H", 1, Some(12)));
    assert_eq!(RANGES[2], ("3D", 3, None));
    assert_eq!(RANGES[6], ("72D", 72, None));
    for (label, days, hours) in RANGES {
        let (keys, _, step_minutes) = w2g_db::uploads_axis(days, hours);
        assert_eq!(keys.len(), 24, "{label} must fill the 24-slot chart");
        let step_secs = step_minutes * 60;
        assert!(step_secs > 0);
        assert!(
            86_400 % step_secs == 0 || step_secs % 86_400 == 0,
            "{label} step must align to day boundaries",
        );
    }
}
