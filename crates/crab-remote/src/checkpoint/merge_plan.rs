//! Choose which neighbouring sources to replace with one merged pack.
//!
//! A delta's base is in its own source or an earlier one, and replacing neighbours in
//! place keeps that order. So a merge that drops a repeated encoding of an object never
//! drops the last one that can be decoded. How it keeps chains of deltas short is told
//! at [`crab_git::repack::objects_to_store_whole`].
use super::*;

// A pack is four files. Block rounding makes many tiny packs cost far more
// disk than their stored bytes.
const PACK_FILE_BYTES: u64 = 24 * 1024;
// Background merges make room down to this count, so that few checkpoints have
// to copy an older pack while a write waits.
const SOURCE_TARGET: usize = LAYERED_MAX_PHYSICAL_SOURCES / 2;
// Merging a small pack into a much larger one mostly copies the larger one again.
const SIMILAR_SIZE: u64 = 4;

/// Room for the temporary Git directory beside the pack copies.
pub(super) const FIXED_SCRATCH_BYTES: u64 = 32 * 1024 * 1024;
/// How much scratch a merge may use, in copies of its input. The sources and the merged
/// pack take two, and their sidecars no more than another. The last one is for objects
/// that the merge stores in full, see [`room_for_full_copies`].
const SCRATCH_COPIES: u64 = 4;

/// Largest input for one merge that fits the caller's memory and scratch space.
///
/// Memory holds the merged pack twice while it is published.
pub(super) fn merge_limit(maximum_bytes: u64, scratch_bytes: u64) -> u64 {
    let memory = if maximum_bytes == 0 {
        u64::MAX
    } else {
        maximum_bytes / 2
    };
    memory.min(scratch_bytes.saturating_sub(FIXED_SCRATCH_BYTES) / SCRATCH_COPIES)
}

/// How many bytes the objects may take that a merge of `sources` stores in full.
///
/// A small delta can stand for a large object, so the size of the input doesn't tell what
/// they take. They need it twice, in packs of their own and in the merged one.
pub(super) fn room_for_full_copies(
    sources: &[PackSourceDescriptor],
    scratch_bytes: u64,
) -> Result<u64, CheckpointError> {
    let costs = source_costs(sources)?.into_iter();
    let input = costs.fold(0_u64, |input, cost| input.saturating_add(cost.footprint));
    let packs = input.saturating_mul(SCRATCH_COPIES - 1);
    let left = scratch_bytes.saturating_sub(FIXED_SCRATCH_BYTES);
    Ok(left.saturating_sub(packs) / 2)
}

/// Merges that let `sources` fit one checkpoint.
///
/// Sources after the first `existing` merge with each other. Older packs join
/// only while too many remain, cheapest first, so none grows with every checkpoint.
pub(super) fn admission_merges(
    sources: &[PackSourceDescriptor],
    existing: usize,
    limit: u64,
) -> Result<Vec<Range<usize>>, CheckpointError> {
    plan_admission(&source_costs(sources)?, existing, limit).ok_or(CheckpointError::Capacity {
        sources: sources.len(),
        maximum: limit,
    })
}

/// The one merge that background maintenance should run next.
pub(super) fn maintenance_merge(
    sources: &[PackSourceDescriptor],
    limit: u64,
) -> Result<Option<Range<usize>>, CheckpointError> {
    let costs = source_costs(sources)?;
    Ok(plan_recent(&costs, limit).or_else(|| plan_room(&costs, limit)))
}

/// Merges for an interactive repack, which replaces the root only once.
pub(super) fn repack_merges(
    sources: &[PackSourceDescriptor],
    existing: usize,
    limit: u64,
) -> Result<Vec<Range<usize>>, CheckpointError> {
    match plan_recent(&source_costs(sources)?, limit) {
        Some(recent) if sources.len() - recent.len() < LAYERED_MAX_PHYSICAL_SOURCES => {
            Ok(vec![recent])
        }
        _ => admission_merges(sources, existing, limit),
    }
}

/// What it takes to copy a source or a group of neighbours.
#[derive(Clone, Copy, Default)]
struct Cost {
    /// Compressed pack bytes, which decide size tiers and the cheapest merge.
    packed: u64,
    /// Stored bytes and file overhead, an upper bound for one copy.
    footprint: u64,
    packs: usize,
}

impl Cost {
    fn plus(self, other: Self) -> Self {
        Self {
            packed: self.packed.saturating_add(other.packed),
            footprint: self.footprint.saturating_add(other.footprint),
            packs: self.packs.saturating_add(other.packs),
        }
    }
}

fn source_costs(sources: &[PackSourceDescriptor]) -> Result<Vec<Cost>, CheckpointError> {
    sources
        .iter()
        .map(|source| {
            let packs = source.members().len();
            Ok(Cost {
                packed: source.compressed_bytes()?,
                footprint: source
                    .object_size()
                    .saturating_add(PACK_FILE_BYTES.saturating_mul(packs as u64)),
                packs,
            })
        })
        .collect()
}

struct Group {
    sources: Range<usize>,
    cost: Cost,
}

impl Group {
    fn single((index, &cost): (usize, &Cost)) -> Self {
        Self {
            sources: index..index + 1,
            cost,
        }
    }

    fn join(&mut self, newer: Self) {
        self.sources.end = newer.sources.end;
        self.cost = self.cost.plus(newer.cost);
    }
}

fn plan_admission(costs: &[Cost], existing: usize, limit: u64) -> Option<Vec<Range<usize>>> {
    if costs.len() <= LAYERED_MAX_PHYSICAL_SOURCES {
        return Some(Vec::new());
    }
    let budget = limit.min(LAYERED_SUFFIX_BYTE_BUDGET);
    let mut groups: Vec<Group> = Vec::new();
    for source in costs.iter().enumerate().map(Group::single) {
        match groups.last_mut() {
            Some(group)
                if group.sources.start >= existing
                    && group.cost.plus(source.cost).footprint <= budget =>
            {
                group.join(source);
            }
            _ => groups.push(source),
        }
    }
    merge_cheapest(&mut groups, LAYERED_MAX_PHYSICAL_SOURCES, limit, false);
    (groups.len() <= LAYERED_MAX_PHYSICAL_SOURCES).then(|| {
        groups
            .into_iter()
            .map(|group| group.sources)
            .filter(|sources| sources.len() > 1)
            .collect()
    })
}

/// Keep the newest packs in size tiers without reading older, larger ones.
fn plan_recent(costs: &[Cost], limit: u64) -> Option<Range<usize>> {
    let mut window = Cost::default();
    let recent = costs
        .iter()
        .rev()
        .take_while(|cost| {
            window = window.plus(**cost);
            window.packed <= LAYERED_SUFFIX_BYTE_BUDGET && window.footprint <= limit
        })
        .count();
    let recent = &costs[costs.len() - recent..];
    let weights = recent.iter().map(|cost| cost.packed).collect::<Vec<_>>();
    let count = crab_git::repack::incremental_repack_cut_in_order(&weights, 2)
        .max(excess_pack_sources(recent));
    let start = costs.len() - count;
    let packs = costs[start..].iter().map(|cost| cost.packs).sum::<usize>();
    (packs > 1).then_some(start..costs.len())
}

/// Newest sources to merge so that at most the target number of packs remain.
fn excess_pack_sources(costs: &[Cost]) -> usize {
    let total = costs.iter().map(|cost| cost.packs).sum::<usize>();
    if total <= LAYERED_PACK_MEMBER_TARGET {
        return 0;
    }
    // The merged pack takes one of the remaining places.
    let excess = total - LAYERED_PACK_MEMBER_TARGET + 1;
    let mut selected = 0;
    costs
        .iter()
        .rev()
        .take_while(|cost| {
            let more = selected < excess;
            selected += cost.packs;
            more
        })
        .count()
}

/// Merge older packs of similar size before a waiting write has to.
fn plan_room(costs: &[Cost], limit: u64) -> Option<Range<usize>> {
    let mut groups = costs.iter().enumerate().map(Group::single).collect();
    merge_cheapest(&mut groups, SOURCE_TARGET, limit, true);
    groups
        .into_iter()
        .filter(|group| group.sources.len() > 1)
        .min_by_key(|group| group.cost.packed / (group.sources.len() as u64 - 1))
        .map(|group| group.sources)
}

/// Merge the cheapest neighbours until `target` groups remain or none fit.
fn merge_cheapest(groups: &mut Vec<Group>, target: usize, limit: u64, similar_only: bool) {
    while groups.len() > target {
        let cheapest = groups
            .array_windows()
            .enumerate()
            .filter_map(|(index, [older, newer])| {
                let larger = older.cost.packed.max(newer.cost.packed);
                let smaller = older.cost.packed.min(newer.cost.packed);
                let uneven = larger > smaller.saturating_mul(SIMILAR_SIZE);
                let joined = older.cost.plus(newer.cost);
                (joined.footprint <= limit && !(similar_only && uneven)).then_some((
                    uneven,
                    joined.packed,
                    index,
                ))
            })
            .min();
        let Some((_, _, index)) = cheapest else {
            return;
        };
        let newer = groups.remove(index + 1);
        groups[index].join(newer);
    }
}

#[cfg(test)]
#[path = "merge_plan_tests.rs"]
mod tests;
