//! Offline backend timings, not window-rendering or OS cold-cache measurements.
use std::{
    error::Error,
    io::{self, Write as _},
    sync::Arc,
    time::Instant,
};

use clap::Parser;
use jiff::Timestamp;
use w2g_core::net::sina_cdn::CdnError;
use w2g_db::{
    demo::{self, Scenario},
    queries::{
        PhotoFilterParams,
        PhotoSortOrder::{Newest, Oldest, Score, Uploads},
    },
};
use weibo2gphotos::desktop::dashboard_cache::{CdnFetcher, DashboardState};

#[derive(Parser)]
#[command(about = "Measure Studio database and application-cache reads on a new offline fixture")]
struct Args {
    /// Generate 100 albums and two million photos instead of the normal 500-photo fixture.
    #[arg(long)]
    large: bool,
    /// Use an identical fixture timestamp when comparing revisions. Defaults to now.
    #[arg(long)]
    anchor: Option<Timestamp>,
}

struct NoNetwork;
impl CdnFetcher for NoNetwork {
    fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, CdnError> {
        Err(CdnError::Fetch(
            "Network disabled in the query benchmark".into(),
        ))
    }
}

fn timed<T, E>(label: &str, operation: impl FnOnce() -> Result<T, E>) -> Result<T, Box<dyn Error>>
where
    E: Error + 'static,
{
    let start = Instant::now();
    let result = operation()?;
    let elapsed = start.elapsed();
    writeln!(
        io::stdout().lock(),
        "{label}\t{:.3}",
        elapsed.as_secs_f64() * 1000.
    )?;
    Ok(result)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let scenario = if args.large {
        Scenario::Large
    } else {
        Scenario::Normal
    };
    let anchor = args.anchor.unwrap_or_else(Timestamp::now);
    let (albums, per_album) = scenario.dimensions();
    let total = i64::from(albums) * i64::from(per_album);
    let home = tempfile::Builder::new()
        .prefix("studio-query-bench-")
        .tempdir()?;
    let path = home.path().join("demo.sqlite3");
    writeln!(
        io::stdout().lock(),
        "scenario={scenario:?} photos={total} anchor={anchor}\noperation\tms"
    )?;
    timed("fixture.create", || demo::create(&path, scenario, anchor))?;
    let state = DashboardState::new(path, Arc::new(NoNetwork));
    for (label, days, hours) in [
        ("overview.first", 3, None),
        ("overview.same_range", 3, None),
        ("overview.switch_12h", 3, Some(12)),
        ("overview.switch_72d", 72, None),
    ] {
        let overview = timed(label, || state.overview_blocking(days, hours, false))?;
        if overview.summary.photos_total != total {
            return Err("Unexpected fixture total".into());
        }
    }
    timed("albums.first", || state.albums_blocking(false))?;
    timed("albums.cached", || state.albums_blocking(false))?;
    let per_page = 21;
    let deep = (total * 9 / 10 / per_page).max(1);
    for (label, page, order, status, note) in [
        ("photos.first", 1, Newest, None, None),
        ("photos.cached", 1, Newest, None, None),
        ("photos.deep_jump", deep, Newest, None, None),
        ("photos.deep_next", deep + 1, Newest, None, None),
        ("photos.failed", 1, Newest, Some("failed"), None),
        ("photos.oldest", 1, Oldest, None, None),
        ("photos.score", 1, Score, None, None),
        ("photos.uploads", 1, Uploads, None, None),
        ("notes.any_first", 1, Newest, None, Some("note:")),
        ("notes.any_next", 2, Newest, None, Some("note:")),
        ("notes.archive", 1, Newest, None, Some("archive")),
        ("notes.missing", 1, Newest, None, Some("no such note")),
    ] {
        let result = timed(label, || {
            state.photos_blocking(&PhotoFilterParams {
                page,
                per_page,
                order,
                status,
                q: note,
                ..Default::default()
            })
        })?;
        writeln!(
            io::stdout().lock(),
            "  matches={} shown={}",
            result.total,
            result.items.len()
        )?;
    }
    Ok(())
}
