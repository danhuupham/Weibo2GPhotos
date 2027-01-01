//! Durable, per-database high-water marks for anchored scheduled occurrences.
//! A claim is consumed before dispatch, not on success: a crash may skip a slot
//! but must not launch it again. The lane lock remains responsible for jobs.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};
use w2g_core::paths::write_json_atomic;
use w2g_platform::desktop_config::MAX_INTERVAL_HOURS;
use w2g_platform::lock::ProcessLock;

#[derive(Debug, Clone, Copy)]
pub(super) enum ClaimKind {
    Sync,
    Cleanup,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    anchor: i64,
    hours: u32,
    slot: i64,
}

impl Claim {
    fn valid(&self) -> bool {
        (1..=MAX_INTERVAL_HOURS).contains(&self.hours)
            && Timestamp::from_second(self.anchor).is_ok()
            && Timestamp::from_second(self.slot).is_ok()
            && self.anchor % 60 == 0
            && self.slot >= self.anchor
            && (self.slot - self.anchor) % (i64::from(self.hours) * 3600) == 0
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    sync: Option<Claim>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    cleanup: Option<Claim>,
}

/// Return true only after durably recording an occurrence not previously
/// consumed. Rule edits cannot lower the same kind's high-water mark.
pub(super) fn claim(
    path: &Path,
    kind: ClaimKind,
    start: &str,
    hours: u32,
    slot: Timestamp,
) -> Result<bool, io::Error> {
    let next = Claim {
        anchor: start
            .parse::<Timestamp>()
            .map_err(io::Error::other)?
            .as_second(),
        hours,
        slot: slot.as_second(),
    };
    if !next.valid() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid occurrence claim",
        ));
    }

    let lock_path = path.with_extension("json.lock");
    regular_or_missing(&lock_path)?;
    let mut lock = ProcessLock::for_resource(lock_path, "schedule claims");
    lock.acquire().map_err(io::Error::other)?;
    let mut claims = if regular_or_missing(path)? {
        serde_json::from_slice::<Claims>(&fs::read(path)?)?
    } else {
        Claims::default()
    };
    if claims.sync.as_ref().is_some_and(|claim| !claim.valid())
        || claims.cleanup.as_ref().is_some_and(|claim| !claim.valid())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid saved occurrence claim",
        ));
    }
    let entry = match kind {
        ClaimKind::Sync => &mut claims.sync,
        ClaimKind::Cleanup => &mut claims.cleanup,
    };
    if entry.as_ref().is_some_and(|old| old.slot >= next.slot) {
        return Ok(false);
    }
    *entry = Some(next);
    write_json_atomic(path, &claims)?;
    Ok(true)
}

/// Reject links and special files rather than blocking on or trusting them.
fn regular_or_missing(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "claim path is not a regular file",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
