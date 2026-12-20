//! Foreground run selection, bounded by bytes and the persisted frontier ceiling.
use std::ops::Range;

use crab_metadata::capsule_protocol::{
    CAPSULE_REF_COMPACTION_FAN_IN, CAPSULE_REF_ROLLUP_WINDOW, CapsulePointer, CapsuleRun,
    MAX_CAPSULE_REF_FRONTIER, MAX_CAPSULES_PER_RUN,
};
use crab_storage::{Store, StoreLayout};
use futures_util::future::try_join_all;

use crate::{Result, WriteError};

// A large historical run remains a stable source. Rewriting it to append small
// commits amplifies both network traffic and peak memory with repository size.
const COMPACTION_INPUT_BYTES: u128 = 64 * 1024 * 1024;
// Global catalog capture pays once per physical run. Fold tiny histories early,
// but cap every carry so a small append cannot repeatedly copy large sources.
const SMALL_RUN_INPUT_BYTES: u128 = 1024 * 1024;
const SMALL_RUN_FAN_IN: usize = 4;
const STREAM_FAN_IN: usize = 16;

#[derive(Default)]
pub(super) struct RecentLeaves {
    runs: Vec<CapsuleRun>,
    pub(super) directory: Option<std::path::PathBuf>,
}

const SLOT_BYTES: u64 = 64 * 1024;

impl RecentLeaves {
    // One fixed ring per checkout, independent of ref count. Concurrent
    // writers can only evict each other's hints, never change authority.
    fn slot(&self, position: usize) -> Option<std::path::PathBuf> {
        let slot = position % (STREAM_FAN_IN - 1);
        Some(
            self.directory
                .as_ref()?
                .join(format!("crab-push-leaf-{slot}")),
        )
    }

    pub(super) async fn save(&self, position: usize, leaf: CapsuleRun) {
        use std::io::Write;
        let Some(path) = self.slot(position) else {
            return;
        };
        if leaf.bytes().len() as u64 > SLOT_BYTES {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            let mut file = tempfile::NamedTempFile::new_in(path.parent()?).ok()?;
            file.write_all(leaf.bytes()).ok()?;
            file.persist(path).ok()
        })
        .await;
    }

    async fn load(&self, position: usize, pointer: &CapsulePointer) -> Option<CapsuleRun> {
        use std::io::Read;
        let path = self.slot(position)?;
        if pointer.size() > SLOT_BYTES || pointer.level() != 0 {
            return None;
        }
        let pointer = pointer.clone();
        tokio::task::spawn_blocking(move || {
            let meta = path.symlink_metadata().ok()?;
            if !meta.is_file() || meta.len() != pointer.size() {
                return None;
            }
            let mut bytes = Vec::new();
            std::fs::File::open(path)
                .ok()?
                .take(SLOT_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if blake3::hash(&bytes).to_hex().as_str() != pointer.hash() {
                return None;
            }
            let leaf = CapsuleRun::decode(bytes.into()).ok()?;
            (super::run_pointer(&leaf).ok()? == pointer).then_some(leaf)
        })
        .await
        .ok()
        .flatten()
    }

    pub(super) fn remember(&mut self, run: Option<CapsuleRun>) {
        let Some(run) = run else {
            self.runs.clear();
            return;
        };
        let retained = self
            .runs
            .iter()
            .map(|r| r.bytes().len() as u128)
            .sum::<u128>();
        let bytes = run.bytes().len() as u128;
        if self.runs.len() >= STREAM_FAN_IN - 1 || retained + bytes > SMALL_RUN_INPUT_BYTES {
            self.runs.clear();
        }
        if bytes <= SMALL_RUN_INPUT_BYTES {
            self.runs.push(run);
        }
    }
}

fn window(frontier: &[CapsulePointer], small_fan_in: usize) -> Result<Option<Range<usize>>> {
    if frontier.len() > MAX_CAPSULE_REF_FRONTIER {
        // The persisted ref head cannot exceed 64 segments. At that boundary
        // merge the cheapest adjacent pair, even above the normal byte budget;
        // checkpoints retire this pressure without changing stored run formats.
        return frontier
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| {
                pair.iter()
                    .map(|p| p.capsule_count() as usize)
                    .sum::<usize>()
                    <= MAX_CAPSULES_PER_RUN
            })
            .min_by_key(|(_, pair)| pair.iter().map(|p| u128::from(p.size())).sum::<u128>())
            .map(|(index, _)| Some(index..index + 2))
            .ok_or_else(|| {
                WriteError::Internal(
                    "capsule frontier requires a checkpoint before further publication".to_owned(),
                )
            });
    }
    let start = frontier
        .iter()
        .rposition(|pointer| {
            pointer.capsule_count() as usize >= CAPSULE_REF_ROLLUP_WINDOW
                || u128::from(pointer.size()) >= COMPACTION_INPUT_BYTES
        })
        .map_or(0, |index| index + 1);
    let suffix = &frontier[start..];
    if suffix.len() < 2 {
        return Ok(None);
    }
    let bytes: u128 = suffix.iter().map(|p| u128::from(p.size())).sum();
    let count: usize = suffix.iter().map(|p| p.capsule_count() as usize).sum();
    if bytes >= COMPACTION_INPUT_BYTES || count >= CAPSULE_REF_ROLLUP_WINDOW {
        let Some(first) = (start..frontier.len() - 1).find(|&index| {
            frontier[index].capsule_count() as usize + frontier[index + 1].capsule_count() as usize
                <= MAX_CAPSULES_PER_RUN
        }) else {
            return Ok(None);
        };
        // Two sub-budget runs may together exceed the soft byte ceiling. Keep
        // that smallest useful merge, then admit no additional oversized input.
        let mut end = first + 2;
        let mut bytes = u128::from(frontier[first].size()) + u128::from(frontier[first + 1].size());
        let mut count =
            frontier[first].capsule_count() as usize + frontier[first + 1].capsule_count() as usize;
        while let Some(next) = frontier.get(end) {
            if bytes + u128::from(next.size()) > COMPACTION_INPUT_BYTES
                || count + next.capsule_count() as usize > MAX_CAPSULES_PER_RUN
            {
                break;
            }
            bytes += u128::from(next.size());
            count += next.capsule_count() as usize;
            end += 1;
        }
        return Ok(Some(first..end));
    }
    if CAPSULE_REF_COMPACTION_FAN_IN < 2 || !CAPSULE_REF_COMPACTION_FAN_IN.is_power_of_two() {
        return Err(WriteError::Internal(
            "capsule compaction fan-in must be a power of two greater than one".to_owned(),
        ));
    }
    let level = suffix[suffix.len() - 1].level();
    // Early runs already contain several leaves. Complete the first ordinary
    // tier at 32 capsules; already completed tiers stay outside that suffix.
    let ordinary_start = suffix
        .iter()
        .rposition(|pointer| pointer.capsule_count() as usize >= CAPSULE_REF_COMPACTION_FAN_IN)
        .map_or(start, |index| start + index + 1);
    let ordinary_count: usize = frontier[ordinary_start..]
        .iter()
        .map(|pointer| pointer.capsule_count() as usize)
        .sum();
    let recent = &suffix[suffix.len().saturating_sub(small_fan_in)..];
    let small = recent.len() == small_fan_in
        && recent.iter().all(|pointer| pointer.level() == level)
        && recent
            .iter()
            .map(|pointer| u128::from(pointer.size()))
            .sum::<u128>()
            <= SMALL_RUN_INPUT_BYTES;
    let fan_in = if small {
        small_fan_in
    } else {
        CAPSULE_REF_COMPACTION_FAN_IN
    };
    let mut first = if ordinary_count >= CAPSULE_REF_COMPACTION_FAN_IN {
        ordinary_start
    } else {
        if suffix
            .iter()
            .rev()
            .take_while(|p| p.level() == level)
            .count()
            < fan_in
        {
            return Ok(None);
        }
        frontier.len() - fan_in
    };
    let mut count: usize = frontier[first..]
        .iter()
        .map(|p| p.capsule_count() as usize)
        .sum();
    if count > MAX_CAPSULES_PER_RUN {
        return Ok(None);
    }
    let mut bytes: u128 = frontier[first..]
        .iter()
        .map(|pointer| u128::from(pointer.size()))
        .sum();
    let byte_budget = if bytes <= SMALL_RUN_INPUT_BYTES {
        SMALL_RUN_INPUT_BYTES
    } else {
        COMPACTION_INPUT_BYTES
    };
    let mut next_level = count.next_power_of_two().ilog2() as u8;
    while first > start
        && frontier[first - 1].level() == next_level
        && count + frontier[first - 1].capsule_count() as usize <= MAX_CAPSULES_PER_RUN
        && bytes + u128::from(frontier[first - 1].size()) <= byte_budget
    {
        first -= 1;
        count += frontier[first].capsule_count() as usize;
        bytes += u128::from(frontier[first].size());
        next_level += 1;
    }
    Ok(Some(first..frontier.len()))
}

pub(super) async fn compact_ref_frontier(
    router: &StoreLayout<Store>,
    frontier: &mut Vec<CapsulePointer>,
    known_leaf: Option<&CapsuleRun>,
    recent: &RecentLeaves,
) -> Result<Option<CapsuleRun>> {
    // A sustained stream can batch retention over more tiny leaves while
    // their verified bytes are resident. All hard frontier limits still apply.
    let fan_in = if recent.runs.is_empty() && recent.directory.is_none() {
        SMALL_RUN_FAN_IN
    } else {
        STREAM_FAN_IN
    };
    let Some(selected) = window(frontier, fan_in)? else {
        return Ok(None);
    };
    let pointers = frontier[selected.clone()].to_vec();
    let first = selected.start + 1;
    let runs = try_join_all(
        pointers
            .iter()
            .enumerate()
            .map(|(index, pointer)| async move {
                // Byte pressure may select an older prefix. Its final source is not
                // necessarily the new leaf, so reuse local bytes only by exact identity.
                if let Some(leaf) = known_leaf
                    .into_iter()
                    .chain(&recent.runs)
                    .find(|leaf| pointer.hash() == leaf.hash())
                {
                    return Ok::<_, WriteError>(leaf.clone());
                }
                if let Some(leaf) = recent.load(first + index, pointer).await {
                    return Ok(leaf);
                }
                Ok::<_, WriteError>(
                    crab_metadata::capsule_protocol::load_capsule_run(router, pointer).await?,
                )
            }),
    )
    .await?;
    // Only the final run is published. Encode and authenticate it once rather
    // than copying every capsule through each discarded binary merge level.
    let compacted = tokio::task::spawn_blocking(move || CapsuleRun::compact(runs)).await??;
    let pointer = CapsulePointer::new(
        compacted.hash(),
        compacted.bytes().len() as u64,
        compacted.control_offset(),
        compacted.control_size(),
        compacted.footer_hash(),
        compacted.level(),
        compacted.transaction_ids(),
        compacted.newest_base_root_digest(),
    )?;
    frontier.splice(selected, [pointer]);
    Ok(Some(compacted))
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;
