//! Selected dependency closure from captured checkpoint and run roots.
use super::*;
use crate::capsule_protocol::RunCatalogSource;
use crate::capsule_protocol::pointer::object::{CatalogPages, shard_from_rows, xorb_from_rows};
use crate::capsule_protocol::run::catalog::{CatalogOrigin, CatalogValue};
use crate::pages::{PageCache, PageWork};
use crab_storage::{PendingObjects, Store};
use futures_util::StreamExt;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;

const QUERY_KEY_BYTES: u64 = 96;

/// Snapshot-bound catalog queries with one cache and aggregate byte budget.
///
/// The owner retains the captured objects against GC. Missing keys return an
/// empty selection; missing pages and conflicting dependencies return errors.
#[derive(Debug)]
pub struct PointerCatalogLookup {
    checkpoint: Option<Arc<CatalogPages>>,
    runs: Vec<RunCatalogSource>,
    ranks: BTreeMap<String, usize>,
    /// Accepted runs that the origin may lack.
    pending: Option<PendingObjects>,
    cache: PageCache,
    maximum: u64,
}

impl PointerCatalogLookup {
    pub(in crate::capsule_protocol) fn checkpoint(pages: Arc<CatalogPages>, maximum: u64) -> Self {
        Self {
            checkpoint: Some(pages),
            runs: Vec::new(),
            ranks: BTreeMap::new(),
            pending: None,
            cache: PageCache::default(),
            maximum,
        }
    }

    /// Start a lookup for a captured view that has no checkpoint catalog.
    #[must_use]
    pub fn empty(maximum: u64) -> Self {
        Self {
            checkpoint: None,
            runs: Vec::new(),
            ranks: BTreeMap::new(),
            pending: None,
            cache: PageCache::default(),
            maximum,
        }
    }

    /// Return the selected logical capsules not covered by the checkpoint catalog.
    #[must_use]
    pub fn pending_capsule_count(&self) -> usize {
        self.ranks.len()
    }

    /// Capture physical runs and the exact selected logical-capsule publication order.
    ///
    /// Unselected occurrences contribute neither file precedence nor conflicts.
    pub fn with_run_sources(
        mut self,
        runs: Vec<RunCatalogSource>,
        order: &[String],
    ) -> Result<Self> {
        if !self.runs.is_empty() || !self.ranks.is_empty() {
            return Err(corrupt("run catalog sources have already been captured"));
        }
        for (index, hash) in order.iter().enumerate() {
            crate::validation::validate_content_hash(
                hash,
                "catalog capsule",
                "capsule-protocol pointer catalog",
            )?;
            if self.ranks.insert(hash.clone(), index + 1).is_some() {
                return Err(corrupt("selected catalog capsules are not unique"));
            }
        }
        self.runs = runs;
        Ok(self)
    }

    /// Read captured runs from `pending` before the store of each query.
    #[must_use]
    pub fn with_pending_objects(mut self, pending: Option<PendingObjects>) -> Self {
        self.pending = pending;
        self
    }

    fn readable<'a>(&self, store: &'a Store) -> Cow<'a, Store> {
        match &self.pending {
            Some(pending) => Cow::Owned(store.clone().with_pending_objects(pending.clone())),
            None => Cow::Borrowed(store),
        }
    }

    pub(in crate::capsule_protocol) fn retained_members(
        &self,
    ) -> Result<BTreeMap<object_store::path::Path, BTreeMap<String, u64>>> {
        let mut selected = BTreeMap::new();
        for run in &self.runs {
            let (path, members) = run.retained_members(&self.ranks);
            if !members.is_empty() && selected.insert(path.clone(), members).is_some() {
                return Err(corrupt("captured catalog repeats a physical run"));
            }
        }
        Ok(selected)
    }

    fn work(&self) -> PageWork {
        PageWork::new(self.maximum, 0)
    }

    pub(in crate::capsule_protocol) async fn has_rows(
        &self,
        store: &Store,
        kind: Kind,
        hashes: &[String],
        work: &mut PageWork,
    ) -> Result<bool> {
        let hashes = requested(hashes, work)?;
        if hashes.is_empty() {
            return Ok(false);
        }
        Ok(self
            .rows(store, kind, &keys(&hashes)?, work)
            .await?
            .iter()
            .any(|rows| !rows.is_empty()))
    }

    /// Report whether any captured source holds a literal row for these blobs.
    pub(in crate::capsule_protocol) async fn has_literal_rows(
        &self,
        store: &Store,
        oids: &[String],
        work: &mut PageWork,
    ) -> Result<bool> {
        let keys = literal_keys(oids, work)?.into_values().collect::<Vec<_>>();
        if keys.is_empty() {
            return Ok(false);
        }
        Ok(self
            .rows(store, Kind::CatalogLiterals, &keys, work)
            .await?
            .iter()
            .any(|rows| !rows.is_empty()))
    }

    pub(in crate::capsule_protocol) async fn query_with_work(
        &self,
        store: &Store,
        kind: Kind,
        hashes: &[String],
        work: &mut PageWork,
    ) -> Result<PointerCatalog> {
        match kind {
            Kind::CatalogFiles => {
                self.dependencies_with_work(store, hashes, &[], &[], work)
                    .await
            }
            Kind::CatalogChunks => self.chunks_with_work(store, hashes, work).await,
            Kind::CatalogXorbs => {
                let hashes = requested(hashes, work)?;
                self.selected_xorbs(store, &hashes, work).await
            }
            _ => Err(corrupt("unsupported publication catalog query")),
        }
    }

    async fn rows(
        &self,
        store: &Store,
        kind: Kind,
        keys: &[Vec<u8>],
        work: &mut PageWork,
    ) -> Result<Vec<Vec<CatalogValue>>> {
        let store = &*self.readable(store);
        let mut output = (0..keys.len()).map(|_| Vec::new()).collect::<Vec<_>>();
        if let Some(source) = &self.checkpoint {
            let rows = source.rows(store, kind, keys, work).await?;
            let origin = Arc::new(CatalogOrigin::Object(source.clone()));
            for (result, row) in output.iter_mut().zip(rows) {
                if let Some(bytes) = row {
                    result.push(CatalogValue {
                        origin: origin.clone(),
                        bytes,
                        identity: None,
                        rank: 0,
                    });
                }
            }
        }
        // Source rows retain publication order and one admission budget. Large
        // key sets bound transient vectors; index items keep shared hydration
        // futures Send while independent source reads overlap.
        let concurrency = (self.maximum
            / (keys.len() as u64).saturating_mul(QUERY_KEY_BYTES).max(1))
        .clamp(1, 32) as usize;
        let shared = work.clone();
        let mut reads = futures_util::stream::iter(0..self.runs.len())
            .map(|index| {
                let mut work = shared.clone();
                async move {
                    let run = &self.runs[index];
                    run.lookup(
                        store,
                        &self.cache,
                        index + 1,
                        &self.ranks,
                        kind,
                        keys,
                        &mut work,
                    )
                    .await
                }
            })
            .buffered(concurrency);
        while let Some(rows) = reads.next().await {
            let rows = rows?;
            for (result, rows) in output.iter_mut().zip(rows) {
                result.extend(rows);
            }
        }
        Ok(output)
    }

    async fn scan(
        &self,
        store: &Store,
        origin: &CatalogOrigin,
        root: Option<&PageRef>,
        kind: Kind,
        work: &mut PageWork,
    ) -> Result<Rows> {
        let Some(root) = root else {
            return Ok(Vec::new());
        };
        let CatalogOrigin::Pack { path, range, layer } = origin else {
            return Err(corrupt(
                "offset scan requested for an object-backed catalog",
            ));
        };
        let store = &*self.readable(store);
        self.cache
            .scan(store, path, *layer, range.clone(), root, kind, work)
            .await
    }

    async fn selected_xorbs(
        &self,
        store: &Store,
        hashes: &BTreeSet<String>,
        work: &mut PageWork,
    ) -> Result<PointerCatalog> {
        let keys = keys(hashes)?;
        let rows = self.rows(store, Kind::CatalogXorbs, &keys, work).await?;
        let mut catalog = PointerCatalog::new();
        for (hash, row) in hashes.iter().zip(rows) {
            for value in row {
                let entry = match value.origin.as_ref() {
                    CatalogOrigin::Object(source) => source.xorb(store, &value.bytes, work).await?,
                    CatalogOrigin::Pack { .. } => {
                        let row: XorbRow = from_json(&value.bytes)?;
                        let chunks = self
                            .scan(
                                store,
                                &value.origin,
                                Some(&row.chunks),
                                Kind::CatalogXorbChunks,
                                work,
                            )
                            .await?;
                        xorb_from_rows(row.encoded_size, row.body_digest, chunks)?
                    }
                };
                verify_identity(&value, Kind::CatalogXorbs, &json(&entry)?)?;
                catalog.insert_xorb(hash.clone(), entry)?;
            }
        }
        catalog.validate(true, true)?;
        Ok(catalog)
    }

    /// Enumerate xorb keys contributed by the selected logical publications.
    ///
    /// The owner retains the capture. This reads the xorb directories of runs
    /// with matching members and leaves checkpoint pages and recipes cold.
    /// Resolve the keys through this same capture before using their descriptors.
    pub async fn member_xorb_keys(
        &self,
        store: &Store,
        members: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        if !members.iter().all(|hash| self.ranks.contains_key(hash)) {
            return Err(corrupt(
                "xorb enumeration requested an unselected publication",
            ));
        }
        let store = &*self.readable(store);
        let mut keys = BTreeSet::new();
        let mut work = self.work();
        for (index, run) in self.runs.iter().enumerate() {
            for key in run
                .member_xorb_keys(store, &self.cache, index + 1, members, &mut work)
                .await?
            {
                keys.insert(hex(&key)?);
            }
        }
        Ok(keys)
    }

    /// Select xorb descriptors without decoding unrelated catalog records.
    pub async fn xorbs(&self, store: &Store, hashes: &[String]) -> Result<PointerCatalog> {
        let mut work = self.work();
        let hashes = requested(hashes, &mut work)?;
        self.selected_xorbs(store, &hashes, &mut work).await
    }

    /// Select requested files and their complete shard/xorb dependency closure.
    pub async fn files(&self, store: &Store, hashes: &[String]) -> Result<PointerCatalog> {
        self.dependencies(store, hashes, &[], &[]).await
    }

    #[cfg(feature = "file-index-reader")]
    pub(crate) async fn files_for_lookup(
        &self,
        store: &Store,
        hashes: &[String],
        cached_files: usize,
    ) -> Result<PointerCatalog> {
        self.dependencies_with_admission(store, hashes, &[], &[], cached_files)
            .await
    }

    /// Select files and explicit shard/xorb identities with their complete closure.
    ///
    /// All keys and dependency pages share one query budget. Absent requested
    /// identities are misses; a present file or shard with missing dependencies fails.
    pub async fn dependencies(
        &self,
        store: &Store,
        files: &[String],
        shards: &[String],
        xorbs: &[String],
    ) -> Result<PointerCatalog> {
        self.dependencies_with_admission(store, files, shards, xorbs, 0)
            .await
    }

    async fn dependencies_with_admission(
        &self,
        store: &Store,
        files: &[String],
        shards: &[String],
        xorbs: &[String],
        cached_files: usize,
    ) -> Result<PointerCatalog> {
        let mut work = self.work();
        // Cached bindings skip page decoding, not the aggregate input budget.
        work.admit_bytes((cached_files as u64).saturating_mul(QUERY_KEY_BYTES))?;
        self.dependencies_with_work(store, files, shards, xorbs, &mut work)
            .await
    }

    async fn dependencies_with_work(
        &self,
        store: &Store,
        files: &[String],
        shards: &[String],
        xorbs: &[String],
        work: &mut PageWork,
    ) -> Result<PointerCatalog> {
        let hashes = requested(files, work)?;
        let mut shards = requested(shards, work)?;
        let xorbs = requested(xorbs, work)?;
        if hashes.is_empty() && shards.is_empty() && xorbs.is_empty() {
            return Ok(PointerCatalog::new());
        }
        let rows = self
            .rows(store, Kind::CatalogFiles, &keys(&hashes)?, work)
            .await?;
        let mut catalog = PointerCatalog::new();
        for (hash, row) in hashes.iter().zip(rows) {
            let mut selected: Option<(usize, FileCatalogEntry)> = None;
            for value in row {
                verify_identity(&value, Kind::CatalogFiles, &value.bytes)?;
                if value.bytes.len() != 40 {
                    return Err(corrupt("catalog file row has an invalid byte length"));
                }
                let size = u64::from_be_bytes(
                    value.bytes[..8]
                        .try_into()
                        .map_err(|_| corrupt("file size is truncated"))?,
                );
                let entry = FileCatalogEntry::new(size, hex(&value.bytes[8..])?);
                if let Some((rank, old)) = &selected
                    && (old.size != entry.size || (*rank == value.rank && old != &entry))
                {
                    return Err(corrupt("file has conflicting declared sizes or ordering"));
                }
                if selected.as_ref().is_none_or(|(rank, _)| *rank < value.rank) {
                    selected = Some((value.rank, entry));
                }
            }
            let selected = selected.map(|(_, entry)| entry);
            if let Some(entry) = selected {
                shards.insert(entry.shard_hash.clone());
                catalog.insert_file(hash.clone(), entry)?;
            }
        }
        let selected = self.selected_shards(store, &shards, work).await?;
        for (hash, entry) in selected.shards {
            catalog.insert_shard(hash, entry)?;
        }
        for (hash, entry) in selected.xorbs {
            catalog.insert_xorb(hash, entry)?;
        }
        let selected = self.selected_xorbs(store, &xorbs, work).await?;
        for (hash, entry) in selected.xorbs {
            catalog.insert_xorb(hash, entry)?;
        }
        catalog.validate(true, true)?;
        Ok(catalog)
    }

    /// Select requested shard roots and their complete authenticated xorb closures.
    pub async fn shards(&self, store: &Store, hashes: &[String]) -> Result<PointerCatalog> {
        let mut work = self.work();
        let hashes = requested(hashes, &mut work)?;
        self.selected_shards(store, &hashes, &mut work).await
    }

    async fn selected_shards(
        &self,
        store: &Store,
        shards: &BTreeSet<String>,
        work: &mut PageWork,
    ) -> Result<PointerCatalog> {
        let mut catalog = PointerCatalog::new();
        let rows = self
            .rows(store, Kind::CatalogShards, &keys(shards)?, work)
            .await?;
        let mut xorbs = BTreeSet::new();
        for (hash, row) in shards.iter().zip(rows) {
            for value in row {
                let entry = match value.origin.as_ref() {
                    CatalogOrigin::Object(source) => {
                        source.shard(store, &value.bytes, work).await?
                    }
                    CatalogOrigin::Pack { .. } => {
                        let row: ShardRow = from_json(&value.bytes)?;
                        let closure = self
                            .scan(
                                store,
                                &value.origin,
                                row.xorbs.as_ref(),
                                Kind::CatalogShardXorbs,
                                work,
                            )
                            .await?;
                        shard_from_rows(row.encoded_size, closure)?
                    }
                };
                verify_identity(&value, Kind::CatalogShards, &json(&entry)?)?;
                catalog.insert_shard(hash.clone(), entry)?;
            }
            let Some(entry) = catalog.shards.get(hash) else {
                continue;
            };
            xorbs.extend(entry.xorb_hashes.iter().cloned());
        }
        let selected = self.selected_xorbs(store, &xorbs, work).await?;
        for (hash, entry) in selected.xorbs {
            catalog.insert_xorb(hash, entry)?;
        }
        catalog.validate(true, true)?;
        Ok(catalog)
    }

    /// Enumerate literal intent without materializing native file or payload recipes.
    pub async fn all_literals(&self, store: &Store) -> Result<BTreeMap<String, u64>> {
        let store = &*self.readable(store);
        let mut work = self.work();
        let mut keys = BTreeSet::new();
        if let Some(source) = &self.checkpoint {
            source.open(store, &mut work).await?;
            for (key, _) in source
                .pages
                .scan(
                    store,
                    source.root(Kind::CatalogLiterals)?,
                    Kind::CatalogLiterals,
                    &mut work,
                )
                .await?
            {
                keys.insert(blob_hex(&key)?);
            }
        }
        for (index, source) in self.runs.iter().enumerate() {
            for key in source
                .literal_keys(store, &self.cache, index + 1, &self.ranks, &mut work)
                .await?
            {
                keys.insert(blob_hex(&key)?);
            }
        }
        self.literals_with_work(store, &keys.into_iter().collect::<Vec<_>>(), &mut work)
            .await
    }

    /// Select immutable literal-blob evidence from the captured checkpoint and deltas.
    pub async fn literals(&self, store: &Store, oids: &[String]) -> Result<BTreeMap<String, u64>> {
        self.literals_with_work(store, oids, &mut self.work()).await
    }

    async fn literals_with_work(
        &self,
        store: &Store,
        oids: &[String],
        work: &mut PageWork,
    ) -> Result<BTreeMap<String, u64>> {
        let requested = literal_keys(oids, work)?;
        let keys = requested.values().cloned().collect::<Vec<_>>();
        let rows = self.rows(store, Kind::CatalogLiterals, &keys, work).await?;
        let mut output = BTreeMap::new();
        for ((oid, _), values) in requested.into_iter().zip(rows) {
            for value in values {
                let size = literal_size(&value.bytes)?;
                verify_identity(&value, Kind::CatalogLiterals, &value.bytes)?;
                if output
                    .insert(oid.clone(), size)
                    .is_some_and(|previous| previous != size)
                {
                    return Err(corrupt("literal blob has conflicting sizes"));
                }
            }
        }
        Ok(output)
    }

    /// Select the lowest-xorb placement for each requested chunk and its xorb closure.
    ///
    /// The selected xorb's ordered recipe must agree with the reverse index.
    pub async fn chunks(&self, store: &Store, hashes: &[String]) -> Result<PointerCatalog> {
        let mut work = self.work();
        self.chunks_with_work(store, hashes, &mut work).await
    }

    async fn chunks_with_work(
        &self,
        store: &Store,
        hashes: &[String],
        work: &mut PageWork,
    ) -> Result<PointerCatalog> {
        let hashes = requested(hashes, work)?;
        let rows = self
            .rows(store, Kind::CatalogChunks, &keys(&hashes)?, work)
            .await?;
        let mut selected = BTreeMap::new();
        for (hash, row) in hashes.iter().zip(rows) {
            for row in row {
                verify_identity(&row, Kind::CatalogChunks, &row.bytes)?;
                let value = row.bytes;
                if value.len() != 40 {
                    return Err(corrupt(
                        "catalog chunk placement has an invalid byte length",
                    ));
                }
                let xorb = hex(&value[..32])?;
                let index = u32::from_be_bytes(
                    value[32..36]
                        .try_into()
                        .map_err(|_| corrupt("chunk position is truncated"))?,
                );
                let size = u32::from_be_bytes(
                    value[36..]
                        .try_into()
                        .map_err(|_| corrupt("chunk size is truncated"))?,
                );
                let candidate = (xorb, index, size);
                let placement = selected
                    .entry(hash.clone())
                    .or_insert_with(|| candidate.clone());
                if candidate < *placement {
                    *placement = candidate;
                }
            }
        }
        let xorbs = selected.values().map(|(xorb, _, _)| xorb.clone()).collect();
        let catalog = self.selected_xorbs(store, &xorbs, work).await?;
        for (hash, (xorb, index, size)) in selected {
            let entry = catalog
                .xorbs
                .get(&xorb)
                .ok_or_else(|| corrupt("chunk placement references an absent xorb"))?;
            let chunk = entry
                .chunks
                .get(index as usize)
                .ok_or_else(|| corrupt("chunk placement references an absent xorb position"))?;
            let first = entry.chunks.iter().position(|chunk| chunk.hash == hash);
            if chunk.hash != hash
                || chunk.uncompressed_size != size
                || first != Some(index as usize)
            {
                return Err(corrupt("chunk placement differs from its xorb recipe"));
            }
        }
        Ok(catalog)
    }
}

fn keys(hashes: &BTreeSet<String>) -> Result<Vec<Vec<u8>>> {
    hashes
        .iter()
        .map(|value| hash(value).map(|key| key.to_vec()))
        .collect()
}

fn literal_keys(oids: &[String], work: &mut PageWork) -> Result<BTreeMap<String, Vec<u8>>> {
    work.admit_bytes((oids.len() as u64).saturating_mul(QUERY_KEY_BYTES))?;
    oids.iter()
        .map(|oid| Ok((oid.clone(), blob_key(oid)?.to_vec())))
        .collect()
}

fn requested(hashes: &[String], work: &mut PageWork) -> Result<BTreeSet<String>> {
    work.admit_bytes((hashes.len() as u64).saturating_mul(QUERY_KEY_BYTES))?;
    for value in hashes {
        hash(value)?;
    }
    Ok(hashes.iter().cloned().collect())
}

fn verify_identity(value: &CatalogValue, kind: Kind, normalized: &[u8]) -> Result<()> {
    if value
        .identity
        .is_some_and(|identity| identity != semantic_identity(kind, normalized))
    {
        return Err(corrupt(
            "run catalog value differs from its semantic commitment",
        ));
    }
    Ok(())
}
