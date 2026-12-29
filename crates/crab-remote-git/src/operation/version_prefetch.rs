use std::collections::BTreeSet;

use gix_hash::ObjectId;

use super::OperationContext;
use crate::objects::{SharedTree, find_tree_entry_index};
use crate::{BudgetDimension, EntryKind, GitPath, OperationLimits, Result};

/// Part of the object cache and of the remaining budget that reads ahead aim at. A server
/// answers about so many pages at once, and the cache must hold what each of them wants
/// next.
const SHARE_AHEAD: u64 = 16;

/// Part of the remaining budget that they never exceed. They can need more than they aim
/// at: a file can have been far larger, and a version can be the last of many deltas.
const LARGEST_SHARE_AHEAD: u64 = 4;

/// Reads ahead that have memory at the same time. Others wait for their share of the room,
/// because a fetch fails if it does not find the memory that it counts on.
const READS_AT_ONCE: u64 = 4;

impl OperationContext {
    /// Bring what a walk along the history of a path reads of some commits to the caches.
    ///
    /// Takes one round of reads for the commits, one for every directory level and one for
    /// the versions of the file, if the walk wants them. Counts requests and bytes, but no
    /// logical work: the walk still reads, checks and pays for every object that it uses.
    /// Waits while many others read ahead. Fails before the walk lacks what this takes.
    /// Returns the size of the trees and versions.
    pub(crate) async fn prefetch_versions(
        &self,
        commits: &[ObjectId],
        path: &GitPath,
        with_content: bool,
    ) -> Result<u64> {
        let room = &self.state.runtime.ahead_room;
        let memory = room.capacity() / READS_AT_ONCE;
        let _room = room.take(memory, &self.cancellation).await?;
        let limits = self.limits_ahead(memory).await;
        let budget = self.budget.for_versions_ahead(limits);
        let commits = self.read_commits_within(commits, &budget).await?;
        let roots = commits.iter().map(|commit| (EntryKind::Tree, commit.tree));
        let mut found = roots.collect::<BTreeSet<_>>();
        let mut bytes = 0;
        for name in path.components() {
            let trees = of_kind(&found, EntryKind::Tree);
            found.clear();
            let visit = |_, tree: SharedTree| {
                // A mode, two separators and an object ID stand beside each name.
                let sizes = tree.iter().map(|entry| entry.name.len() as u64 + 28);
                bytes += sizes.sum::<u64>();
                let (index, _) = find_tree_entry_index(&tree, name);
                let entry = index.map(|index| &tree[index]);
                found.extend(entry.map(|entry| (entry.kind, entry.oid)));
            };
            self.visit_trees_within(trees, &budget, visit).await?;
        }
        if with_content {
            let versions = of_kind(&found, EntryKind::Blob);
            let versions = versions.into_iter().collect::<Vec<_>>();
            let versions = self.read_objects_within(&versions, &budget).await?;
            let sizes = versions.iter().map(|version| version.data.len() as u64);
            bytes += sizes.sum::<u64>();
        }
        Ok(bytes)
    }

    /// Tell how many changes of a path can be read ahead, if each one takes some `objects`
    /// of `bytes` together.
    ///
    /// The object cache must hold them until the walk gets there, and little may be lost if
    /// it never does.
    pub(crate) async fn changes_ahead(&self, objects: u64, bytes: u64) -> u64 {
        let options = self.state.runtime.options();
        let [requests, fetched, inflated] = self.remaining_reads().await;
        let room = fetched.min(inflated);
        let room = room.min(options.max_object_cache_bytes as u64) / bytes.max(1);
        let entries = requests.min(options.max_object_cache_entries as u64) / objects.max(1);
        let count = room.min(entries) / SHARE_AHEAD;
        count.min(self.remaining_history_reads().await)
    }

    /// What one read ahead can take at most, whatever it turns out to need.
    async fn limits_ahead(&self, memory: u64) -> OperationLimits {
        let reads = self.remaining_reads().await;
        let [requests, fetched, inflated] = reads.map(|left| left / LARGEST_SHARE_AHEAD);
        OperationLimits {
            max_storage_requests: requests,
            // Pages of the object index count here as well, but do not stay in memory.
            max_fetched_bytes: fetched.min(READS_AT_ONCE * memory),
            max_inflated_bytes: inflated.min(memory),
            ..self.limits
        }
    }

    /// The requests, fetched bytes and inflated bytes that are left to every caller.
    async fn remaining_reads(&self) -> [u64; 3] {
        let left = async |dimension| self.budget.remaining_for_all(dimension).await;
        [
            left(BudgetDimension::StorageRequests).await,
            left(BudgetDimension::FetchedBytes).await,
            left(BudgetDimension::InflatedBytes).await,
        ]
    }
}

fn of_kind(found: &BTreeSet<(EntryKind, ObjectId)>, wanted: EntryKind) -> BTreeSet<ObjectId> {
    let found = found.iter().filter(|(kind, _)| *kind == wanted);
    found.map(|(_, oid)| *oid).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use crab_storage::{Store, StoreLayout};
    use gix_object::Kind;
    use gix_pack::data::entry::Header;
    use object_store::memory::InMemory;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::pack::tests::{SourcePack, valid_packed_entry};
    use crate::{Error, OperationKind, RemoteGitRuntime};

    const VERSIONS: u8 = 32;
    const MEMORY: usize = 4 * 1024 * 1024;
    const PERSON: &str = "Test <test@example.invalid> 1700000000 +0000";

    /// Some versions of one file, and a view that wants all of them.
    struct View {
        commits: Vec<ObjectId>,
        versions: Vec<ObjectId>,
        runtime: Arc<RemoteGitRuntime>,
        operation: OperationContext,
    }

    impl View {
        /// Each version has so many bytes, and so many other files beside it.
        async fn new(bytes: usize, others: usize) -> Self {
            let mut entries = Vec::new();
            let mut add = |kind, header, data: &[u8]| {
                let oid = gix_object::compute_hash(gix_hash::Kind::Sha1, kind, data).unwrap();
                entries.push(valid_packed_entry(oid, header, data, None));
                oid
            };
            let mut commits = Vec::new();
            let mut versions = Vec::new();
            for number in 0..VERSIONS {
                let version = add(Kind::Blob, Header::Blob, &vec![number; bytes]);
                let others = (0..others).map(|other| format!("other{other:05}"));
                let names = std::iter::once("file".to_owned()).chain(others);
                let tree = names.flat_map(|name| {
                    let entry = format!("100644 {name}\0").into_bytes();
                    [entry, version.as_bytes().to_vec()].concat()
                });
                let tree = add(Kind::Tree, Header::Tree, &tree.collect::<Vec<_>>());
                let commit = format!("tree {tree}\nauthor {PERSON}\ncommitter {PERSON}\n\nnext\n");
                commits.push(add(Kind::Commit, Header::Commit, commit.as_bytes()));
                versions.push(version);
            }
            let pack = SourcePack::new(entries);
            let store = Store::new(Arc::new(InMemory::new()));
            let layout = StoreLayout::new(store.clone(), "repository".to_owned());
            let path = layout.pack_path(&pack.inventory.pack_id);
            store.put(&path, pack.bytes.clone().into()).await.unwrap();
            let runtime = Arc::new(RemoteGitRuntime::with_memory(MEMORY));
            let limits = OperationLimits::default();
            let repository = pack.repository(store, HashMap::new(), runtime.clone(), limits);
            let cancel = CancellationToken::new();
            let operation = repository.operation(OperationKind::Blame, &cancel);
            Self {
                commits,
                versions,
                runtime,
                operation: operation.await.unwrap(),
            }
        }

        async fn read_ahead(&self) -> Result<u64> {
            let path = GitPath::new("file")?;
            let read = self.operation.prefetch_versions(&self.commits, &path, true);
            read.await
        }

        async fn finish(self, result: Result<()>) {
            self.operation.finish(result).await.unwrap();
            self.runtime.shutdown().await;
        }
    }

    /// Older versions can be far larger than the one that a view starts with.
    #[tokio::test]
    async fn versions_ahead_leave_most_of_the_memory_to_other_reads() {
        let view = View::new(MEMORY / 64, 0).await;
        let ahead = view.read_ahead().await;
        // The walk still gets there, one version after the other.
        let mut walk = Ok(());
        for version in &view.versions {
            let read = view
                .operation
                .read_objects_uncharged(std::slice::from_ref(version));
            walk = walk.and(read.await.map(drop));
        }
        view.finish(walk).await;
        let is_refused = |maximum| maximum <= MEMORY as u64 / 16;
        assert!(
            matches!(ahead, Err(Error::LimitExceeded { maximum, .. }) if is_refused(maximum)),
            "{ahead:?}"
        );
    }

    /// However many views read ahead, a fetch finds the memory that it counts on.
    #[tokio::test(start_paused = true)]
    async fn no_more_than_four_views_read_ahead_at_once() {
        let view = View::new(10, 0).await;
        let room = &view.runtime.ahead_room;
        let mut in_time = Vec::new();
        for others in [3, 4] {
            let others = room.capacity() / 4 * others;
            let others = room.take(others, &CancellationToken::new()).await;
            let ahead = tokio::time::timeout(Duration::from_secs(1), view.read_ahead());
            in_time.push(ahead.await.is_ok_and(|ahead| ahead.is_ok()));
            drop(others.unwrap());
        }
        view.finish(Ok(())).await;
        assert_eq!(in_time, [true, false]);
    }

    /// A decoded directory takes several times the memory of its object.
    #[tokio::test]
    async fn directories_ahead_need_little_more_memory_than_their_objects() {
        let view = View::new(10, 160).await;
        let others = view.runtime.resident.reserve(MEMORY / 8 * 7).unwrap();
        let ahead = view.read_ahead().await.map(drop);
        drop(others);
        view.finish(ahead).await;
    }
}
