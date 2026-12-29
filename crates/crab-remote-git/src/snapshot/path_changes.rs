use std::collections::VecDeque;

use crab_metadata::path_state::PathChange;
use gix_hash::ObjectId;

use crate::path_state::PathStateIndex;
use crate::{BudgetDimension, GitPath, OperationContext, Result};

// Most files have few changes, and a walk can end early. Later waves are longer, because
// each of them waits for storage once for every directory level.
const FIRST_WAVE: u64 = 8;
const WAVE_GROWTH: u64 = 8;
const LONGEST_WAVE: u64 = 256;

/// Requests that a wave should not exceed, because the walk can end without any of them.
const MOST_REQUESTS: u64 = 256;

/// The changes of a path along first parents, looked up ahead of the walk that uses them.
///
/// Such a walk learns from one change where to look for the next. On its own, it waits for
/// storage several times for each of them. This follows the index some changes ahead, and
/// brings what the walk will read of them to the caches in a few batches.
pub(super) struct PathChanges<'a> {
    index: &'a PathStateIndex,
    path: &'a GitPath,
    ahead: VecDeque<PathChange>,
    wave: u64,
    /// Changes that the walk can still ask for.
    wanted: u64,
    /// Size of what the walk reads for one change, as far as this knows.
    bytes: u64,
    /// Whether the walk reads versions of the file. Otherwise it reads parents.
    with_content: bool,
}

impl<'a> PathChanges<'a> {
    /// Follow a file through its versions. The current one has this many `bytes`.
    pub(super) fn versions(index: &'a PathStateIndex, path: &'a GitPath, bytes: u64) -> Self {
        Self {
            index,
            path,
            ahead: VecDeque::new(),
            wave: FIRST_WAVE,
            wanted: u64::MAX,
            bytes,
            with_content: true,
        }
    }

    /// Follow a path for a page of `limit` changes, which compares each with its parent.
    pub(super) fn page(index: &'a PathStateIndex, path: &'a GitPath, limit: usize) -> Self {
        Self {
            wanted: limit as u64,
            with_content: false,
            ..Self::versions(index, path, 0)
        }
    }

    /// Find the last commit up to `start` that changed the path.
    pub(super) async fn last_change(
        &mut self,
        start: ObjectId,
        operation: &OperationContext,
    ) -> Result<Option<ObjectId>> {
        operation.ensure_active()?;
        let depth = self.path.components().count() as u64;
        operation.charge(BudgetDimension::LogicalObjects, 1).await?;
        operation.charge(BudgetDimension::Entries, 1).await?;
        operation.charge(BudgetDimension::Depth, depth).await?;
        // The walk takes the parent from the commit itself, which can disagree with the
        // index. Then it looks the change up from there.
        let next = self.ahead.front();
        if next.is_none_or(|next| next.start.as_slice() != start.as_bytes()) {
            self.look_ahead(start, operation).await?;
        }
        let change = self.ahead.pop_front();
        Ok(change.and_then(|change| change.commit).map(ObjectId::Sha1))
    }

    async fn look_ahead(&mut self, start: ObjectId, operation: &OperationContext) -> Result<()> {
        let requests = operation.requests().await;
        // A commit, the trees above the path, and a version or some more of the parent.
        let objects = self.path.components().count() as u64 + 2;
        let room = operation.changes_ahead(objects, self.bytes).await;
        let count = self.wave.min(self.wanted).min(room).max(1);
        self.wanted = self.wanted.saturating_sub(count);
        let count = count as usize;
        // The lookup after a change starts at its parent. So one more names the last parent.
        let with_parents = !self.with_content && count > 1;
        let limit = count + usize::from(with_parents);
        let changes = self.index.changes(start, self.path, limit, operation);
        let mut changes = changes.await?;
        if changes.len() > 1 {
            let commits = changes.iter().take(count);
            let commits = commits.filter_map(|change| change.commit);
            let parents = changes.iter().skip(1).filter(|_| with_parents);
            let commits = commits.chain(parents.map(|change| change.start));
            let commits = commits.map(ObjectId::Sha1).collect::<Vec<_>>();
            let read = operation.prefetch_versions(&commits, self.path, self.with_content);
            match read.await {
                Ok(bytes) => {
                    let changes = changes.len() as u64;
                    let requests = operation.requests().await - requests;
                    self.bytes = bytes / changes;
                    self.wave = next_wave(self.wave, changes, requests);
                }
                // The walk reads all of it again. So it meets this error only if it gets there.
                // Other waves could fail as well, and their share of the budget would be lost.
                Err(error) => {
                    tracing::debug!(%error, "changes of a path were not read ahead");
                    self.wanted = 0;
                }
            }
            operation.ensure_active()?;
        }
        changes.truncate(count);
        self.ahead = changes.into();
        Ok(())
    }
}

/// How many changes to look up after a wave that took these `requests` for its `changes`.
///
/// Few requests bring many changes, unless the indexes are too large to be at hand.
fn next_wave(wave: u64, changes: u64, requests: u64) -> u64 {
    let affordable = MOST_REQUESTS * changes / requests.max(1);
    (wave * WAVE_GROWTH).min(LONGEST_WAVE).min(affordable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wave_stays_short_where_each_change_needs_many_requests() {
        let waves = [(8, 8, 2), (64, 64, 0), (8, 8, 96), (21, 21, 252)];
        let next = waves.map(|(wave, changes, requests)| next_wave(wave, changes, requests));
        assert_eq!(next, [64, 256, 21, 21]);
    }
}
