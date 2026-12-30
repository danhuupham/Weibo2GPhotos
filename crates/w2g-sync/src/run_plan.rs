//! Resolve an offline sync forecast and the effective authority for the real scheduler.
//! Local bindings are not remote permission grants. Discovery results are never forecasts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use w2g_core::config::{
    LoadSettingsArgs, Settings, SyncSourceSelection, load_sync_policy_settings,
};
use w2g_core::paths::resolve_path_from_root;
use w2g_db::ReadOnlyDb;
use w2g_db::plan_inventory::PlanInventory;

use crate::SyncError;
use crate::sync_run::SyncRunOptions;

macro_rules! policy_enum {
    ($(#[$attr:meta])* $name:ident { $($(#[$variant_attr:meta])* $variant:ident => $key:literal),+ $(,)? }) => {
        $(#[$attr])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
        pub enum $name {
            $( $(#[$variant_attr])* #[serde(rename = $key)] $variant),+
        }
        impl $name {
            /// Stable output/translation key.
            #[must_use]
            pub const fn key(self) -> &'static str {
                match self { $(Self::$variant => $key),+ }
            }
        }
    };
}

policy_enum!(#[derive(Default)] PlanOrigin { #[default] Cli => "cli", Studio => "studio", Schedule => "schedule", Watch => "watch" });
policy_enum!(PlanSelection { AllConfigured => "all_configured", Albums => "albums", Uids => "uids", Scoped => "scoped", WatchWindow => "watch_window" });
policy_enum!(DiscoveryForecast { UnknownUntilDiscovery => "unknown_until_discovery", NotRequested => "not_requested" });
policy_enum!(BindingStatus { BoundNeedsLiveCheck => "bound_needs_live_check", Missing => "missing", Ambiguous => "ambiguous" });
policy_enum!(PlanOperation {
    Discover => "discover", Upload => "upload", Attach => "attach", DrainBacklog => "drain_backlog",
    ReconcileShardMembership => "reconcile_shard_membership",
    NewItemMetadata => "new_item_metadata", RepairMetadata => "repair_metadata",
    TrashDisplaced => "trash_displaced", RecoverDedupKeys => "recover_dedup_keys",
    QueueShardRepair => "queue_shard_repair", ScreenPending => "screen_pending", ScanShardDrift => "scan_shard_drift", RemoteMaintenance => "remote_maintenance",
});
policy_enum!(PlanDecision { Allowed => "allowed", Conditional => "conditional", Deferred => "deferred", Blocked => "blocked" });
policy_enum!(PlanReason {
    SelectedSources => "selected_sources", VerifyExactDestination => "verify_exact_destination",
    NoBinding => "no_binding", ConflictingBinding => "conflicting_binding", DryRun => "dry_run",
    WatchAttempts => "watch_attempts", DiscoveryDisabled => "discovery_disabled",
    ScopedOwnership => "scoped_ownership", PreserveMetadata => "preserve_metadata",
    ExclusiveOwnership => "exclusive_ownership", TrashNotAuthorized => "trash_not_authorized",
    FullRunOnly => "full_run_only", SeparateMaintenance => "separate_maintenance", StartupDisabled => "startup_disabled",
});

/// One action's request and authorization boundary, before the provider is contacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedAction {
    pub operation: PlanOperation,
    pub requested: bool,
    pub decision: PlanDecision,
    pub reason: PlanReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedDestination {
    pub status: BindingStatus,
    pub primary_id: Option<String>,
    /// Exact saved year-shard IDs, never inferred from display titles.
    pub shards: Vec<w2g_db::plan_inventory::PlanShard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedAlbum {
    pub local_name: String,
    pub local_number: Option<u32>,
    pub uids: Vec<String>,
    pub destination: PlannedDestination,
    /// Locally pending at inspection time; not an expected number of successful uploads.
    pub pending_rows: Option<u64>,
    pub actions: Vec<PlannedAction>,
}

/// Bounded first-attempt and retry rules of a standalone Watch drain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WatchWindow {
    pub max_attempts: i32,
    pub fresh_posts: BTreeSet<String>,
}

/// Scope, destination identities and permitted side effects captured before work starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename = "sync_run_plan")]
pub struct SyncRunPlan {
    pub origin: PlanOrigin,
    pub selection: PlanSelection,
    pub future_discovery: DiscoveryForecast,
    /// Maximum wall pages per UID if discovery runs. None means no request ceiling.
    pub max_wall_pages_per_uid: Option<u64>,
    pub dry_run: bool,
    pub scoped: bool,
    pub albums: Vec<PlannedAlbum>,
    /// Configured UIDs not selected for this run.
    pub exclusions: Vec<String>,
    /// Present only for an event/retry drain, never permission for other rows.
    pub watch_windows: Option<BTreeMap<String, WatchWindow>>,
}

const fn action(
    operation: PlanOperation,
    requested: bool,
    decision: PlanDecision,
    reason: PlanReason,
) -> PlannedAction {
    PlannedAction {
        operation,
        requested,
        decision,
        reason,
    }
}

struct Policy<'a> {
    settings: &'a Settings,
    options: &'a SyncRunOptions,
    scoped: bool,
}

impl Policy<'_> {
    fn actions(&self, dest: BindingStatus) -> Vec<PlannedAction> {
        use PlanDecision::{Allowed, Blocked, Conditional, Deferred};
        use PlanOperation::{
            Attach, Discover, DrainBacklog, NewItemMetadata, QueueShardRepair,
            ReconcileShardMembership, RecoverDedupKeys, RemoteMaintenance, RepairMetadata,
            ScanShardDrift, ScreenPending, TrashDisplaced, Upload,
        };
        use PlanReason::{
            ConflictingBinding, DiscoveryDisabled, DryRun, ExclusiveOwnership, FullRunOnly,
            NoBinding, PreserveMetadata, ScopedOwnership, SelectedSources, SeparateMaintenance,
            StartupDisabled, TrashNotAuthorized, VerifyExactDestination, WatchAttempts,
        };
        let dest_reason = match dest {
            BindingStatus::BoundNeedsLiveCheck => None,
            BindingStatus::Missing => Some(NoBinding),
            BindingStatus::Ambiguous => Some(ConflictingBinding),
        };
        [
            Discover,
            ScreenPending,
            DrainBacklog,
            Upload,
            Attach,
            ReconcileShardMembership,
            NewItemMetadata,
            RepairMetadata,
            TrashDisplaced,
            RecoverDedupKeys,
            QueueShardRepair,
            ScanShardDrift,
            RemoteMaintenance,
        ]
        .into_iter()
        .map(|op| {
            let (decision, reason) = match op {
                RemoteMaintenance => (Blocked, SeparateMaintenance),
                ScreenPending if self.settings.dry_run => (Conditional, SelectedSources),
                Discover if self.options.skip_discovery => (Blocked, DiscoveryDisabled),
                Discover if self.settings.dry_run => (Allowed, SelectedSources),
                _ if self.settings.dry_run => (Blocked, DryRun),
                _ if dest_reason.is_some() => (Blocked, dest_reason.unwrap_or(NoBinding)),
                Discover => (Allowed, SelectedSources),
                DrainBacklog if self.options.pending_attempts_by_uid.is_some() => {
                    (Conditional, WatchAttempts)
                }
                ScreenPending | DrainBacklog | Upload | Attach => {
                    (Conditional, VerifyExactDestination)
                }
                RepairMetadata | RecoverDedupKeys if self.options.skip_startup_metadata => {
                    (Blocked, StartupDisabled)
                }
                NewItemMetadata | RepairMetadata if !self.settings.metadata_mode.uses_weibo() => {
                    (Blocked, PreserveMetadata)
                }
                NewItemMetadata if self.scoped => (Deferred, ScopedOwnership),
                NewItemMetadata => (Conditional, VerifyExactDestination),
                TrashDisplaced if !self.settings.safety.trash_displaced_duplicates => {
                    (Blocked, TrashNotAuthorized)
                }
                RepairMetadata | ReconcileShardMembership | TrashDisplaced => {
                    (Conditional, ExclusiveOwnership)
                }
                RecoverDedupKeys if self.scoped => (Deferred, FullRunOnly),
                ScanShardDrift if self.scoped || self.options.skip_discovery => {
                    (Deferred, FullRunOnly)
                }
                RecoverDedupKeys | QueueShardRepair | ScanShardDrift => {
                    (Conditional, SelectedSources)
                }
            };
            let requested = match op {
                Discover => !self.options.skip_discovery,
                ScreenPending => true,
                RemoteMaintenance => false,
                _ if self.settings.dry_run => false,
                RepairMetadata => {
                    self.settings.metadata_mode.uses_weibo() && !self.options.skip_startup_metadata
                }
                NewItemMetadata => self.settings.metadata_mode.uses_weibo(),
                TrashDisplaced => self.settings.safety.trash_displaced_duplicates,
                RecoverDedupKeys => !self.options.skip_startup_metadata && !self.scoped,
                ScanShardDrift => !self.options.skip_discovery && !self.scoped,
                DrainBacklog | Upload | Attach | ReconcileShardMembership | QueueShardRepair => {
                    true
                }
            };
            action(op, requested, decision, reason)
        })
        .collect()
    }
}

struct Sources {
    albums: Vec<PlannedAlbum>,
    exclusions: Vec<String>,
    watch_windows: Option<BTreeMap<String, WatchWindow>>,
}

fn plan_album(
    inventory: &PlanInventory,
    name: &str,
    uids: Vec<String>,
    count_pending: bool,
) -> PlannedAlbum {
    let row = inventory.albums.get(name);
    let primary_id = row.and_then(|r| r.primary.clone());
    let shards = row.map_or_else(Vec::new, |r| r.shards.clone());
    let status = if row.is_some_and(w2g_db::plan_inventory::PlanAlbumRecord::ambiguous) {
        BindingStatus::Ambiguous
    } else if primary_id.as_ref().is_none_or(|id| id.trim().is_empty())
        || shards.iter().any(|s| s.remote_id.trim().is_empty())
    {
        BindingStatus::Missing
    } else {
        BindingStatus::BoundNeedsLiveCheck
    };
    let pending_rows = count_pending.then(|| {
        uids.iter()
            .filter_map(|uid| inventory.pending_by_uid.get(uid))
            .sum()
    });
    PlannedAlbum {
        local_name: name.to_owned(),
        local_number: row.map(|r| r.number),
        uids,
        pending_rows,
        destination: PlannedDestination {
            status,
            primary_id,
            shards,
        },
        actions: Vec::new(),
    }
}

fn resolve_sources(
    settings: &Settings,
    inventory: &PlanInventory,
    options: &SyncRunOptions,
    count_pending: bool,
) -> Result<Sources, SyncError> {
    let configured: BTreeMap<_, _> = inventory
        .configured
        .iter()
        .flat_map(|album| {
            album
                .uids
                .iter()
                .map(move |uid| (uid.as_str(), album.name.as_str()))
        })
        .collect();
    let mut selected = BTreeSet::new();
    let mut albums = Vec::new();
    let mut watch_windows = options
        .pending_attempts_by_uid
        .as_ref()
        .map(|_| BTreeMap::new());
    for (name, candidates) in &settings.albums {
        let mut uids = Vec::new();
        for uid in candidates {
            if let Some(limits) = &options.pending_attempts_by_uid {
                let Some(window) = limits.get(uid) else {
                    continue;
                };
                if let Some(windows) = &mut watch_windows {
                    windows.insert(
                        uid.clone(),
                        WatchWindow {
                            max_attempts: window.max_attempts,
                            fresh_posts: window.fresh_posts.iter().cloned().collect(),
                        },
                    );
                }
            }
            if matches!(
                settings.source_selection,
                Some(SyncSourceSelection::AllConfigured | SyncSourceSelection::Albums)
            ) && !configured.contains_key(uid.as_str())
            {
                return Err(SyncError::InvalidInput(format!(
                    "The configured source UID {uid:?} was removed. Refresh the sync plan."
                )));
            }
            if let Some(owner) = configured.get(uid.as_str())
                && *owner != name
            {
                return Err(SyncError::InvalidInput(format!(
                    "Weibo UID '{uid}' already belongs to configured album '{owner}', not '{name}'."
                )));
            }
            if !selected.insert(uid.as_str()) {
                return Err(SyncError::InvalidInput(format!(
                    "Weibo UID '{uid}' occurs more than once in the run scope."
                )));
            }
            uids.push(uid.clone());
        }
        if uids.is_empty() {
            continue;
        }
        albums.push(plan_album(inventory, name, uids, count_pending));
    }
    let exclusions = configured
        .keys()
        .filter(|uid| !selected.contains(**uid))
        .map(|uid| (*uid).to_owned())
        .collect();
    Ok(Sources {
        albums,
        exclusions,
        watch_windows,
    })
}

impl SyncRunPlan {
    /// True only for an explicitly allowed operation or one subject to runtime checks.
    pub(crate) fn permits(&self, op: PlanOperation) -> bool {
        self.albums
            .iter()
            .flat_map(|album| &album.actions)
            .any(|a| {
                a.operation == op
                    && a.requested
                    && matches!(
                        a.decision,
                        PlanDecision::Allowed | PlanDecision::Conditional
                    )
            })
    }
    pub(crate) fn resolve(
        settings: &Settings,
        inventory: &PlanInventory,
        options: &SyncRunOptions,
        count_pending: bool,
        max_wall_pages_per_uid: Option<u64>,
    ) -> Result<Self, SyncError> {
        if options.origin == PlanOrigin::Watch {
            let targeted = options.pending_attempts_by_uid.is_some();
            if options.skip_discovery != targeted || options.skip_startup_metadata != targeted {
                return Err(SyncError::InvalidInput(
                    "A Watch drain requires an explicit attempt window and skips discovery and startup maintenance; only a separate full catch-up may run without a window.".into(),
                ));
            }
        }
        let Sources {
            mut albums,
            exclusions,
            watch_windows,
        } = resolve_sources(settings, inventory, options, count_pending)?;
        let scoped = settings.scoped
            || watch_windows.is_some()
            || !exclusions.is_empty()
            || (!settings.dry_run
                && albums
                    .iter()
                    .any(|album| album.destination.status != BindingStatus::BoundNeedsLiveCheck));
        let policy = Policy {
            settings,
            options,
            scoped,
        };
        for album in &mut albums {
            album.actions = policy.actions(album.destination.status);
        }
        let selection = if watch_windows.is_some() {
            PlanSelection::WatchWindow
        } else {
            match settings.source_selection {
                Some(SyncSourceSelection::Uids) => PlanSelection::Uids,
                Some(SyncSourceSelection::Albums) => PlanSelection::Albums,
                _ if settings.scoped => PlanSelection::Scoped,
                _ => PlanSelection::AllConfigured,
            }
        };
        let future_discovery = if !options.skip_discovery
            && albums.iter().any(|album| {
                album.actions.iter().any(|a| {
                    a.operation == PlanOperation::Discover && a.decision == PlanDecision::Allowed
                })
            }) {
            DiscoveryForecast::UnknownUntilDiscovery
        } else {
            DiscoveryForecast::NotRequested
        };
        Ok(Self {
            origin: options.origin,
            selection,
            future_discovery,
            max_wall_pages_per_uid,
            dry_run: settings.dry_run,
            scoped,
            albums,
            exclusions,
            watch_windows,
        })
    }
}

/// Inspect a fresh local snapshot, with neither provider credentials nor network access.
/// Missing databases stay absent and an obsolete schema is never upgraded. A Watch event
/// must supply its exact retry window to execution rather than silently requesting all UIDs.
pub fn inspect_sync_plan(
    args: &LoadSettingsArgs,
    project_root: &Path,
    origin: PlanOrigin,
) -> Result<SyncRunPlan, SyncError> {
    if origin == PlanOrigin::Watch {
        return Err(SyncError::InvalidInput(
            "A targeted Watch plan requires the event's exact source and retry window.".into(),
        ));
    }
    inspect_sync_plan_with_options(
        args,
        project_root,
        &SyncRunOptions {
            origin,
            ..Default::default()
        },
    )
}

/// Inspect a scheduled or Watch request using its exact engine options. No callbacks run.
/// A full Watch catch-up and an event-limited queue drain are different requests.
pub fn inspect_sync_plan_with_options(
    args: &LoadSettingsArgs,
    project_root: &Path,
    options: &SyncRunOptions,
) -> Result<SyncRunPlan, SyncError> {
    let path = resolve_path_from_root(project_root, &args.db);
    let inventory = if path.try_exists()? {
        ReadOnlyDb::open_for(path, "inspect sync plan")?
            .sync_plan_inventory(true, options.pending_attempts_by_uid.as_ref())?
    } else {
        PlanInventory::default()
    };
    // Permit a no-source plan. Never replace an explicit invalid selector by the full roster.
    let mut inspect_args = args.clone();
    inspect_args.maintenance = true;
    let settings = load_sync_policy_settings(&inspect_args, project_root, &inventory.configured)?;
    let wall_limit = (settings.max_wall_pages > 0).then(|| u64::from(settings.max_wall_pages));
    SyncRunPlan::resolve(&settings, &inventory, options, true, wall_limit)
}
