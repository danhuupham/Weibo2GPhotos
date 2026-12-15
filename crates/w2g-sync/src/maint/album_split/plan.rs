//! Read-only album shard inspection and year-range planning.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;

use w2g_core::config_profiles::parse_csv_values;
use w2g_core::datetime::format_album_shard_title;
use w2g_db::{AlbumShardRecord, AlbumUploadedItem, ReadOnlyDb};
use w2g_gphotos::rpc::client::ALBUM_ITEM_LIMIT;

use super::{AlbumShardView, AlbumShardsInfo, AlbumSplitPlan, PlannedShard, YearCount};
use crate::maint::error::MaintError;

pub(super) fn validate_threshold(threshold: usize) -> Result<(), MaintError> {
    if threshold == 0 || threshold > ALBUM_ITEM_LIMIT {
        return Err(MaintError::InvalidInput(format!(
            "Split threshold {threshold} must be between 1 and {ALBUM_ITEM_LIMIT}."
        )));
    }
    Ok(())
}

type TargetAlbumNames = (Vec<String>, HashMap<String, Option<String>>);

pub(super) fn resolve_target_album_names(
    db: &ReadOnlyDb,
    album_filters: &[String],
) -> Result<TargetAlbumNames, MaintError> {
    let configured = db.list_configured_albums()?;
    let mut han_map: HashMap<String, Option<String>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut ordered: Vec<String> = Vec::new();
    for alb in configured {
        han_map.insert(alb.name.clone(), alb.han);
        if seen.insert(alb.name.clone()) {
            ordered.push(alb.name);
        }
    }

    if album_filters.is_empty() {
        for name in db.list_albums_with_uploaded_photos()? {
            if seen.insert(name.clone()) {
                ordered.push(name);
            }
        }
        return Ok((ordered, han_map));
    }

    let requested = parse_csv_values(album_filters);
    let mut missing = Vec::new();
    let mut selected = Vec::new();
    for name in requested {
        if seen.contains(&name) || db.album_num_for_name(&name)?.is_some() {
            selected.push(name);
        } else {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        return Err(MaintError::InvalidInput(format!(
            "Unknown album(s): {}",
            missing.join(", ")
        )));
    }
    Ok((selected, han_map))
}

/// Count items per year, summing duplicate years instead of collapsing them.
#[must_use]
pub fn count_years(years: &[i32]) -> BTreeMap<i32, usize> {
    let mut by_year = BTreeMap::new();
    for &year in years {
        *by_year.entry(year).or_insert(0) += 1;
    }
    by_year
}

/// Detect uploaded items whose year sits below the newest shard but inside no shard range.
///
/// A non-rebalance split skips those rows while it removes the old primary shell, orphaning them.
pub(super) fn has_uncovered_old_items(
    items: &[AlbumUploadedItem],
    shards: &[AlbumShardRecord],
) -> bool {
    let Some(max_end) = shards.last().map(|s| s.end_year) else {
        return false;
    };
    items.iter().any(|item| {
        item.year <= max_end
            && !shards
                .iter()
                .any(|s| item.year >= s.start_year && item.year <= s.end_year)
    })
}

fn aggregate_year_counts(items: &[AlbumUploadedItem]) -> Vec<YearCount> {
    let mut by_year: BTreeMap<i32, usize> = BTreeMap::new();
    for item in items {
        *by_year.entry(item.year).or_insert(0) += 1;
    }
    by_year
        .into_iter()
        .map(|(year, count)| YearCount { year, count })
        .collect()
}

/// Inspect uploaded counts, shard state, and optional per-year breakdowns for matching albums.
pub fn inspect_album_shards(
    db: &ReadOnlyDb,
    album_filters: &[String],
    min_uploaded: Option<usize>,
    include_years: bool,
    threshold: usize,
) -> Result<Vec<AlbumShardsInfo>, MaintError> {
    inspect_album_shards_with_reader(db, album_filters, min_uploaded, include_years, threshold)
}

pub(crate) fn inspect_album_shards_with_reader(
    db: &ReadOnlyDb,
    album_filters: &[String],
    min_uploaded: Option<usize>,
    include_years: bool,
    threshold: usize,
) -> Result<Vec<AlbumShardsInfo>, MaintError> {
    validate_threshold(threshold)?;
    let (names, han_map) = resolve_target_album_names(db, album_filters)?;
    let want_years = include_years || !album_filters.is_empty();
    let mut out = Vec::new();

    for name in names {
        let total_uploaded = usize::try_from(db.album_uploaded_count(&name)?.max(0)).unwrap_or(0);
        if let Some(min_up) = min_uploaded
            && total_uploaded < min_up
        {
            continue;
        }
        let shard_records = db.get_album_shards(&name)?;
        let primary_uploaded = if shard_records.is_empty() {
            total_uploaded
        } else {
            db.count_primary_uploaded(&name)?
        };
        let primary_album_id = db.get_album_id(&name)?;
        let years = if want_years {
            let items = db.list_album_uploaded_items(&name)?;
            Some(aggregate_year_counts(&items))
        } else {
            None
        };
        let shards = shard_records
            .iter()
            .map(|r| AlbumShardView::from_record(&name, r))
            .collect();
        out.push(AlbumShardsInfo {
            album_name: name.clone(),
            han: han_map.get(&name).cloned().flatten(),
            primary_album_id,
            total_uploaded,
            primary_uploaded,
            needs_split: primary_uploaded >= threshold,
            shards,
            years,
        });
    }

    out.sort_by(|a, b| {
        b.primary_uploaded
            .cmp(&a.primary_uploaded)
            .then_with(|| b.total_uploaded.cmp(&a.total_uploaded))
            .then_with(|| a.album_name.cmp(&b.album_name))
    });
    Ok(out)
}

/// Pack consecutive oldest years into non-overlapping archive shards while keeping the newest year primary.
pub fn plan_year_ranges(
    album_name: &str,
    year_counts: &[(i32, usize)],
    threshold: usize,
) -> Result<(Vec<PlannedShard>, usize), MaintError> {
    validate_threshold(threshold)?;
    let mut merged: BTreeMap<i32, usize> = BTreeMap::new();
    for &(year, count) in year_counts {
        if count > 0 {
            *merged.entry(year).or_insert(0) += count;
        }
    }
    let counts: Vec<(i32, usize)> = merged.into_iter().collect();
    for &(year, count) in &counts {
        if count > ALBUM_ITEM_LIMIT {
            return Err(MaintError::Validation(format!(
                "Album '{album_name}' has {count} uploaded photos in year {year}, exceeding Google Photos' {ALBUM_ITEM_LIMIT}-item per-album limit."
            )));
        }
    }

    // Pack shards to 2/3 of the trigger threshold so headroom absorbs ~6k further
    // uploads before any repair re-triggers (packing to the trigger itself made
    // every near-full shard re-trigger after a handful of uploads).
    let pack_target = (threshold * 2 / 3).max(1);
    let keep_target = pack_target / 2;
    let mut remaining_total: usize = counts.iter().map(|(_, c)| *c).sum();
    let mut idx = 0usize;
    let mut shards = Vec::new();

    while remaining_total >= threshold && counts.len().saturating_sub(idx) >= 2 {
        let (start_year, mut shard_count) = counts[idx];
        let mut end_year = start_year;
        idx += 1;

        while idx + 1 < counts.len() {
            let (next_year, next_count) = counts[idx];
            if shard_count + next_count > pack_target {
                break;
            }
            let rem_after_adding = remaining_total - (shard_count + next_count);
            let rem_before_adding = remaining_total - shard_count;
            if rem_after_adding >= keep_target || rem_before_adding >= threshold {
                shard_count += next_count;
                end_year = next_year;
                idx += 1;
            } else {
                break;
            }
        }

        remaining_total -= shard_count;
        shards.push(PlannedShard {
            start_year,
            end_year,
            title: format_album_shard_title(album_name, start_year, end_year),
            count: shard_count,
            album_id: None,
        });
    }

    if remaining_total > ALBUM_ITEM_LIMIT {
        return Err(MaintError::Validation(format!(
            "Album '{album_name}' still has {remaining_total} photos in its newest year, exceeding Google Photos' {ALBUM_ITEM_LIMIT}-item per-album limit."
        )));
    }
    Ok((shards, remaining_total))
}

pub(super) fn plan_album_split_with_reader(
    db: &ReadOnlyDb,
    album_name: &str,
    threshold: usize,
    rebalance: bool,
    force_rebuild: bool,
    extra_year_counts: &BTreeMap<i32, usize>,
) -> Result<Option<AlbumSplitPlan>, MaintError> {
    validate_threshold(threshold)?;
    let existing_shards = db.get_album_shards(album_name)?;
    let previous_primary_uploaded = if existing_shards.is_empty() {
        usize::try_from(db.album_uploaded_count(album_name)?.max(0)).unwrap_or(0)
    } else {
        db.count_primary_uploaded(album_name)?
    };
    if !rebalance && previous_primary_uploaded < threshold {
        return Ok(None);
    }

    let items = db.list_album_uploaded_items(album_name)?;
    let total_uploaded = items.len();
    let max_existing_end = existing_shards.last().map(|s| s.end_year);

    if !rebalance && has_uncovered_old_items(&items, &existing_shards) {
        return Err(MaintError::Validation(format!(
            "Album '{album_name}' has uploaded photos in years below the newest shard that no shard covers; rerun with --rebalance so they are not orphaned."
        )));
    }

    let years: Vec<i32> = items
        .iter()
        .filter(|item| rebalance || max_existing_end.is_none_or(|end| item.year > end))
        .map(|item| item.year)
        .collect();
    let mut by_year = count_years(&years);
    // Pending batch items are not committed yet; include their years so the first
    // batch of a newly discovered old year also gets a matching shard.
    for (year, count) in extra_year_counts {
        *by_year.entry(*year).or_insert(0) += count;
    }
    let year_vec: Vec<(i32, usize)> = by_year.into_iter().collect();
    if !rebalance
        && (year_vec.len() < 2 || year_vec.iter().map(|(_, c)| *c).sum::<usize>() < threshold)
    {
        return Ok(None);
    }

    let (new_shards, new_primary_uploaded) = plan_year_ranges(album_name, &year_vec, threshold)?;
    let previous_shards: Vec<AlbumShardView> = existing_shards
        .iter()
        .map(|s| AlbumShardView::from_record(album_name, s))
        .collect();

    if rebalance {
        let same_layout = new_shards.len() == existing_shards.len()
            && new_shards
                .iter()
                .zip(existing_shards.iter())
                .all(|(p, e)| p.start_year == e.start_year && p.end_year == e.end_year);
        // An ordinary rebalance with no planned shards (or an unchanged
        // layout) is a no-op; only an explicit rebuild may replan it.
        if (same_layout || new_shards.is_empty()) && !force_rebuild {
            return Ok(None);
        }
    } else if new_shards.is_empty() {
        return Ok(None);
    }

    // Previous shards are reuse candidates in both modes (the executor verifies
    // reachability + physical counts before actually keeping any of them); the
    // plan lists only candidates whose range survives into the new layout.
    // A forced rebuild skips reuse entirely, so no shard is a kept candidate.
    let kept_shards: Vec<AlbumShardView> = if force_rebuild {
        Vec::new()
    } else {
        previous_shards
            .iter()
            .filter(|s| {
                !rebalance
                    || new_shards
                        .iter()
                        .any(|p| p.start_year == s.start_year && p.end_year == s.end_year)
            })
            .cloned()
            .collect()
    };
    let previous_primary_album_id = db.get_album_id(album_name)?;
    // Planned removals compare album IDs, not whole shard records: previous
    // IDs that are neither kept candidates nor the primary (in-place always).
    let kept_ids: HashSet<&str> = kept_shards.iter().map(|s| s.album_id.as_str()).collect();
    let mut planned_removals = Vec::new();
    for shard in &previous_shards {
        if !shard.album_id.trim().is_empty()
            && Some(shard.album_id.as_str()) != previous_primary_album_id.as_deref()
            && !kept_ids.contains(shard.album_id.as_str())
            && !planned_removals.contains(&shard.album_id)
        {
            planned_removals.push(shard.album_id.clone());
        }
    }

    Ok(Some(AlbumSplitPlan {
        album_name: album_name.to_owned(),
        rebalance,
        total_uploaded,
        previous_primary_album_id,
        previous_primary_uploaded,
        previous_shards,
        kept_shards,
        new_shards,
        new_primary_uploaded,
        new_primary_album_id: None,
        removed_album_ids: planned_removals,
    }))
}

/// Plan a year-shard split or rebalance against a read-only database handle.
pub fn plan_album_split_ro(
    db: &ReadOnlyDb,
    album_name: &str,
    threshold: usize,
    rebalance: bool,
) -> Result<Option<AlbumSplitPlan>, MaintError> {
    plan_album_split_with_reader(
        db,
        album_name,
        threshold,
        rebalance,
        false,
        &BTreeMap::new(),
    )
}

/// Detect shard ranges that no longer match the uploaded photos: a year no shard covers
/// (late discovery below the oldest shard, or a gap between shards) or a multi-year
/// shard at/over `threshold` (replanning would split it further). A single-year shard
/// at/over `threshold` is NOT drift: years are atomic packing units, so no plan can
/// split it further — flagging it re-enqueues a repair that rebuilds the identical
/// layout forever (and blocks preattach for the album via `can_preattach_album`).
#[must_use]
pub fn shard_layout_needs_rebalance(
    shards: &[(i32, i32)],
    year_counts: &BTreeMap<i32, usize>,
    threshold: usize,
) -> bool {
    let Some(&(_, last_end)) = shards.last() else {
        return false;
    };
    if year_counts.keys().any(|year| {
        *year <= last_end
            && !shards
                .iter()
                .any(|&(start, end)| *year >= start && *year <= end)
    }) {
        return true;
    }
    let mut previous_end = i32::MIN;
    for &(start, end) in shards {
        let count: usize = year_counts
            .range((Bound::Excluded(previous_end), Bound::Included(end)))
            .map(|(_, count)| *count)
            .sum();
        if count >= threshold && end > start {
            return true;
        }
        previous_end = end;
    }
    false
}
