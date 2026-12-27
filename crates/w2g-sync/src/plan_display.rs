//! Human labels and CLI report for the run plan. Machine output retains stable policy keys.
use std::fmt::Write as _;

use crate::run_plan::{
    BindingStatus, DiscoveryForecast, PlanDecision, PlanOperation, PlanOrigin, PlanReason,
    PlanSelection, PlannedAlbum, SyncRunPlan,
};

macro_rules! labels {
    ($kind:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
        impl $kind {
            /// All English source labels, for checking the Studio translation catalogs.
            pub const LABELS: &'static [&'static str] = &[$($label),+];

            /// Human-readable label, also used as Studio's translation key.
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }
        }
    };
}

labels!(PlanSelection {
    AllConfigured => "All configured sources",
    Albums => "Selected local albums",
    Uids => "Selected Weibo UIDs",
    Scoped => "Selected sources",
    WatchWindow => "Selected Watch attempts only",
});
labels!(BindingStatus {
    BoundNeedsLiveCheck => "Saved destination; access must be checked at run time.",
    Missing => "No saved destination.",
    Ambiguous => "Conflicting destination bindings.",
});
labels!(PlanOperation {
    Discover => "Discover posts",
    ScreenPending => "Screen pending items",
    DrainBacklog => "Process existing backlog",
    Upload => "Upload items",
    Attach => "Attach to destination",
    ReconcileShardMembership => "Reconcile year-album membership",
    NewItemMetadata => "Write new-item metadata",
    RepairMetadata => "Repair existing metadata",
    TrashDisplaced => "Trash displaced duplicates",
    RecoverDedupKeys => "Recover deduplication keys",
    QueueShardRepair => "Queue year-album repair",
    ScanShardDrift => "Check year-album drift",
    RemoteMaintenance => "Other remote maintenance",
});
labels!(PlanDecision {
    Allowed => "Allowed",
    Conditional => "Conditional",
    Deferred => "Deferred",
    Blocked => "Blocked",
});
labels!(PlanReason {
    SelectedSources => "Selected sources only",
    VerifyExactDestination => "Requires a run-time check of the exact destination",
    NoBinding => "No saved destination",
    ConflictingBinding => "Conflicting destination bindings",
    DryRun => "Dry run does not write to Google Photos",
    WatchAttempts => "Selected Watch attempts only",
    DiscoveryDisabled => "No discovery in this run",
    ScopedOwnership => "Requires a later ownership check",
    PreserveMetadata => "Metadata is preserved",
    ExclusiveOwnership => "All owners must be in scope",
    TrashNotAuthorized => "Duplicate Trash not authorized",
    FullRunOnly => "Full runs only",
    SeparateMaintenance => "Separate maintenance action",
    StartupDisabled => "Startup repairs are disabled for this run",
});

impl SyncRunPlan {
    /// Describe known local state, requested actions and their limits without running them.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let origin = match self.origin {
            PlanOrigin::Cli => "CLI",
            PlanOrigin::Studio => "Studio",
            PlanOrigin::Schedule => "schedule",
            PlanOrigin::Watch => "Live Feed Watch",
        };
        let mut out = format!(
            "Read-only sync plan ({origin})\nScope: {}.\n",
            self.selection.label()
        );
        if self.dry_run {
            out.push_str("Mode: dry run. Executing it may update local discovery state, but will not write to Google Photos.\n");
        } else {
            out.push_str(
                "Mode: live sync forecast. No work has started and no remote access was checked.\n",
            );
        }
        if self.albums.is_empty() {
            out.push_str("No sources selected; nothing will run.\n");
        }
        match self.future_discovery {
            DiscoveryForecast::UnknownUntilDiscovery => {
                out.push_str("Future posts are unknown until discovery; upload counts depend on execution.\n");
                if let Some(pages) = self.max_wall_pages_per_uid {
                    let _ = writeln!(out, "Image-wall pages per account: at most {pages}");
                } else {
                    out.push_str("Image-wall pages per account: unlimited\n");
                }
            }
            DiscoveryForecast::NotRequested => {
                out.push_str("No discovery is planned.\n");
            }
        }
        if self.scoped && self.selection == PlanSelection::AllConfigured {
            out.push_str("Full-run permissions are restricted for this selection.\n");
        }
        for album in &self.albums {
            append_album(&mut out, album);
        }
        if !self.exclusions.is_empty() {
            let _ = writeln!(
                out,
                "\nExcluded source UIDs: {}",
                self.exclusions.join(", ")
            );
        }
        out
    }
}

fn append_album(out: &mut String, album: &PlannedAlbum) {
    let _ = write!(out, "\n{}", album.local_name);
    if let Some(number) = album.local_number {
        let _ = write!(out, " (local #{number})");
    }
    let _ = writeln!(out, "\n  Source UIDs: {}", album.uids.join(", "));
    let _ = writeln!(out, "  {}", album.destination.status.label());
    if let Some(id) = &album.destination.primary_id {
        let _ = writeln!(out, "  Google album ID: {id}");
    }
    for shard in &album.destination.shards {
        let _ = writeln!(
            out,
            "  Google album ID for {}–{}: {}",
            shard.start_year, shard.end_year, shard.remote_id
        );
    }
    if let Some(count) = album.pending_rows {
        let _ = writeln!(out, "  Recorded pending rows: {count}");
    } else {
        out.push_str("  Pending count unavailable.\n");
    }
    let mut groups: Vec<(bool, PlanDecision, PlanReason, Vec<&str>)> = Vec::new();
    for action in &album.actions {
        if let Some((_, _, _, names)) =
            groups.iter_mut().find(|(requested, decision, reason, _)| {
                (*requested, *decision, *reason)
                    == (action.requested, action.decision, action.reason)
            })
        {
            names.push(action.operation.label());
        } else {
            groups.push((
                action.requested,
                action.decision,
                action.reason,
                vec![action.operation.label()],
            ));
        }
    }
    for (requested, decision, reason, names) in groups {
        let label = decision.label();
        let requested = if requested { "" } else { ", not requested" };
        let _ = writeln!(
            out,
            "  {label}{requested}: {}. {}.",
            names.join("; "),
            reason.label()
        );
    }
}
