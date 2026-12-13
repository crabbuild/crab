//! NFSv3 adapter for Crab's virtual filesystem pipeline.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nfs3_server::vfs::{
    DirEntryPlus, FileHandleU64, NextResult, NfsFileSystem, NfsReadFileSystem, ReadDirPlusIterator,
    VFSCapabilities,
};
use nfs3_types::nfs3::{
    self as nfs, fattr3, filename3, ftype3, nfspath3, nfsstat3, nfstime3, sattr3, specdata3,
    stable_how,
};
use tracing::{debug, warn};

use crate::core::error::CrabError;
use crate::engine::{VfsEngine, VfsReadMetricsSnapshot};
use crate::hydration::HydrationReadStatsSnapshot;
use crate::read_lease_pool::{ReadLeasePin, ReadLeasePool, ReadLeasePoolSnapshot};
use crate::resolver::{FuseResolver, ResolvedNode};
use crate::snapshot::NodeType;

const ROOT_ID: u64 = 1;
const GITFILE_ID: u64 = 2;
const FIRST_DYNAMIC_ID: u64 = 3;
const NFS_READ_LEASE_POOL_MAX_ENTRIES: usize = 1024;
const NFS_READ_LEASE_POOL_MAX_BYTES: usize = 8 * 1024 * 1024;
const NFS_DIRECTORY_PAGE_CACHE_MAX_ENTRIES: usize = 256;
const NFS_DIRECTORY_PAGE_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const NFS_DIRECTORY_PAGE_ENTRIES: usize = 256;
const NFS_DIRECTORY_PAGE_INVALIDATION_MAX_ENTRIES: usize = 4096;
const NFS_LARGE_READDIRPLUS_ENTRY_THRESHOLD: usize = 1024;
const NFS_TRANSFER_MAX_BYTES: u32 = 1024 * 1024;
const NFS_MAX_FILE_SIZE_BYTES: u64 = 128 * 1024 * 1024 * 1024;
const NFS_MAX_COMPONENT_BYTES: usize = 255;
const NFS_MAX_PATH_BYTES: usize = 1024;

/// NFSv3 filesystem backed by Crab's resolver, hydration service, and overlay.
pub struct CrabNfsFs {
    resolver: Arc<FuseResolver>,
    engine: Arc<VfsEngine>,
    ids: Arc<NfsIdTable>,
    read_leases: Arc<ReadLeasePool>,
    directory_pages: Arc<NfsDirectoryPageCache>,
    write_journal: Arc<NfsWriteJournal>,
    protocol_stats: Arc<NfsProtocolStats>,
    gitfile_content: Vec<u8>,
    uid: u32,
    gid: u32,
    read_only: bool,
}

impl CrabNfsFs {
    /// Create an NFS adapter for an already-built mount pipeline.
    #[must_use]
    pub fn new(
        resolver: Arc<FuseResolver>,
        engine: Arc<VfsEngine>,
        git_dir: &str,
        read_only: bool,
        exclusive_verifiers_path: Option<PathBuf>,
    ) -> Self {
        let (uid, gid) = current_ids();
        Self {
            resolver,
            engine,
            ids: Arc::new(NfsIdTable::new(exclusive_verifiers_path)),
            read_leases: ReadLeasePool::new(
                NFS_READ_LEASE_POOL_MAX_ENTRIES,
                NFS_READ_LEASE_POOL_MAX_BYTES,
            ),
            directory_pages: NfsDirectoryPageCache::new(
                NFS_DIRECTORY_PAGE_CACHE_MAX_ENTRIES,
                NFS_DIRECTORY_PAGE_CACHE_MAX_BYTES,
            ),
            write_journal: Arc::new(NfsWriteJournal::new()),
            protocol_stats: Arc::new(NfsProtocolStats::new()),
            gitfile_content: format!("gitdir: {git_dir}\n").into_bytes(),
            uid,
            gid,
            read_only,
        }
    }

    /// Return the write journal used to drain unstable NFS writes.
    #[must_use]
    pub fn write_journal(&self) -> Arc<NfsWriteJournal> {
        Arc::clone(&self.write_journal)
    }

    pub fn read_lease_pool(&self) -> Arc<ReadLeasePool> {
        Arc::clone(&self.read_leases)
    }

    pub fn directory_page_cache(&self) -> Arc<NfsDirectoryPageCache> {
        Arc::clone(&self.directory_pages)
    }

    pub fn protocol_stats(&self) -> Arc<NfsProtocolStats> {
        Arc::clone(&self.protocol_stats)
    }

    fn invalidate_parent_directory_page(&self, path: &str) {
        self.directory_pages.invalidate_path(parent_path(path));
    }

    fn lookup_path(&self, parent_id: u64, name: &str) -> Result<(u64, String), nfsstat3> {
        let parent_path = self.directory_path_for_child(parent_id)?;
        if name == "." {
            return Ok((parent_id, parent_path));
        }
        if name == ".." {
            let ancestor = parent_path
                .rsplit_once('/')
                .map_or("", |(parent, _)| parent);
            let id = self.ids.id_for_path(ancestor, NodeType::Dir)?;
            return Ok((id, ancestor.to_owned()));
        }
        if parent_id == ROOT_ID && name == ".git" {
            return Ok((GITFILE_ID, ".git".to_owned()));
        }

        let child_path = join_path(&parent_path, name);
        let (_mode, _size, node_type, _mtime) =
            self.resolver.getattr(&child_path).map_err(to_nfs)?;
        let id = self.ids.id_for_path(&child_path, node_type)?;
        Ok((id, child_path))
    }

    fn directory_path_for_child(&self, id: u64) -> Result<String, nfsstat3> {
        if id == GITFILE_ID {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        }
        let path = self.ids.path(id)?;
        if id == ROOT_ID {
            return Ok(path);
        }
        let (_mode, _size, node_type, _mtime) = self.resolver.getattr(&path).map_err(to_nfs)?;
        if node_type != NodeType::Dir {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        }
        Ok(path)
    }

    fn path_for_data_handle(&self, id: u64) -> Result<String, nfsstat3> {
        if id == ROOT_ID || id == GITFILE_ID {
            return self.ids.path(id);
        }
        self.ids.path(id)
    }

    fn attr_for_path(&self, id: u64, path: &str) -> Result<fattr3, nfsstat3> {
        match id {
            ROOT_ID => Ok(self.root_attr()),
            GITFILE_ID => Ok(self.gitfile_attr()),
            _ => {
                let (mode, size, node_type, mtime) = self.engine.getattr(path).map_err(to_nfs)?;
                Ok(make_nfs_attr(
                    self.uid, self.gid, id, mode, size, node_type, mtime,
                ))
            }
        }
    }

    fn root_attr(&self) -> fattr3 {
        make_nfs_attr(
            self.uid,
            self.gid,
            ROOT_ID,
            0o040_755,
            4096,
            NodeType::Dir,
            self.resolver.commit_time(),
        )
    }

    fn gitfile_attr(&self) -> fattr3 {
        make_nfs_attr(
            self.uid,
            self.gid,
            GITFILE_ID,
            0o100_444,
            self.gitfile_content.len() as u64,
            NodeType::File,
            self.resolver.commit_time(),
        )
    }

    async fn setattr_path(&self, path: &str, attr: sattr3) -> Result<(), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        if !self.apply_setattr_path(path, attr).await? {
            return Ok(());
        }
        self.mark_write_journal(path, NfsWriteStability::FileSync);
        self.sync_journal_path(path)
    }

    async fn apply_setattr_path(&self, path: &str, attr: sattr3) -> Result<bool, nfsstat3> {
        ensure_setattr_supported(&attr)?;
        // Crab mounts are noatime. macOS includes an atime update in the
        // SETATTR that follows an exclusive CREATE, so rejecting it makes a
        // successful O_EXCL create surface as EIO to the application.
        let mut changed = false;
        if let nfs::set_mode3::Some(mode) = attr.mode {
            self.engine
                .set_mode(path, mode & 0o7777)
                .await
                .map_err(to_nfs)?;
            changed = true;
        }
        if let nfs::set_size3::Some(size) = attr.size {
            self.engine.truncate(path, size).await.map_err(to_nfs)?;
            changed = true;
        }
        match attr.mtime {
            nfs::set_mtime::DONT_CHANGE => {}
            nfs::set_mtime::SET_TO_SERVER_TIME => {
                self.engine
                    .set_mtime(path, now_nanos())
                    .await
                    .map_err(to_nfs)?;
                changed = true;
            }
            nfs::set_mtime::SET_TO_CLIENT_TIME(time) => {
                self.engine
                    .set_mtime(path, nfstime_to_nanos(time))
                    .await
                    .map_err(to_nfs)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    fn mark_write_journal(&self, path: &str, stability: NfsWriteStability) {
        self.write_journal
            .mark_write(path, stability, self.engine.overlay_view_version());
    }

    fn sync_journal_path(&self, path: &str) -> Result<(), nfsstat3> {
        self.write_journal
            .sync_path(&self.engine, path)
            .map_err(to_nfs)
    }

    fn sync_created_path(&self, path: &str) -> Result<(), nfsstat3> {
        self.mark_write_journal(path, NfsWriteStability::FileSync);
        self.sync_journal_path(path)
    }

    fn read_lease_pin(&self, id: u64, path: &str) -> Result<ReadLeasePin, nfsstat3> {
        if let Some(pin) = self.read_leases.pin(id) {
            return Ok(pin);
        }
        self.open_read_lease_pin(id, path)
    }

    fn open_read_lease_pin(&self, id: u64, path: &str) -> Result<ReadLeasePin, nfsstat3> {
        let lease = self.engine.open_read(path).map_err(to_nfs)?;
        Ok(self.read_leases.insert_and_pin(id, lease))
    }

    async fn read_from_pin(
        &self,
        pin: &ReadLeasePin,
        offset: u64,
        count: u32,
    ) -> crate::core::error::Result<(Vec<u8>, bool)> {
        let data = self.engine.read_at(pin.lease(), offset, count).await?;
        let eof = read_reached_eof(offset, data.len(), count, pin.lease().known_size());
        Ok((data.to_vec(), eof))
    }

    async fn read_regular_file(
        &self,
        id: u64,
        path: &str,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        let pin = self.read_lease_pin(id, path)?;
        match self.read_from_pin(&pin, offset, count).await {
            Ok(read) => Ok(read),
            Err(error) if VfsEngine::is_stale_read_lease_error(&error) => {
                self.read_leases.record_stale_retry();
                self.read_leases.evict(id);
                drop(pin);
                let retry_pin = self.open_read_lease_pin(id, path)?;
                self.read_from_pin(&retry_pin, offset, count)
                    .await
                    .map_err(to_nfs)
            }
            Err(error) => Err(to_nfs(error)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsRuntimeSnapshot {
    pub read_leases: ReadLeasePoolSnapshot,
    pub directory_pages: NfsDirectoryPageCacheSnapshot,
    pub write_journal: NfsWriteJournalSnapshot,
    pub protocol: NfsProtocolStatsSnapshot,
    pub vfs: VfsReadMetricsSnapshot,
    pub hydration: HydrationReadStatsSnapshot,
}

/// Counts protocol-level NFS pressure at the adapter boundary.
pub struct NfsProtocolStats {
    read_rpcs: AtomicU64,
    read_requested_bytes: AtomicU64,
    read_returned_bytes: AtomicU64,
    read_size_le_4k: AtomicU64,
    read_size_le_64k: AtomicU64,
    read_size_le_1m: AtomicU64,
    read_size_gt_1m: AtomicU64,
    readdirplus_rpcs: AtomicU64,
    readdirplus_entries: AtomicU64,
    readdirplus_materialized_entries: AtomicU64,
    readdirplus_returned_candidates: AtomicU64,
    readdirplus_attr_resolutions: AtomicU64,
    readdirplus_prefetch_paths: AtomicU64,
    readdirplus_cookie_resumes: AtomicU64,
    readdirplus_cookie_misses: AtomicU64,
    readdirplus_skipped_entries: AtomicU64,
    readdirplus_large_dirs: AtomicU64,
    readdirplus_prefetch_errors: AtomicU64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NfsProtocolStatsSnapshot {
    pub read_rpcs: u64,
    pub read_requested_bytes: u64,
    pub read_returned_bytes: u64,
    pub read_size_le_4k: u64,
    pub read_size_le_64k: u64,
    pub read_size_le_1m: u64,
    pub read_size_gt_1m: u64,
    pub readdirplus_rpcs: u64,
    pub readdirplus_entries: u64,
    pub readdirplus_materialized_entries: u64,
    pub readdirplus_returned_candidates: u64,
    pub readdirplus_attr_resolutions: u64,
    pub readdirplus_prefetch_paths: u64,
    pub readdirplus_cookie_resumes: u64,
    pub readdirplus_cookie_misses: u64,
    pub readdirplus_skipped_entries: u64,
    pub readdirplus_large_dirs: u64,
    pub readdirplus_prefetch_errors: u64,
}

pub struct NfsDirectoryPageCache {
    state: Mutex<NfsDirectoryPageCacheState>,
    max_entries: usize,
    max_estimated_bytes: usize,
}

struct NfsDirectoryPageCacheState {
    entries: HashMap<NfsDirectoryPageCacheKey, NfsDirectoryPageCacheEntry>,
    estimated_bytes: usize,
    access_clock: u64,
    version_clock: u64,
    reset_version: u64,
    path_versions: HashMap<String, u64>,
    subtree_versions: HashMap<String, u64>,
    hits: u64,
    misses: u64,
    evictions: u64,
    stale_evictions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct NfsDirectoryPageCacheKey {
    path: String,
    generation: i64,
    directory_version: u64,
    after_name: Option<String>,
    include_virtual_git: bool,
}

struct NfsDirectoryPageCacheEntry {
    candidates: Arc<Vec<NfsDirectoryCandidate>>,
    last_access: u64,
    estimated_bytes: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NfsDirectoryPageCacheSnapshot {
    pub entries: usize,
    pub max_entries: usize,
    pub estimated_bytes: usize,
    pub max_estimated_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub stale_evictions: u64,
}

impl NfsDirectoryPageCache {
    pub fn new(max_entries: usize, max_estimated_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(NfsDirectoryPageCacheState {
                entries: HashMap::new(),
                estimated_bytes: 0,
                access_clock: 0,
                version_clock: 0,
                reset_version: 0,
                path_versions: HashMap::new(),
                subtree_versions: HashMap::new(),
                hits: 0,
                misses: 0,
                evictions: 0,
                stale_evictions: 0,
            }),
            max_entries: max_entries.max(1),
            max_estimated_bytes: max_estimated_bytes.max(1),
        })
    }

    #[cfg(test)]
    fn key(&self, path: &str, generation: i64) -> NfsDirectoryPageCacheKey {
        self.page_key(path, generation, None, false)
    }

    fn page_key(
        &self,
        path: &str,
        generation: i64,
        after_name: Option<&str>,
        include_virtual_git: bool,
    ) -> NfsDirectoryPageCacheKey {
        let state = self.lock_state();
        NfsDirectoryPageCacheKey {
            path: path.to_owned(),
            generation,
            directory_version: state.directory_version_for_path(path),
            after_name: after_name.map(str::to_owned),
            include_virtual_git,
        }
    }

    fn get(&self, key: &NfsDirectoryPageCacheKey) -> Option<Arc<Vec<NfsDirectoryCandidate>>> {
        let mut state = self.lock_state();
        let access = state.next_access();
        let hit = if let Some(entry) = state.entries.get_mut(key) {
            entry.last_access = access;
            Some(Arc::clone(&entry.candidates))
        } else {
            None
        };
        if let Some(candidates) = hit {
            state.hits = state.hits.saturating_add(1);
            return Some(candidates);
        };
        state.misses = state.misses.saturating_add(1);
        state.evict_stale_for_path(key);
        None
    }

    fn insert(&self, key: NfsDirectoryPageCacheKey, candidates: Arc<Vec<NfsDirectoryCandidate>>) {
        let estimated_bytes = directory_page_estimated_bytes(&key, &candidates);
        let mut state = self.lock_state();
        let last_access = state.next_access();
        if let Some(previous) = state.entries.insert(
            key,
            NfsDirectoryPageCacheEntry {
                candidates,
                last_access,
                estimated_bytes,
            },
        ) {
            state.estimated_bytes = state
                .estimated_bytes
                .saturating_sub(previous.estimated_bytes);
        }
        state.estimated_bytes = state.estimated_bytes.saturating_add(estimated_bytes);
        state.shrink(self.max_entries, self.max_estimated_bytes);
    }

    fn invalidate_path(&self, path: &str) {
        let mut state = self.lock_state();
        let version = state.next_version();
        state.path_versions.insert(path.to_owned(), version);
        state.remove_matching(|key| key.path == path);
        state.compact_invalidations(NFS_DIRECTORY_PAGE_INVALIDATION_MAX_ENTRIES);
    }

    fn invalidate_subtree(&self, path: &str) {
        let mut state = self.lock_state();
        let version = state.next_version();
        state.subtree_versions.insert(path.to_owned(), version);
        state.remove_matching(|key| path_is_at_or_under(&key.path, path));
        state.compact_invalidations(NFS_DIRECTORY_PAGE_INVALIDATION_MAX_ENTRIES);
    }

    fn invalidate_rename(&self, from_path: &str, to_path: &str) {
        let mut state = self.lock_state();
        let version = state.next_version();
        state.subtree_versions.insert(from_path.to_owned(), version);
        state.subtree_versions.insert(to_path.to_owned(), version);
        state.remove_matching(|key| {
            path_is_at_or_under(&key.path, from_path) || path_is_at_or_under(&key.path, to_path)
        });
        state.compact_invalidations(NFS_DIRECTORY_PAGE_INVALIDATION_MAX_ENTRIES);
    }

    pub fn invalidate_all(&self) {
        let mut state = self.lock_state();
        state.invalidate_all();
    }

    pub fn snapshot(&self) -> NfsDirectoryPageCacheSnapshot {
        let state = self.lock_state();
        NfsDirectoryPageCacheSnapshot {
            entries: state.entries.len(),
            max_entries: self.max_entries,
            estimated_bytes: state.estimated_bytes,
            max_estimated_bytes: self.max_estimated_bytes,
            hits: state.hits,
            misses: state.misses,
            evictions: state.evictions,
            stale_evictions: state.stale_evictions,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, NfsDirectoryPageCacheState> {
        self.state.lock().unwrap_or_else(|error| {
            warn!("NFS directory page cache mutex was poisoned; recovering");
            error.into_inner()
        })
    }
}

impl NfsDirectoryPageCacheState {
    fn next_access(&mut self) -> u64 {
        self.access_clock = self.access_clock.saturating_add(1);
        self.access_clock
    }

    fn next_version(&mut self) -> u64 {
        self.version_clock = self.version_clock.saturating_add(1);
        self.version_clock
    }

    fn directory_version_for_path(&self, path: &str) -> u64 {
        let mut version = self.reset_version;
        if let Some(path_version) = self.path_versions.get(path) {
            version = version.max(*path_version);
        }
        for ancestor in path_and_ancestors(path) {
            if let Some(subtree_version) = self.subtree_versions.get(ancestor) {
                version = version.max(*subtree_version);
            }
        }
        version
    }

    fn evict_stale_for_path(&mut self, key: &NfsDirectoryPageCacheKey) {
        let stale = self
            .entries
            .keys()
            .filter(|candidate| {
                candidate.path == key.path
                    && (candidate.generation != key.generation
                        || candidate.directory_version != key.directory_version)
            })
            .cloned()
            .collect::<Vec<_>>();
        for stale_key in stale {
            self.remove_stale(&stale_key);
        }
    }

    fn shrink(&mut self, max_entries: usize, max_estimated_bytes: usize) {
        while self.entries.len() > max_entries || self.estimated_bytes > max_estimated_bytes {
            if self.entries.len() == 1 && self.estimated_bytes > max_estimated_bytes {
                return;
            }
            let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            if let Some(entry) = self.entries.remove(&evict_key) {
                self.estimated_bytes = self.estimated_bytes.saturating_sub(entry.estimated_bytes);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
    }

    fn remove_matching<F>(&mut self, mut matches: F)
    where
        F: FnMut(&NfsDirectoryPageCacheKey) -> bool,
    {
        let stale = self
            .entries
            .keys()
            .filter(|key| matches(key))
            .cloned()
            .collect::<Vec<_>>();
        for stale_key in stale {
            self.remove_stale(&stale_key);
        }
    }

    fn remove_stale(&mut self, key: &NfsDirectoryPageCacheKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.estimated_bytes = self.estimated_bytes.saturating_sub(entry.estimated_bytes);
            self.stale_evictions = self.stale_evictions.saturating_add(1);
        }
    }

    fn compact_invalidations(&mut self, max_entries: usize) {
        if self.path_versions.len() + self.subtree_versions.len() <= max_entries {
            return;
        }
        self.invalidate_all();
    }

    fn invalidate_all(&mut self) {
        self.next_version();
        self.reset_version = self.version_clock;
        if !self.entries.is_empty() {
            self.stale_evictions = self
                .stale_evictions
                .saturating_add(self.entries.len() as u64);
            self.entries.clear();
            self.estimated_bytes = 0;
        }
        self.path_versions.clear();
        self.subtree_versions.clear();
    }
}

fn directory_page_estimated_bytes(
    key: &NfsDirectoryPageCacheKey,
    candidates: &[NfsDirectoryCandidate],
) -> usize {
    key.path.len()
        + std::mem::size_of::<NfsDirectoryPageCacheKey>()
        + candidates
            .iter()
            .map(directory_candidate_estimated_bytes)
            .sum::<usize>()
}

fn directory_candidate_estimated_bytes(candidate: &NfsDirectoryCandidate) -> usize {
    std::mem::size_of::<NfsDirectoryCandidate>()
        + candidate.name.len()
        + candidate.path.as_ref().map_or(0, String::len)
        + candidate
            .attr
            .as_ref()
            .map_or(0, |_| std::mem::size_of::<fattr3>())
}

impl NfsProtocolStats {
    pub fn new() -> Self {
        Self {
            read_rpcs: AtomicU64::new(0),
            read_requested_bytes: AtomicU64::new(0),
            read_returned_bytes: AtomicU64::new(0),
            read_size_le_4k: AtomicU64::new(0),
            read_size_le_64k: AtomicU64::new(0),
            read_size_le_1m: AtomicU64::new(0),
            read_size_gt_1m: AtomicU64::new(0),
            readdirplus_rpcs: AtomicU64::new(0),
            readdirplus_entries: AtomicU64::new(0),
            readdirplus_materialized_entries: AtomicU64::new(0),
            readdirplus_returned_candidates: AtomicU64::new(0),
            readdirplus_attr_resolutions: AtomicU64::new(0),
            readdirplus_prefetch_paths: AtomicU64::new(0),
            readdirplus_cookie_resumes: AtomicU64::new(0),
            readdirplus_cookie_misses: AtomicU64::new(0),
            readdirplus_skipped_entries: AtomicU64::new(0),
            readdirplus_large_dirs: AtomicU64::new(0),
            readdirplus_prefetch_errors: AtomicU64::new(0),
        }
    }

    fn record_read_request(&self, requested_bytes: u32) {
        self.read_rpcs.fetch_add(1, Ordering::Relaxed);
        self.read_requested_bytes
            .fetch_add(u64::from(requested_bytes), Ordering::Relaxed);
        match requested_bytes {
            0..=4096 => &self.read_size_le_4k,
            4097..=65_536 => &self.read_size_le_64k,
            65_537..=1_048_576 => &self.read_size_le_1m,
            _ => &self.read_size_gt_1m,
        }
        .fetch_add(1, Ordering::Relaxed);
    }

    fn record_read_response(&self, returned_bytes: usize) {
        self.read_returned_bytes
            .fetch_add(returned_bytes as u64, Ordering::Relaxed);
    }

    fn record_readdirplus_request(&self, cookie: u64, cookie_miss: bool) {
        self.readdirplus_rpcs.fetch_add(1, Ordering::Relaxed);
        if cookie != 0 {
            self.readdirplus_cookie_resumes
                .fetch_add(1, Ordering::Relaxed);
        }
        if cookie_miss {
            self.readdirplus_cookie_misses
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn record_readdirplus_page(
        &self,
        materialized_entries: usize,
        prefetch_paths: usize,
        prefetch_error: bool,
    ) {
        self.readdirplus_materialized_entries
            .fetch_add(materialized_entries as u64, Ordering::Relaxed);
        self.readdirplus_prefetch_paths
            .fetch_add(prefetch_paths as u64, Ordering::Relaxed);
        if prefetch_error {
            self.readdirplus_prefetch_errors
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn record_readdirplus_entry(&self, attr_resolved: bool) {
        self.readdirplus_entries.fetch_add(1, Ordering::Relaxed);
        self.readdirplus_returned_candidates
            .fetch_add(1, Ordering::Relaxed);
        if attr_resolved {
            self.readdirplus_attr_resolutions
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn record_large_readdirplus(&self) {
        self.readdirplus_large_dirs.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> NfsProtocolStatsSnapshot {
        NfsProtocolStatsSnapshot {
            read_rpcs: self.read_rpcs.load(Ordering::Relaxed),
            read_requested_bytes: self.read_requested_bytes.load(Ordering::Relaxed),
            read_returned_bytes: self.read_returned_bytes.load(Ordering::Relaxed),
            read_size_le_4k: self.read_size_le_4k.load(Ordering::Relaxed),
            read_size_le_64k: self.read_size_le_64k.load(Ordering::Relaxed),
            read_size_le_1m: self.read_size_le_1m.load(Ordering::Relaxed),
            read_size_gt_1m: self.read_size_gt_1m.load(Ordering::Relaxed),
            readdirplus_rpcs: self.readdirplus_rpcs.load(Ordering::Relaxed),
            readdirplus_entries: self.readdirplus_entries.load(Ordering::Relaxed),
            readdirplus_materialized_entries: self
                .readdirplus_materialized_entries
                .load(Ordering::Relaxed),
            readdirplus_returned_candidates: self
                .readdirplus_returned_candidates
                .load(Ordering::Relaxed),
            readdirplus_attr_resolutions: self.readdirplus_attr_resolutions.load(Ordering::Relaxed),
            readdirplus_prefetch_paths: self.readdirplus_prefetch_paths.load(Ordering::Relaxed),
            readdirplus_cookie_resumes: self.readdirplus_cookie_resumes.load(Ordering::Relaxed),
            readdirplus_cookie_misses: self.readdirplus_cookie_misses.load(Ordering::Relaxed),
            readdirplus_skipped_entries: self.readdirplus_skipped_entries.load(Ordering::Relaxed),
            readdirplus_large_dirs: self.readdirplus_large_dirs.load(Ordering::Relaxed),
            readdirplus_prefetch_errors: self.readdirplus_prefetch_errors.load(Ordering::Relaxed),
        }
    }
}

impl NfsReadFileSystem for CrabNfsFs {
    type Handle = FileHandleU64;

    fn root_dir(&self) -> Self::Handle {
        FileHandleU64::new(ROOT_ID)
    }

    async fn lookup(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
    ) -> Result<Self::Handle, nfsstat3> {
        let name = nfs_name(filename)?;
        let (id, _path) = self.lookup_path(dirid.as_u64(), name)?;
        Ok(FileHandleU64::new(id))
    }

    async fn getattr(&self, id: &Self::Handle) -> Result<fattr3, nfsstat3> {
        let id = id.as_u64();
        let path = self.ids.path(id)?;
        self.attr_for_path(id, &path)
    }

    async fn fsinfo(&self, root_fileid: &Self::Handle) -> Result<nfs::FSINFO3resok, nfsstat3> {
        let obj_attributes = self
            .getattr(root_fileid)
            .await
            .map_or(nfs::post_op_attr::None, nfs::post_op_attr::Some);
        Ok(nfs::FSINFO3resok {
            obj_attributes,
            rtmax: NFS_TRANSFER_MAX_BYTES,
            rtpref: NFS_TRANSFER_MAX_BYTES,
            rtmult: NFS_TRANSFER_MAX_BYTES,
            wtmax: NFS_TRANSFER_MAX_BYTES,
            wtpref: NFS_TRANSFER_MAX_BYTES,
            wtmult: NFS_TRANSFER_MAX_BYTES,
            dtpref: NFS_TRANSFER_MAX_BYTES,
            maxfilesize: NFS_MAX_FILE_SIZE_BYTES,
            time_delta: nfstime3 {
                seconds: 1,
                nseconds: 0,
            },
            properties: nfs::FSF3_SYMLINK | nfs::FSF3_HOMOGENEOUS,
        })
    }

    async fn read(
        &self,
        id: &Self::Handle,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        self.protocol_stats.record_read_request(count);
        let id = id.as_u64();
        if id == GITFILE_ID {
            let start = usize::try_from(offset)
                .ok()
                .map_or(self.gitfile_content.len(), |offset| {
                    offset.min(self.gitfile_content.len())
                });
            let count = usize::try_from(count).unwrap_or(usize::MAX);
            let end = start.saturating_add(count).min(self.gitfile_content.len());
            let data = self.gitfile_content[start..end].to_vec();
            let eof = end >= self.gitfile_content.len();
            self.protocol_stats.record_read_response(data.len());
            return Ok((data, eof));
        }

        let path = self.path_for_data_handle(id)?;
        let node = self.resolver.resolve_path(&path).map_err(to_nfs)?;
        ensure_regular_file_for_read(node.node_type())?;
        let read = self.read_regular_file(id, &path, offset, count).await?;
        self.protocol_stats.record_read_response(read.0.len());
        Ok(read)
    }

    async fn readdirplus(
        &self,
        dirid: &Self::Handle,
        cookie: u64,
    ) -> Result<impl ReadDirPlusIterator<Self::Handle>, nfsstat3> {
        let dirid = dirid.as_u64();
        let path = self.directory_path_for_child(dirid)?;
        let (after_name, include_virtual_git, cookie_miss) =
            readdirplus_cursor(&self.ids, dirid, &path, cookie);
        self.protocol_stats
            .record_readdirplus_request(cookie, cookie_miss);
        let loader = NfsDirectoryPageLoader {
            resolver: Arc::clone(&self.resolver),
            engine: Arc::clone(&self.engine),
            ids: Arc::clone(&self.ids),
            directory_pages: Arc::clone(&self.directory_pages),
            protocol_stats: Arc::clone(&self.protocol_stats),
            gitfile_attr: self.gitfile_attr(),
            uid: self.uid,
            gid: self.gid,
        };
        let candidates =
            loader.load_candidates(dirid, &path, after_name.as_deref(), include_virtual_git)?;
        let materialized_entries = candidates.len();
        Ok(CrabNfsDirIter {
            loader,
            dirid,
            path,
            candidates,
            index: 0,
            after_name,
            materialized_entries,
            large_directory_recorded: false,
        })
    }

    async fn readlink(&self, id: &Self::Handle) -> Result<nfspath3<'_>, nfsstat3> {
        let id = id.as_u64();
        if id == GITFILE_ID {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }
        let path = self.ids.path(id)?;
        let view = self.resolver.capture_view();
        match self
            .resolver
            .resolve_path_in(&view, &path)
            .map_err(to_nfs)?
        {
            ResolvedNode::Base(base) if base.node_type == NodeType::Symlink => {
                let oid = base.object_oid.ok_or(nfsstat3::NFS3ERR_NOENT)?;
                let target = self
                    .engine
                    .read_captured_symlink_target(&view, &oid)
                    .await
                    .map_err(to_nfs)?;
                Ok(target.into_bytes().into())
            }
            ResolvedNode::Overlay(entry) if entry.node_type == NodeType::Symlink => {
                let Some(overlay) = self.engine.overlay().as_ref() else {
                    return Err(nfsstat3::NFS3ERR_NOENT);
                };
                let backing = overlay
                    .get_backing_path(&path)
                    .ok_or(nfsstat3::NFS3ERR_NOENT)?;
                let target =
                    std::fs::read(backing).map_err(|error| to_nfs(CrabError::Io(error)))?;
                Ok(target.into())
            }
            _ => Err(nfsstat3::NFS3ERR_INVAL),
        }
    }
}

impl NfsFileSystem for CrabNfsFs {
    fn capabilities(&self) -> VFSCapabilities {
        if self.read_only {
            VFSCapabilities::ReadOnly
        } else {
            VFSCapabilities::ReadWrite
        }
    }

    async fn setattr(&self, id: &Self::Handle, attr: sattr3) -> Result<fattr3, nfsstat3> {
        let id = id.as_u64();
        if id == ROOT_ID || id == GITFILE_ID {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.ids.path(id)?;
        validate_setattr_target(self.resolver.getattr(&path).map_err(to_nfs)?.2, &attr)?;
        self.setattr_path(&path, attr).await?;
        self.invalidate_parent_directory_page(&path);
        self.read_leases.evict(id);
        self.attr_for_path(id, &path)
    }

    async fn write(
        &self,
        id: &Self::Handle,
        offset: u64,
        data: &[u8],
        stable: stable_how,
    ) -> Result<(fattr3, stable_how), nfsstat3> {
        let _writeback = self.engine.begin_native_writeback().await;
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let id = id.as_u64();
        if id == ROOT_ID {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }
        if id == GITFILE_ID {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.ids.path(id)?;
        let (_mode, _size, node_type, _mtime) = self.resolver.getattr(&path).map_err(to_nfs)?;
        ensure_regular_file_for_write(node_type)?;
        self.engine
            .write(&path, offset, data)
            .await
            .map_err(to_nfs)?;
        self.invalidate_parent_directory_page(&path);
        self.read_leases.evict(id);
        self.mark_write_journal(&path, NfsWriteStability::from(stable));
        let committed = match stable {
            stable_how::UNSTABLE => stable_how::UNSTABLE,
            stable_how::DATA_SYNC | stable_how::FILE_SYNC => {
                self.sync_journal_path(&path)?;
                stable_how::FILE_SYNC
            }
        };
        let attr = self.attr_for_path(id, &path)?;
        Ok((attr, committed))
    }

    async fn create(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
        attr: sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let name = nfs_child_name(filename)?;
        ensure_mutable_child(dirid.as_u64(), name)?;
        let parent = self.directory_path_for_child(dirid.as_u64())?;
        let path = join_path(&parent, name);
        ensure_path_absent(self.resolver.resolve_path(&path))?;
        ensure_setattr_supported(&attr)?;
        let mode = match attr.mode {
            nfs::set_mode3::Some(mode) => mode & 0o7777,
            nfs::set_mode3::None => 0o644,
        };
        self.engine.create(&path, mode).await.map_err(to_nfs)?;
        self.directory_pages.invalidate_path(&parent);
        self.apply_setattr_path(&path, attr).await?;
        self.sync_created_path(&path)?;
        let id = self.ids.id_for_path(&path, NodeType::File)?;
        let attr = self.attr_for_path(id, &path)?;
        Ok((FileHandleU64::new(id), attr))
    }

    async fn create_exclusive(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
        createverf: nfs::createverf3,
    ) -> Result<Self::Handle, nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let name = nfs_child_name(filename)?;
        ensure_mutable_child(dirid.as_u64(), name)?;
        let parent = self.directory_path_for_child(dirid.as_u64())?;
        let path = join_path(&parent, name);

        match self.resolver.getattr(&path) {
            Ok((_mode, _size, NodeType::File, _mtime))
                if self.ids.exclusive_verifier(&path)? == Some(createverf) =>
            {
                let id = self.ids.id_for_path(&path, NodeType::File)?;
                return Ok(FileHandleU64::new(id));
            }
            Ok((_mode, _size, _node_type, _mtime)) => return Err(nfsstat3::NFS3ERR_EXIST),
            Err(CrabError::NotFound { .. }) => {}
            Err(error) => return Err(to_nfs(error)),
        }

        self.ids.record_exclusive_create(&path, createverf)?;
        if let Err(error) = self.engine.create(&path, 0o644).await {
            let _ = self.ids.remove_exclusive_verifier(&path);
            return Err(to_nfs(error));
        }
        self.directory_pages.invalidate_path(&parent);
        self.sync_created_path(&path)?;
        let id = self.ids.id_for_path(&path, NodeType::File)?;
        Ok(FileHandleU64::new(id))
    }

    async fn mkdir(
        &self,
        dirid: &Self::Handle,
        dirname: &filename3<'_>,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let name = nfs_child_name(dirname)?;
        ensure_mutable_child(dirid.as_u64(), name)?;
        let parent = self.directory_path_for_child(dirid.as_u64())?;
        let path = join_path(&parent, name);
        ensure_path_absent(self.resolver.resolve_path(&path))?;
        self.engine.mkdir(&path, 0o755).await.map_err(to_nfs)?;
        self.directory_pages.invalidate_path(&parent);
        self.engine.checkpoint_overlay().map_err(to_nfs)?;
        let id = self.ids.id_for_path(&path, NodeType::Dir)?;
        let attr = self.attr_for_path(id, &path)?;
        Ok((FileHandleU64::new(id), attr))
    }

    async fn remove(&self, dirid: &Self::Handle, filename: &filename3<'_>) -> Result<(), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let name = nfs_child_name(filename)?;
        ensure_mutable_child(dirid.as_u64(), name)?;
        let (_id, path) = self.lookup_path(dirid.as_u64(), name)?;
        let (_mode, _size, node_type, _mtime) = self.resolver.getattr(&path).map_err(to_nfs)?;
        let result = if node_type == NodeType::Dir {
            self.engine.rmdir(&path).await
        } else {
            self.engine.unlink(&path).await
        };
        result.map_err(to_nfs)?;
        self.invalidate_parent_directory_page(&path);
        self.directory_pages.invalidate_subtree(&path);
        self.engine.checkpoint_overlay().map_err(to_nfs)?;
        let removed_ids = self.ids.remove_path(&path)?;
        self.read_leases.evict_many(removed_ids);
        self.write_journal.remove_subtree(&path);
        Ok(())
    }

    async fn rename<'a>(
        &self,
        from_dirid: &Self::Handle,
        from_filename: &filename3<'a>,
        to_dirid: &Self::Handle,
        to_filename: &filename3<'a>,
    ) -> Result<(), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let from_name = nfs_child_name(from_filename)?;
        let to_name = nfs_child_name(to_filename)?;
        ensure_mutable_child(from_dirid.as_u64(), from_name)?;
        ensure_mutable_child(to_dirid.as_u64(), to_name)?;
        let (_from_id, from_path) = self.lookup_path(from_dirid.as_u64(), from_name)?;
        let to_parent = self.directory_path_for_child(to_dirid.as_u64())?;
        let to_path = join_path(&to_parent, to_name);
        self.engine
            .rename(&from_path, &to_path)
            .await
            .map_err(to_nfs)?;
        self.invalidate_parent_directory_page(&from_path);
        self.invalidate_parent_directory_page(&to_path);
        self.directory_pages.invalidate_rename(&from_path, &to_path);
        self.engine.checkpoint_overlay().map_err(to_nfs)?;
        let renamed_ids = self.ids.rename_path(&from_path, &to_path)?;
        self.read_leases
            .evict_many(renamed_ids.moved.into_iter().chain(renamed_ids.replaced));
        self.write_journal.rename_subtree(&from_path, &to_path);
        Ok(())
    }

    async fn symlink<'a>(
        &self,
        dirid: &Self::Handle,
        linkname: &filename3<'a>,
        symlink: &nfspath3<'a>,
        attr: &sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let name = nfs_child_name(linkname)?;
        ensure_mutable_child(dirid.as_u64(), name)?;
        let target = nfs_symlink_target(symlink)?;
        let parent = self.directory_path_for_child(dirid.as_u64())?;
        let path = join_path(&parent, name);
        ensure_path_absent(self.resolver.resolve_path(&path))?;
        ensure_setattr_supported(attr)?;
        validate_setattr_target(NodeType::Symlink, attr)?;
        let mode = match attr.mode {
            nfs::set_mode3::Some(mode) => mode & 0o7777,
            nfs::set_mode3::None => 0o777,
        };
        self.engine
            .create_symlink(&path, target, mode)
            .await
            .map_err(to_nfs)?;
        self.directory_pages.invalidate_path(&parent);
        self.setattr_path(&path, attr.clone()).await?;
        let id = self.ids.id_for_path(&path, NodeType::Symlink)?;
        let attr = self.attr_for_path(id, &path)?;
        Ok((FileHandleU64::new(id), attr))
    }

    async fn commit(&self, id: &Self::Handle, _offset: u64, _count: u32) -> Result<(), nfsstat3> {
        let id = id.as_u64();
        if id == ROOT_ID {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }
        if id == GITFILE_ID {
            return Ok(());
        }
        let path = self.ids.path(id)?;
        let (_mode, _size, node_type, _mtime) = self.resolver.getattr(&path).map_err(to_nfs)?;
        ensure_regular_file_for_write(node_type)?;
        self.sync_journal_path(&path)
    }
}

/// Tracks NFS writes that have not yet reached stable local overlay storage.
pub struct NfsWriteJournal {
    entries: Mutex<HashMap<String, NfsWriteJournalEntry>>,
    sync_stats: Mutex<NfsWriteJournalSyncStats>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NfsWriteJournalEntry {
    path: String,
    overlay_version: u64,
    last_write_stability: NfsWriteStability,
    dirty_since: SystemTime,
    last_sync_error: Option<nfsstat3>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct NfsWriteJournalSyncStats {
    attempts: u64,
    successes: u64,
    failures: u64,
    total_latency_ms: u64,
    last_latency_ms: Option<u64>,
    max_latency_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfsWriteStability {
    Unstable,
    DataSync,
    FileSync,
}

impl From<stable_how> for NfsWriteStability {
    fn from(stability: stable_how) -> Self {
        match stability {
            stable_how::UNSTABLE => Self::Unstable,
            stable_how::DATA_SYNC => Self::DataSync,
            stable_how::FILE_SYNC => Self::FileSync,
        }
    }
}

impl NfsWriteJournal {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            sync_stats: Mutex::new(NfsWriteJournalSyncStats::default()),
        }
    }

    fn mark_write(&self, path: &str, stability: NfsWriteStability, overlay_version: u64) {
        match self.entries.lock() {
            Ok(mut entries) => {
                entries.insert(
                    path.to_owned(),
                    NfsWriteJournalEntry {
                        path: path.to_owned(),
                        overlay_version,
                        last_write_stability: stability,
                        dirty_since: SystemTime::now(),
                        last_sync_error: None,
                    },
                );
            }
            Err(error) => {
                warn!(error = %error, path, "failed to mark NFS write journal entry");
            }
        }
    }

    fn mark_synced(&self, path: &str) {
        match self.entries.lock() {
            Ok(mut entries) => {
                entries.remove(path);
            }
            Err(error) => {
                warn!(error = %error, path, "failed to clear NFS write journal entry");
            }
        }
    }

    fn record_sync_error(&self, path: &str, status: nfsstat3) {
        match self.entries.lock() {
            Ok(mut entries) => {
                if let Some(entry) = entries.get_mut(path) {
                    entry.last_sync_error = Some(status);
                }
            }
            Err(error) => {
                warn!(error = %error, path, "failed to record NFS write journal sync error");
            }
        }
    }

    fn record_sync_result(&self, latency_ms: u64, success: bool) {
        match self.sync_stats.lock() {
            Ok(mut stats) => {
                stats.attempts = stats.attempts.saturating_add(1);
                if success {
                    stats.successes = stats.successes.saturating_add(1);
                } else {
                    stats.failures = stats.failures.saturating_add(1);
                }
                stats.total_latency_ms = stats.total_latency_ms.saturating_add(latency_ms);
                stats.last_latency_ms = Some(latency_ms);
                stats.max_latency_ms = Some(
                    stats
                        .max_latency_ms
                        .map_or(latency_ms, |current| current.max(latency_ms)),
                );
            }
            Err(error) => {
                warn!(error = %error, "failed to record NFS write journal sync latency");
            }
        }
    }

    fn sync_stats_snapshot(&self) -> NfsWriteJournalSyncStats {
        match self.sync_stats.lock() {
            Ok(stats) => *stats,
            Err(error) => {
                warn!(error = %error, "failed to snapshot NFS write journal sync latency");
                NfsWriteJournalSyncStats::default()
            }
        }
    }

    fn sync_path(&self, engine: &VfsEngine, path: &str) -> crate::core::error::Result<()> {
        let started = Instant::now();
        let result = engine.sync_overlay_path(path);
        let latency_ms = duration_millis(started.elapsed());
        self.record_sync_result(latency_ms, result.is_ok());
        match result {
            Ok(()) => {
                self.mark_synced(path);
                Ok(())
            }
            Err(error) => {
                let status = nfs_status_for_error(&error);
                self.record_sync_error(path, status);
                Err(error)
            }
        }
    }

    fn remove_subtree(&self, path: &str) {
        match self.entries.lock() {
            Ok(mut entries) => {
                remove_journal_subtree(&mut entries, path);
            }
            Err(error) => {
                warn!(error = %error, path, "failed to remove NFS write journal subtree");
            }
        }
    }

    fn rename_subtree(&self, old_path: &str, new_path: &str) {
        match self.entries.lock() {
            Ok(mut entries) => {
                rename_journal_subtree(&mut entries, old_path, new_path);
            }
            Err(error) => {
                warn!(
                    error = %error,
                    old_path,
                    new_path,
                    "failed to rename NFS write journal subtree"
                );
            }
        }
    }

    /// Sync and clear every path with deferred unstable writes.
    pub fn sync_all(&self, engine: &VfsEngine) -> crate::core::error::Result<()> {
        let mut failures = Vec::new();
        for entry in self.pending()? {
            match self.sync_path(engine, &entry.path) {
                Ok(()) => {}
                Err(error) => {
                    failures.push((entry.path, error.to_string()));
                }
            }
        }
        if failures.is_empty() {
            return Ok(());
        }
        let (path, error) = &failures[0];
        Err(CrabError::Internal(format!(
            "NFS write journal sync failed for {} path(s); first failure at {path}: {error}",
            failures.len()
        )))
    }

    fn pending(&self) -> crate::core::error::Result<Vec<NfsWriteJournalEntry>> {
        let entries = self
            .entries
            .lock()
            .map_err(|_| CrabError::Internal("NFS write journal mutex was poisoned".into()))?;
        let mut pending = entries.values().cloned().collect::<Vec<_>>();
        pending.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(pending)
    }

    pub fn snapshot(&self) -> NfsWriteJournalSnapshot {
        let sync_stats = self.sync_stats_snapshot();
        match self.pending() {
            Ok(pending) => NfsWriteJournalSnapshot::from_pending(pending, sync_stats),
            Err(error) => {
                warn!(error = %error, "failed to snapshot NFS write journal");
                NfsWriteJournalSnapshot {
                    pending_paths: 0,
                    oldest_dirty_age_secs: None,
                    paths_with_sync_errors: 0,
                    sync_attempts: sync_stats.attempts,
                    sync_successes: sync_stats.successes,
                    sync_failures: sync_stats.failures,
                    total_sync_latency_ms: sync_stats.total_latency_ms,
                    last_sync_latency_ms: sync_stats.last_latency_ms,
                    max_sync_latency_ms: sync_stats.max_latency_ms,
                    entries: Vec::new(),
                    poisoned: true,
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsWriteJournalSnapshot {
    pub pending_paths: usize,
    pub oldest_dirty_age_secs: Option<u64>,
    pub paths_with_sync_errors: usize,
    pub sync_attempts: u64,
    pub sync_successes: u64,
    pub sync_failures: u64,
    pub total_sync_latency_ms: u64,
    pub last_sync_latency_ms: Option<u64>,
    pub max_sync_latency_ms: Option<u64>,
    pub entries: Vec<NfsWriteJournalPathSnapshot>,
    pub poisoned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsWriteJournalPathSnapshot {
    pub path: String,
    pub overlay_version: u64,
    pub last_write_stability: NfsWriteStability,
    pub dirty_age_secs: Option<u64>,
    pub last_sync_error: Option<nfsstat3>,
}

impl NfsWriteJournalSnapshot {
    fn from_pending(
        pending: Vec<NfsWriteJournalEntry>,
        sync_stats: NfsWriteJournalSyncStats,
    ) -> Self {
        let entries = pending
            .into_iter()
            .map(|entry| NfsWriteJournalPathSnapshot {
                path: entry.path,
                overlay_version: entry.overlay_version,
                last_write_stability: entry.last_write_stability,
                dirty_age_secs: dirty_age_secs(entry.dirty_since),
                last_sync_error: entry.last_sync_error,
            })
            .collect::<Vec<_>>();
        let oldest_dirty_age_secs = entries
            .iter()
            .filter_map(|entry| entry.dirty_age_secs)
            .max();
        let paths_with_sync_errors = entries
            .iter()
            .filter(|entry| entry.last_sync_error.is_some())
            .count();
        Self {
            pending_paths: entries.len(),
            oldest_dirty_age_secs,
            paths_with_sync_errors,
            sync_attempts: sync_stats.attempts,
            sync_successes: sync_stats.successes,
            sync_failures: sync_stats.failures,
            total_sync_latency_ms: sync_stats.total_latency_ms,
            last_sync_latency_ms: sync_stats.last_latency_ms,
            max_sync_latency_ms: sync_stats.max_latency_ms,
            entries,
            poisoned: false,
        }
    }
}

fn duration_millis(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

fn dirty_age_secs(dirty_since: SystemTime) -> Option<u64> {
    SystemTime::now()
        .duration_since(dirty_since)
        .ok()
        .map(|duration| duration.as_secs())
}

fn remove_journal_subtree(entries: &mut HashMap<String, NfsWriteJournalEntry>, path: &str) {
    let prefix = format!("{path}/");
    entries.retain(|entry_path, _| entry_path != path && !entry_path.starts_with(&prefix));
}

fn rename_journal_subtree(
    entries: &mut HashMap<String, NfsWriteJournalEntry>,
    old_path: &str,
    new_path: &str,
) {
    let old_prefix = format!("{old_path}/");
    let new_prefix = format!("{new_path}/");
    let moved = entries
        .iter()
        .filter_map(|(entry_path, entry)| {
            if entry_path == old_path {
                Some((entry_path.clone(), new_path.to_owned(), entry.clone()))
            } else {
                entry_path.strip_prefix(&old_prefix).map(|suffix| {
                    (
                        entry_path.clone(),
                        format!("{new_path}/{suffix}"),
                        entry.clone(),
                    )
                })
            }
        })
        .collect::<Vec<_>>();

    entries.retain(|entry_path, _| {
        entry_path != old_path
            && !entry_path.starts_with(&old_prefix)
            && entry_path != new_path
            && !entry_path.starts_with(&new_prefix)
    });
    for (_old_entry_path, moved_path, mut entry) in moved {
        entry.path = moved_path.clone();
        entries.insert(moved_path, entry);
    }
}

struct NfsIdTable {
    state: RwLock<NfsIdState>,
    exclusive_verifiers_path: Option<PathBuf>,
}

#[derive(Clone)]
struct NfsIdState {
    by_id: HashMap<u64, NfsNodeRef>,
    by_path: HashMap<String, u64>,
    exclusive_verifiers: HashMap<String, nfs::createverf3>,
    next_id: u64,
}

#[derive(Clone)]
struct NfsNodeRef {
    path: String,
    node_type: NodeType,
}

struct NfsRenameIds {
    moved: Vec<u64>,
    replaced: Vec<u64>,
}

impl NfsIdTable {
    fn new(exclusive_verifiers_path: Option<PathBuf>) -> Self {
        let mut by_id = HashMap::new();
        let mut by_path = HashMap::new();
        by_id.insert(
            ROOT_ID,
            NfsNodeRef {
                path: String::new(),
                node_type: NodeType::Dir,
            },
        );
        by_path.insert(String::new(), ROOT_ID);
        by_id.insert(
            GITFILE_ID,
            NfsNodeRef {
                path: ".git".to_owned(),
                node_type: NodeType::File,
            },
        );
        by_path.insert(".git".to_owned(), GITFILE_ID);
        let exclusive_verifiers = exclusive_verifiers_path
            .as_deref()
            .map_or_else(HashMap::new, load_exclusive_verifiers);
        Self {
            state: RwLock::new(NfsIdState {
                by_id,
                by_path,
                exclusive_verifiers,
                next_id: FIRST_DYNAMIC_ID,
            }),
            exclusive_verifiers_path,
        }
    }

    fn path(&self, id: u64) -> Result<String, nfsstat3> {
        let state = self.state.read().map_err(|_| nfsstat3::NFS3ERR_IO)?;
        state
            .by_id
            .get(&id)
            .map(|node| node.path.clone())
            .ok_or(nfsstat3::NFS3ERR_STALE)
    }

    fn id_for_path(&self, path: &str, node_type: NodeType) -> Result<u64, nfsstat3> {
        let mut state = self.state.write().map_err(|_| nfsstat3::NFS3ERR_IO)?;
        if let Some(id) = state.by_path.get(path).copied() {
            if let Some(node) = state.by_id.get_mut(&id) {
                node.node_type = node_type;
            }
            return Ok(id);
        }
        let id = state.next_id;
        state.next_id = state.next_id.checked_add(1).ok_or(nfsstat3::NFS3ERR_IO)?;
        state.by_path.insert(path.to_owned(), id);
        state.by_id.insert(
            id,
            NfsNodeRef {
                path: path.to_owned(),
                node_type,
            },
        );
        Ok(id)
    }

    fn remove_path(&self, path: &str) -> Result<Vec<u64>, nfsstat3> {
        let mut state = self.state.write().map_err(|_| nfsstat3::NFS3ERR_IO)?;
        let mut next_state = state.clone();
        let removed = Self::remove_path_locked(&mut next_state, path);
        self.persist_exclusive_verifiers(&next_state)?;
        *state = next_state;
        Ok(removed)
    }

    fn record_exclusive_create(
        &self,
        path: &str,
        verifier: nfs::createverf3,
    ) -> Result<(), nfsstat3> {
        let mut state = self.state.write().map_err(|_| nfsstat3::NFS3ERR_IO)?;
        let mut next_state = state.clone();
        next_state
            .exclusive_verifiers
            .insert(path.to_owned(), verifier);
        self.persist_exclusive_verifiers(&next_state)?;
        *state = next_state;
        Ok(())
    }

    fn remove_exclusive_verifier(&self, path: &str) -> Result<(), nfsstat3> {
        let mut state = self.state.write().map_err(|_| nfsstat3::NFS3ERR_IO)?;
        let mut next_state = state.clone();
        next_state.exclusive_verifiers.remove(path);
        self.persist_exclusive_verifiers(&next_state)?;
        *state = next_state;
        Ok(())
    }

    fn exclusive_verifier(&self, path: &str) -> Result<Option<nfs::createverf3>, nfsstat3> {
        let state = self.state.read().map_err(|_| nfsstat3::NFS3ERR_IO)?;
        Ok(state.exclusive_verifiers.get(path).copied())
    }

    fn remove_path_locked(state: &mut NfsIdState, path: &str) -> Vec<u64> {
        let prefix = format!("{path}/");
        let mut ids = state
            .by_id
            .iter()
            .filter_map(|(id, node)| {
                if node.path == path || node.path.starts_with(&prefix) {
                    Some(*id)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        ids.sort_unstable();
        for id in &ids {
            if *id == ROOT_ID || *id == GITFILE_ID {
                continue;
            }
            if let Some(node) = state.by_id.remove(id) {
                state.by_path.remove(&node.path);
            }
        }
        state.exclusive_verifiers.retain(|verifier_path, _| {
            verifier_path != path && !verifier_path.starts_with(&prefix)
        });
        ids.into_iter()
            .filter(|id| *id != ROOT_ID && *id != GITFILE_ID)
            .collect()
    }

    fn rename_path(&self, old_path: &str, new_path: &str) -> Result<NfsRenameIds, nfsstat3> {
        let mut state = self.state.write().map_err(|_| nfsstat3::NFS3ERR_IO)?;
        let mut next_state = state.clone();
        let replaced = Self::remove_path_locked(&mut next_state, new_path);

        let old_prefix = format!("{old_path}/");
        let updates = next_state
            .by_id
            .iter()
            .filter_map(|(id, node)| {
                if node.path == old_path {
                    Some((*id, new_path.to_owned()))
                } else {
                    node.path
                        .strip_prefix(&old_prefix)
                        .map(|suffix| (*id, format!("{new_path}/{suffix}")))
                }
            })
            .collect::<Vec<_>>();
        let moved = updates.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let verifier_updates = next_state
            .exclusive_verifiers
            .iter()
            .filter_map(|(verifier_path, verifier)| {
                if verifier_path == old_path {
                    Some((verifier_path.clone(), new_path.to_owned(), *verifier))
                } else {
                    verifier_path.strip_prefix(&old_prefix).map(|suffix| {
                        (
                            verifier_path.clone(),
                            format!("{new_path}/{suffix}"),
                            *verifier,
                        )
                    })
                }
            })
            .collect::<Vec<_>>();

        for (id, moved_path) in updates {
            let Some(old_path) = next_state
                .by_id
                .get_mut(&id)
                .map(|node| std::mem::replace(&mut node.path, moved_path.clone()))
            else {
                continue;
            };
            next_state.by_path.remove(&old_path);
            next_state.by_path.insert(moved_path, id);
        }
        for (old_verifier_path, new_verifier_path, verifier) in verifier_updates {
            next_state.exclusive_verifiers.remove(&old_verifier_path);
            next_state
                .exclusive_verifiers
                .insert(new_verifier_path, verifier);
        }
        self.persist_exclusive_verifiers(&next_state)?;
        *state = next_state;
        Ok(NfsRenameIds { moved, replaced })
    }

    fn persist_exclusive_verifiers(&self, state: &NfsIdState) -> Result<(), nfsstat3> {
        let Some(path) = &self.exclusive_verifiers_path else {
            return Ok(());
        };
        persist_exclusive_verifiers(path, &state.exclusive_verifiers)
    }
}

fn load_exclusive_verifiers(path: &Path) -> HashMap<String, nfs::createverf3> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(error) => {
            warn!(
                path = %path.display(),
                error = %error,
                "failed to read NFS exclusive create verifier store"
            );
            return HashMap::new();
        }
    };

    let encoded = match serde_json::from_str::<BTreeMap<String, String>>(&content) {
        Ok(encoded) => encoded,
        Err(error) => {
            warn!(
                path = %path.display(),
                error = %error,
                "failed to parse NFS exclusive create verifier store"
            );
            return HashMap::new();
        }
    };

    encoded
        .into_iter()
        .filter_map(|(path, verifier)| {
            verifier_from_hex(&verifier).map(|verifier| (path, verifier))
        })
        .collect()
}

fn persist_exclusive_verifiers(
    path: &Path,
    verifiers: &HashMap<String, nfs::createverf3>,
) -> Result<(), nfsstat3> {
    let Some(parent) = path.parent() else {
        return Err(nfsstat3::NFS3ERR_IO);
    };
    std::fs::create_dir_all(parent).map_err(|error| {
        warn!(
            path = %parent.display(),
            error = %error,
            "failed to create NFS exclusive create verifier directory"
        );
        nfsstat3::NFS3ERR_IO
    })?;

    let encoded = verifiers
        .iter()
        .map(|(path, verifier)| (path.clone(), verifier_to_hex(*verifier)))
        .collect::<BTreeMap<_, _>>();
    let json = serde_json::to_vec_pretty(&encoded).map_err(|error| {
        warn!(error = %error, "failed to encode NFS exclusive create verifiers");
        nfsstat3::NFS3ERR_IO
    })?;

    let tmp_path = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = std::fs::File::create(&tmp_path).map_err(|error| {
        warn!(
            path = %tmp_path.display(),
            error = %error,
            "failed to create NFS exclusive create verifier temp file"
        );
        nfsstat3::NFS3ERR_IO
    })?;
    file.write_all(&json).map_err(|error| {
        warn!(
            path = %tmp_path.display(),
            error = %error,
            "failed to write NFS exclusive create verifier temp file"
        );
        nfsstat3::NFS3ERR_IO
    })?;
    file.sync_all().map_err(|error| {
        warn!(
            path = %tmp_path.display(),
            error = %error,
            "failed to sync NFS exclusive create verifier temp file"
        );
        nfsstat3::NFS3ERR_IO
    })?;
    drop(file);

    std::fs::rename(&tmp_path, path).map_err(|error| {
        warn!(
            from = %tmp_path.display(),
            to = %path.display(),
            error = %error,
            "failed to replace NFS exclusive create verifier store"
        );
        nfsstat3::NFS3ERR_IO
    })?;
    sync_verifier_parent_dir(parent).map_err(|error| {
        warn!(
            path = %parent.display(),
            error = %error,
            "failed to sync NFS exclusive create verifier directory"
        );
        nfsstat3::NFS3ERR_IO
    })
}

#[cfg(unix)]
fn sync_verifier_parent_dir(parent: &Path) -> std::io::Result<()> {
    std::fs::File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_verifier_parent_dir(_parent: &Path) -> std::io::Result<()> {
    Ok(())
}

fn verifier_to_hex(verifier: nfs::createverf3) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(verifier.0.len() * 2);
    for byte in verifier.0 {
        encoded.push(HEX[usize::from(byte >> 4)] as char);
        encoded.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    encoded
}

fn verifier_from_hex(encoded: &str) -> Option<nfs::createverf3> {
    let bytes = encoded.as_bytes();
    if bytes.len() != 16 {
        return None;
    }
    let mut verifier = [0u8; 8];
    for index in 0..8 {
        let high = decode_hex_nibble(bytes[index * 2])?;
        let low = decode_hex_nibble(bytes[index * 2 + 1])?;
        verifier[index] = (high << 4) | low;
    }
    Some(nfs::createverf3(verifier))
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone)]
struct NfsDirectoryCandidate {
    id: u64,
    name: String,
    path: Option<String>,
    node_type: NodeType,
    attr: Option<fattr3>,
}

struct CrabNfsDirIter {
    loader: NfsDirectoryPageLoader,
    dirid: u64,
    path: String,
    candidates: Arc<Vec<NfsDirectoryCandidate>>,
    index: usize,
    after_name: Option<String>,
    materialized_entries: usize,
    large_directory_recorded: bool,
}

struct NfsDirectoryPageLoader {
    resolver: Arc<FuseResolver>,
    engine: Arc<VfsEngine>,
    ids: Arc<NfsIdTable>,
    directory_pages: Arc<NfsDirectoryPageCache>,
    protocol_stats: Arc<NfsProtocolStats>,
    gitfile_attr: fattr3,
    uid: u32,
    gid: u32,
}

impl NfsDirectoryPageLoader {
    fn load_candidates(
        &self,
        dirid: u64,
        path: &str,
        after_name: Option<&str>,
        include_virtual_git: bool,
    ) -> Result<Arc<Vec<NfsDirectoryCandidate>>, nfsstat3> {
        let page_key = self.directory_pages.page_key(
            path,
            self.resolver.generation(),
            after_name,
            include_virtual_git,
        );
        let candidates = if let Some(candidates) = self.directory_pages.get(&page_key) {
            candidates
        } else {
            let mut candidates = Vec::with_capacity(NFS_DIRECTORY_PAGE_ENTRIES);
            if dirid == ROOT_ID && include_virtual_git {
                candidates.push(NfsDirectoryCandidate {
                    id: GITFILE_ID,
                    name: ".git".to_owned(),
                    path: None,
                    node_type: NodeType::File,
                    attr: Some(self.gitfile_attr.clone()),
                });
            }
            let remaining = NFS_DIRECTORY_PAGE_ENTRIES.saturating_sub(candidates.len());
            for entry in self
                .resolver
                .readdir_page(path, after_name, remaining)
                .map_err(to_nfs)?
            {
                let child_path = join_path(path, &entry.name);
                let id = self.ids.id_for_path(&child_path, entry.node_type)?;
                candidates.push(NfsDirectoryCandidate {
                    id,
                    name: entry.name,
                    path: Some(child_path),
                    node_type: entry.node_type,
                    attr: None,
                });
            }
            let candidates = Arc::new(candidates);
            self.directory_pages
                .insert(page_key, Arc::clone(&candidates));
            candidates
        };

        let prefetch_paths = candidates
            .iter()
            .filter_map(|candidate| {
                file_prefetch_path(candidate.path.as_deref(), candidate.node_type)
            })
            .collect::<Vec<_>>();
        let prefetch_error = if prefetch_paths.is_empty() {
            false
        } else if let Err(error) = self.engine.prefetch_dir(&prefetch_paths) {
            debug!(error = %error, "NFS directory page prefetch failed");
            true
        } else {
            false
        };
        self.protocol_stats.record_readdirplus_page(
            candidates.len(),
            prefetch_paths.len(),
            prefetch_error,
        );
        Ok(candidates)
    }

    fn attr_for_candidate(
        &self,
        candidate: &NfsDirectoryCandidate,
    ) -> Result<Option<fattr3>, nfsstat3> {
        if let Some(attr) = candidate.attr.clone() {
            return Ok(Some(attr));
        }
        let path = candidate.path.as_deref().ok_or(nfsstat3::NFS3ERR_IO)?;
        let view = self.resolver.capture_view();
        let node = self.resolver.resolve_path_in(&view, path).map_err(to_nfs)?;
        if matches!(
            node,
            ResolvedNode::Base(ref base)
                if base.node_type == NodeType::File
                    && base.size == 0
                    && base.object_oid.is_some()
        ) {
            return Ok(None);
        }
        let (mode, size, node_type, mtime) = view.attributes(&node);
        Ok(Some(make_nfs_attr(
            self.uid,
            self.gid,
            candidate.id,
            mode,
            size,
            node_type,
            mtime,
        )))
    }
}

impl ReadDirPlusIterator<FileHandleU64> for CrabNfsDirIter {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        loop {
            if let Some(candidate) = self.candidates.get(self.index) {
                self.index += 1;
                let attr = match self.loader.attr_for_candidate(candidate) {
                    Ok(attr) => attr,
                    Err(error) => return NextResult::Err(error),
                };
                if candidate.path.is_some() {
                    self.after_name = Some(candidate.name.clone());
                }
                self.loader
                    .protocol_stats
                    .record_readdirplus_entry(candidate.attr.is_none());
                return NextResult::Ok(DirEntryPlus {
                    fileid: candidate.id,
                    name: candidate.name.clone().into_bytes().into(),
                    cookie: candidate.id,
                    name_attributes: attr,
                    name_handle: Some(FileHandleU64::new(candidate.id)),
                });
            }

            if self.candidates.len() < NFS_DIRECTORY_PAGE_ENTRIES {
                return NextResult::Eof;
            }
            let next = match self.loader.load_candidates(
                self.dirid,
                &self.path,
                self.after_name.as_deref(),
                false,
            ) {
                Ok(next) => next,
                Err(error) => return NextResult::Err(error),
            };
            if next.is_empty() {
                return NextResult::Eof;
            }
            self.materialized_entries = self.materialized_entries.saturating_add(next.len());
            if !self.large_directory_recorded
                && self.materialized_entries >= NFS_LARGE_READDIRPLUS_ENTRY_THRESHOLD
            {
                self.loader.protocol_stats.record_large_readdirplus();
                self.large_directory_recorded = true;
            }
            self.candidates = next;
            self.index = 0;
        }
    }
}

fn readdirplus_cursor(
    ids: &NfsIdTable,
    dirid: u64,
    directory_path: &str,
    cookie: u64,
) -> (Option<String>, bool, bool) {
    if cookie == 0 {
        return (None, dirid == ROOT_ID, false);
    }
    if dirid == ROOT_ID && cookie == GITFILE_ID {
        return (None, false, false);
    }
    let Ok(path) = ids.path(cookie) else {
        return (None, dirid == ROOT_ID, true);
    };
    let (parent, name) = path
        .rsplit_once('/')
        .map_or(("", path.as_str()), |parts| parts);
    if parent != directory_path || name.is_empty() {
        return (None, dirid == ROOT_ID, true);
    }
    (Some(name.to_owned()), false, false)
}

fn make_nfs_attr(
    uid: u32,
    gid: u32,
    id: u64,
    mode: u32,
    size: u64,
    node_type: NodeType,
    mtime: i64,
) -> fattr3 {
    let time = unix_to_nfstime(mtime);
    fattr3 {
        type_: node_type_to_nfs(node_type),
        mode: mode & 0o7777,
        nlink: if node_type == NodeType::Dir { 2 } else { 1 },
        uid,
        gid,
        size,
        used: size.div_ceil(512) * 512,
        rdev: specdata3::default(),
        fsid: 0,
        fileid: id,
        atime: time,
        mtime: time,
        ctime: time,
    }
}

fn nfs_name<'a>(filename: &'a filename3<'_>) -> Result<&'a str, nfsstat3> {
    let bytes = filename.as_ref();
    if bytes.len() > NFS_MAX_COMPONENT_BYTES {
        return Err(nfsstat3::NFS3ERR_NAMETOOLONG);
    }
    if bytes.contains(&0) {
        return Err(nfsstat3::NFS3ERR_INVAL);
    }
    let name = std::str::from_utf8(bytes).map_err(|_| nfsstat3::NFS3ERR_INVAL)?;
    if name.is_empty() || name.contains('/') {
        return Err(nfsstat3::NFS3ERR_INVAL);
    }
    Ok(name)
}

fn nfs_child_name<'a>(filename: &'a filename3<'_>) -> Result<&'a str, nfsstat3> {
    let name = nfs_name(filename)?;
    if name == "." || name == ".." {
        return Err(nfsstat3::NFS3ERR_INVAL);
    }
    Ok(name)
}

fn nfs_symlink_target<'a>(symlink: &'a nfspath3<'_>) -> Result<&'a str, nfsstat3> {
    let bytes = symlink.as_ref();
    if bytes.len() > NFS_MAX_PATH_BYTES {
        return Err(nfsstat3::NFS3ERR_NAMETOOLONG);
    }
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(nfsstat3::NFS3ERR_INVAL);
    }
    std::str::from_utf8(bytes).map_err(|_| nfsstat3::NFS3ERR_INVAL)
}

fn ensure_mutable_child(parent_id: u64, name: &str) -> Result<(), nfsstat3> {
    if parent_id == ROOT_ID && name == ".git" {
        return Err(nfsstat3::NFS3ERR_ROFS);
    }
    Ok(())
}

fn ensure_path_absent(
    result: std::result::Result<ResolvedNode, CrabError>,
) -> Result<(), nfsstat3> {
    match result {
        Ok(_) => Err(nfsstat3::NFS3ERR_EXIST),
        Err(CrabError::NotFound { .. }) => Ok(()),
        Err(error) => Err(to_nfs(error)),
    }
}

fn ensure_regular_file_for_read(node_type: NodeType) -> Result<(), nfsstat3> {
    match node_type {
        NodeType::File => Ok(()),
        NodeType::Dir => Err(nfsstat3::NFS3ERR_ISDIR),
        NodeType::Symlink => Err(nfsstat3::NFS3ERR_INVAL),
    }
}

fn ensure_regular_file_for_write(node_type: NodeType) -> Result<(), nfsstat3> {
    match node_type {
        NodeType::File => Ok(()),
        NodeType::Dir | NodeType::Symlink => Err(nfsstat3::NFS3ERR_INVAL),
    }
}

fn validate_setattr_target(node_type: NodeType, attr: &sattr3) -> Result<(), nfsstat3> {
    if attr.size.is_some() && node_type != NodeType::File {
        return Err(nfsstat3::NFS3ERR_ISDIR);
    }
    Ok(())
}

fn ensure_setattr_supported(attr: &sattr3) -> Result<(), nfsstat3> {
    if attr.uid.is_some() || attr.gid.is_some() {
        return Err(nfsstat3::NFS3ERR_ROFS);
    }
    Ok(())
}

fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_path(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn path_is_at_or_under(path: &str, subtree: &str) -> bool {
    if subtree.is_empty() || path == subtree {
        return true;
    }
    path.strip_prefix(subtree)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

fn path_and_ancestors(path: &str) -> Vec<&str> {
    let mut ancestors = vec![path];
    let mut current = path;
    while let Some((parent, _name)) = current.rsplit_once('/') {
        ancestors.push(parent);
        current = parent;
    }
    if !path.is_empty() {
        ancestors.push("");
    }
    ancestors
}

fn file_prefetch_path(path: Option<&str>, node_type: NodeType) -> Option<String> {
    if node_type != NodeType::File {
        return None;
    }
    path.map(str::to_owned)
}

fn read_reached_eof(
    offset: u64,
    returned_len: usize,
    requested_count: u32,
    known_size: Option<u64>,
) -> bool {
    if returned_len < requested_count as usize {
        return true;
    }
    let Some(size) = known_size else {
        return false;
    };
    let returned_len = u64::try_from(returned_len).unwrap_or(u64::MAX);
    offset.saturating_add(returned_len) >= size
}

fn node_type_to_nfs(node_type: NodeType) -> ftype3 {
    match node_type {
        NodeType::File => ftype3::NF3REG,
        NodeType::Dir => ftype3::NF3DIR,
        NodeType::Symlink => ftype3::NF3LNK,
    }
}

fn unix_to_nfstime(secs: i64) -> nfstime3 {
    nfstime3 {
        seconds: u32::try_from(secs.max(0)).unwrap_or(u32::MAX),
        nseconds: 0,
    }
}

fn nfstime_to_nanos(time: nfstime3) -> i64 {
    i64::from(time.seconds)
        .saturating_mul(1_000_000_000)
        .saturating_add(i64::from(time.nseconds))
}

fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
        })
}

fn to_nfs(error: CrabError) -> nfsstat3 {
    let status = nfs_status_for_error(&error);
    if should_log_nfs_error(&error) {
        warn!(error = %error, "NFS adapter operation failed");
    }
    status
}

fn should_log_nfs_error(error: &CrabError) -> bool {
    !matches!(
        error,
        CrabError::NotFound { .. } | CrabError::Forbidden { .. } | CrabError::Io(_)
    )
}

fn nfs_status_for_error(error: &CrabError) -> nfsstat3 {
    match error {
        CrabError::NotFound { .. } => nfsstat3::NFS3ERR_NOENT,
        CrabError::Forbidden { path } if path.starts_with("directory not empty:") => {
            nfsstat3::NFS3ERR_NOTEMPTY
        }
        CrabError::Forbidden { .. } => nfsstat3::NFS3ERR_ROFS,
        CrabError::Io(error) => io_error_to_nfs(error),
        _ => nfsstat3::NFS3ERR_IO,
    }
}

fn io_error_to_nfs(error: &std::io::Error) -> nfsstat3 {
    #[cfg(unix)]
    if let Some(errno) = error.raw_os_error() {
        match errno {
            libc::ENOENT => return nfsstat3::NFS3ERR_NOENT,
            libc::EIO => return nfsstat3::NFS3ERR_IO,
            libc::EACCES | libc::EPERM => return nfsstat3::NFS3ERR_ACCES,
            libc::EEXIST => return nfsstat3::NFS3ERR_EXIST,
            libc::ENOTDIR => return nfsstat3::NFS3ERR_NOTDIR,
            libc::EISDIR => return nfsstat3::NFS3ERR_ISDIR,
            libc::EINVAL => return nfsstat3::NFS3ERR_INVAL,
            libc::EROFS => return nfsstat3::NFS3ERR_ROFS,
            libc::ENOTEMPTY => return nfsstat3::NFS3ERR_NOTEMPTY,
            libc::ENOSPC => return nfsstat3::NFS3ERR_NOSPC,
            libc::EBADF => return nfsstat3::NFS3ERR_STALE,
            _ => {}
        }
    }

    match error.kind() {
        std::io::ErrorKind::NotFound => nfsstat3::NFS3ERR_NOENT,
        std::io::ErrorKind::PermissionDenied => nfsstat3::NFS3ERR_ACCES,
        std::io::ErrorKind::AlreadyExists => nfsstat3::NFS3ERR_EXIST,
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidData => {
            nfsstat3::NFS3ERR_INVAL
        }
        _ => nfsstat3::NFS3ERR_IO,
    }
}

fn current_ids() -> (u32, u32) {
    #[cfg(unix)]
    {
        // SAFETY: getuid/getgid are side-effect-free libc calls.
        (unsafe { libc::getuid() }, unsafe { libc::getgid() })
    }
    #[cfg(not(unix))]
    {
        (0, 0)
    }
}

#[cfg(test)]
#[expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "test setup and assertions reject unexpected errors and variants"
)]
#[path = "nfs_tests.rs"]
mod tests;
