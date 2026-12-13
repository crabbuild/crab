use std::borrow::Cow;
use std::future::Future;
use std::io::Write;

use crab_metadata::capsule_protocol::{
    PointerCatalogCounts, PointerCatalogInspection, PointerCatalogObject,
};
use crab_storage::{StorageError, Store, StoreLayout};
use crab_types::replication::ReplicaConfig;
use crab_xet::{
    shard_parse::{extract_chunk_entries_from_reader, strip_bloom_trailer},
    xorb::format::MerkleHash,
};

use crate::{ReadError, Result};

const READ_ROUTING_POLICY_KEY: &str = "read.routing.policy";

/// Default time that replica readiness may trust cached probe results.
pub const DEFAULT_READINESS_CACHE_TTL_MS: u64 = 300_000;

/// Operator policy for selecting the read source for replica-aware operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ReadRoutingPolicy {
    #[default]
    PreferLocal,
    PreferPrimary,
    ReadDisabled,
    ReplicaName(String),
}

impl ReadRoutingPolicy {
    /// Parse an operator-provided replica read policy.
    pub fn parse(value: &str) -> Result<Self> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("prefer-local")
            || trimmed.eq_ignore_ascii_case("local")
            || trimmed.eq_ignore_ascii_case("auto")
        {
            return Ok(Self::PreferLocal);
        }
        if trimmed.eq_ignore_ascii_case("prefer-primary") || trimmed.eq_ignore_ascii_case("primary")
        {
            return Ok(Self::PreferPrimary);
        }
        if trimmed.eq_ignore_ascii_case("read-disabled") || trimmed.eq_ignore_ascii_case("disabled")
        {
            return Ok(Self::ReadDisabled);
        }
        if let Some(name) = trimmed
            .strip_prefix("replica:")
            .or_else(|| trimmed.strip_prefix("replica-name:"))
        {
            if name.is_empty() {
                return Err(ReadError::Configuration {
                    key: READ_ROUTING_POLICY_KEY.into(),
                    origin: "replica read policy requires a replica name after replica:".into(),
                });
            }
            return Ok(Self::ReplicaName(name.to_owned()));
        }

        Err(ReadError::Configuration {
            key: READ_ROUTING_POLICY_KEY.into(),
            origin: format!(
                "unsupported replica read policy {trimmed}; expected prefer-local, prefer-primary, read-disabled, or replica:<name>"
            ),
        })
    }
}

/// Replica candidate considered by read-source policy selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadReplicaCandidate<T> {
    name: String,
    read_enabled: bool,
    target: T,
}

impl<T> ReadReplicaCandidate<T> {
    /// Creates a replica candidate with the name and read-enabled flag used by
    /// operator policy.
    pub fn new(name: impl Into<String>, read_enabled: bool, target: T) -> Self {
        Self {
            name: name.into(),
            read_enabled,
            target,
        }
    }
}

impl ReadReplicaCandidate<ReplicaConfig> {
    /// Creates a read candidate whose target is the owned persisted replica config.
    #[must_use]
    pub fn from_replica_config(replica: ReplicaConfig) -> Self {
        let name = replica.name.clone();
        let read_enabled = replica.read;
        Self::new(name, read_enabled, replica)
    }
}

impl<'a> ReadReplicaCandidate<&'a ReplicaConfig> {
    /// Creates a read candidate whose target is a borrowed persisted replica config.
    #[must_use]
    pub fn from_replica_config_ref(replica: &'a ReplicaConfig) -> Self {
        Self::new(replica.name.clone(), replica.read, replica)
    }
}

/// Selects the replicas that a read operation should consider for the policy.
pub fn select_read_replicas<T, I>(replicas: I, policy: &ReadRoutingPolicy) -> Result<Vec<T>>
where
    I: IntoIterator<Item = ReadReplicaCandidate<T>>,
{
    let replicas = replicas.into_iter().collect::<Vec<_>>();
    match policy {
        ReadRoutingPolicy::PreferLocal => Ok(replicas
            .into_iter()
            .filter(|replica| replica.read_enabled)
            .map(|replica| replica.target)
            .collect()),
        ReadRoutingPolicy::ReplicaName(name) => {
            let Some(replica) = replicas.into_iter().find(|replica| replica.name == *name) else {
                return Err(ReadError::Configuration {
                    key: "replication.replicas".into(),
                    origin: format!("replica {name} is not configured"),
                });
            };
            if !replica.read_enabled {
                return Err(ReadError::Configuration {
                    key: "replication.replicas.read".into(),
                    origin: format!(
                        "replica {name} is disabled for read routing; enable it before forcing reads to that replica"
                    ),
                });
            }
            Ok(vec![replica.target])
        }
        ReadRoutingPolicy::PreferPrimary | ReadRoutingPolicy::ReadDisabled => Ok(Vec::new()),
    }
}

/// Replica selected as ready for a read operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyReadReplica<T> {
    pub name: String,
    pub repo_prefix: String,
    pub target: T,
    pub primary_generation: Option<u64>,
    pub replica_generation: Option<u64>,
}

/// Replica that was considered but could not serve the read operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadReplicaFallback<T> {
    pub name: String,
    pub repo_prefix: String,
    pub target: T,
    pub primary_generation: Option<u64>,
    pub replica_generation: Option<u64>,
    pub reason: Option<String>,
}

/// Controls whether replica readiness may trust local cache state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadinessCheckOptions {
    pub bypass_cache: bool,
    pub cache_ttl_ms: u64,
    pub max_object_probes: Option<u64>,
}

impl Default for ReadinessCheckOptions {
    fn default() -> Self {
        Self {
            bypass_cache: false,
            cache_ttl_ms: DEFAULT_READINESS_CACHE_TTL_MS,
            max_object_probes: None,
        }
    }
}

impl ReadinessCheckOptions {
    #[must_use]
    pub fn deep() -> Self {
        Self {
            bypass_cache: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn sampled(max_object_probes: u64) -> Self {
        Self {
            bypass_cache: true,
            max_object_probes: Some(max_object_probes),
            ..Self::default()
        }
    }
}

/// Counts remote object reads and existence probes performed during a replica
/// readiness check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadinessProbeStats {
    pub object_probe_count: u64,
    pub object_read_count: u64,
}

/// Object-level readiness proof for one replica against a primary view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadReplicaReadiness {
    pub primary_generation: u64,
    pub replica_generation: Option<u64>,
    pub primary_state_digest: Option<String>,
    pub replica_state_digest: Option<String>,
    pub ready: bool,
    pub lag_generations: Option<u64>,
    pub reason: Option<String>,
    pub stats: ReadinessProbeStats,
}

impl ReadReplicaReadiness {
    fn ready(primary_generation: u64, replica_generation: u64, stats: ReadinessProbeStats) -> Self {
        Self {
            primary_generation,
            replica_generation: Some(replica_generation),
            primary_state_digest: None,
            replica_state_digest: None,
            ready: true,
            lag_generations: Some(primary_generation.saturating_sub(replica_generation)),
            reason: None,
            stats,
        }
    }

    fn not_ready(
        primary_generation: u64,
        replica_generation: Option<u64>,
        reason: impl Into<String>,
        stats: ReadinessProbeStats,
    ) -> Self {
        Self {
            primary_generation,
            replica_generation,
            primary_state_digest: None,
            replica_state_digest: None,
            ready: false,
            lag_generations: replica_generation
                .map(|replica_generation| primary_generation.saturating_sub(replica_generation)),
            reason: Some(reason.into()),
            stats,
        }
    }
}

/// Checks whether a replica exposes the exact authenticated capsule view and
/// every external pointer object required by that view.
pub async fn check_capsule_read_replica_readiness(
    primary: &crate::capsule_protocol::CapsuleRepositoryView,
    replica_router: &StoreLayout<Store>,
    options: ReadinessCheckOptions,
) -> Result<ReadReplicaReadiness> {
    let primary_generation = primary.root().root().generation();
    let primary_state_digest = primary.state_digest();
    let limits = crate::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: 2 * 1024 * 1024 * 1024,
        max_frontier_bytes: 2 * 1024 * 1024 * 1024,
    };
    let replica = match crate::capsule_protocol::open_view(replica_router, limits).await {
        Ok(replica) => replica,
        Err(error) => {
            let mut readiness = ReadReplicaReadiness::not_ready(
                primary_generation,
                None,
                format!("replica capsule view unavailable: {error}"),
                ReadinessProbeStats::default(),
            );
            readiness.primary_state_digest = Some(primary_state_digest);
            return Ok(readiness);
        }
    };
    let replica_generation = replica.root().root().generation();
    let replica_state_digest = replica.state_digest();
    if replica_state_digest != primary_state_digest {
        let mut readiness = ReadReplicaReadiness::not_ready(
            primary_generation,
            Some(replica_generation),
            "replica capsule view differs from primary",
            ReadinessProbeStats::default(),
        );
        readiness.primary_state_digest = Some(primary_state_digest);
        readiness.replica_state_digest = Some(replica_state_digest);
        return Ok(readiness);
    }

    let mut stats = ReadinessProbeStats::default();
    let mut catalog = replica.pointer_catalog_inspection().await?;
    // Metadata proof is complete before probing bodies. Keep the spill owner
    // through every exit, including an early sample limit or provider error.
    let result =
        inspection_pointer_object_gap(replica_router, &mut catalog, &mut stats, options).await;
    if let Some(reason) = catalog.finish(result).await? {
        let mut readiness = ReadReplicaReadiness::not_ready(
            primary_generation,
            Some(replica_generation),
            reason,
            stats,
        );
        readiness.primary_state_digest = Some(primary_state_digest);
        readiness.replica_state_digest = Some(replica_state_digest);
        return Ok(readiness);
    }

    let mut readiness = ReadReplicaReadiness::ready(primary_generation, replica_generation, stats);
    readiness.primary_state_digest = Some(primary_state_digest);
    readiness.replica_state_digest = Some(replica_state_digest);
    Ok(readiness)
}

/// Verify every shard and xorb body authenticated by one capsule catalog.
pub async fn verify_capsule_pointer_catalog_objects(
    router: &StoreLayout<Store>,
    catalog: &crab_metadata::capsule_protocol::PointerCatalog,
) -> Result<ReadinessProbeStats> {
    let mut stats = ReadinessProbeStats::default();
    if let Some(reason) =
        capsule_pointer_object_gap(router, catalog, &mut stats, ReadinessCheckOptions::deep())
            .await?
    {
        return Err(ReadError::CorruptObject {
            path: "capsule-protocol pointer catalog".to_owned(),
            reason,
        });
    }
    Ok(stats)
}

pub(crate) struct CatalogVerification {
    pub counts: PointerCatalogCounts,
    pub stats: ReadinessProbeStats,
    pub payload_bytes: u64,
    pub checkpoint_objects: u64,
    pub checkpoint_bytes: u64,
}

pub(crate) async fn verify_capsule_pointer_inspection(
    router: &StoreLayout<Store>,
    mut catalog: PointerCatalogInspection,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<CatalogVerification> {
    let counts = catalog.counts();
    let payload_bytes = catalog.encoded_payload_bytes();
    let (checkpoint_objects, checkpoint_bytes) = catalog.checkpoint_catalog_footprint();
    let mut stats = ReadinessProbeStats::default();
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ReadError::Cancelled),
        result = async {
            if let Some(reason) = inspection_pointer_object_gap(
                router, &mut catalog, &mut stats, ReadinessCheckOptions::deep(),
            ).await? {
                return Err(ReadError::CorruptObject {
                    path: "capsule-protocol pointer catalog".to_owned(),
                    reason,
                });
            }
            Ok(CatalogVerification { counts, stats, payload_bytes, checkpoint_objects, checkpoint_bytes })
        } => result,
    };
    catalog.finish(result).await
}

async fn inspection_pointer_object_gap(
    router: &StoreLayout<Store>,
    catalog: &mut PointerCatalogInspection,
    stats: &mut ReadinessProbeStats,
    options: ReadinessCheckOptions,
) -> Result<Option<String>> {
    while !readiness_probe_budget_exhausted(stats, options) {
        let Some(object) = catalog.next_object().await? else {
            break;
        };
        let gap = match object {
            PointerCatalogObject::Shard { hash, entry } => {
                verify_shard_object(router, &hash, Cow::Owned(entry), stats).await?
            }
            PointerCatalogObject::Xorb { hash, entry } => {
                verify_xorb_object(router, &hash, Cow::Owned(entry), stats).await?
            }
        };
        if gap.is_some() {
            return Ok(gap);
        }
    }
    Ok(None)
}

async fn capsule_pointer_object_gap(
    router: &StoreLayout<Store>,
    catalog: &crab_metadata::capsule_protocol::PointerCatalog,
    stats: &mut ReadinessProbeStats,
    options: ReadinessCheckOptions,
) -> Result<Option<String>> {
    for (hash, shard) in catalog.shards() {
        if readiness_probe_budget_exhausted(stats, options) {
            return Ok(None);
        }
        if let Some(reason) = verify_shard_object(router, hash, Cow::Borrowed(shard), stats).await?
        {
            return Ok(Some(reason));
        }
    }
    for (hash, xorb) in catalog.xorbs() {
        if readiness_probe_budget_exhausted(stats, options) {
            return Ok(None);
        }
        if let Some(reason) = verify_xorb_object(router, hash, Cow::Borrowed(xorb), stats).await? {
            return Ok(Some(reason));
        }
    }
    Ok(None)
}

async fn verify_shard_object(
    router: &StoreLayout<Store>,
    hash: &str,
    entry: Cow<'_, crab_metadata::capsule_protocol::ShardCatalogEntry>,
    stats: &mut ReadinessProbeStats,
) -> Result<Option<String>> {
    let expected_hash = parse_merkle_hash(hash, "shard")?;
    let path = router.shard_path(&expected_hash);
    let expected_size = entry.encoded_size();
    stats.object_read_count = stats.object_read_count.saturating_add(1);
    let body = match router
        .store()
        .get_with_etag_bounded(&path, expected_size)
        .await
    {
        Ok((body, _)) => body,
        Err(StorageError::NotFound { .. }) => {
            return Ok(Some(format!("shard missing at {}", path.as_ref())));
        }
        Err(error) => return Err(error.into()),
    };
    if body.len() as u64 != expected_size {
        return Ok(Some(format!(
            "shard size mismatch at {}: expected {expected_size}, found {}",
            path.as_ref(),
            body.len()
        )));
    }
    let path = path.to_string();
    // Streamed descriptors already own their recipe. Borrowed publication
    // catalogs clone only at this blocking-worker lifetime boundary.
    let entry = entry.into_owned();
    tokio::task::spawn_blocking(move || {
        verify_shard_body(&path, body, expected_hash, entry.xorb_hashes())
    })
    .await
    .map_err(ReadError::ReadinessTask)?
}

fn verify_shard_body(
    path: &str,
    body: bytes::Bytes,
    expected_hash: MerkleHash,
    expected_xorbs: &[String],
) -> Result<Option<String>> {
    let mut hashed = crab_xet::hash::HashedWrite::new(std::io::sink());
    hashed.write_all(&body)?;
    if hashed.hash() != expected_hash {
        return Ok(Some(format!("shard hash mismatch at {path}")));
    }
    let mut reader = std::io::Cursor::new(strip_bloom_trailer(&body));
    let actual_xorbs = extract_chunk_entries_from_reader(&mut reader)?
        .into_iter()
        .map(|(_, xorb)| xorb.xorb_hash.hex())
        .collect::<std::collections::BTreeSet<_>>();
    let expected_xorbs = expected_xorbs
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    if actual_xorbs != expected_xorbs {
        return Ok(Some(format!("shard dependency closure mismatch at {path}")));
    }
    Ok(None)
}

async fn verify_xorb_object(
    router: &StoreLayout<Store>,
    hash: &str,
    entry: Cow<'_, crab_metadata::capsule_protocol::XorbCatalogEntry>,
    stats: &mut ReadinessProbeStats,
) -> Result<Option<String>> {
    let expected_hash = parse_merkle_hash(hash, "xorb")?;
    let path = router.xorb_path(&expected_hash);
    let expected_size = entry.encoded_size();
    stats.object_read_count = stats.object_read_count.saturating_add(1);
    let body = match router
        .store()
        .get_with_etag_bounded(&path, expected_size)
        .await
    {
        Ok((body, _)) => body,
        Err(StorageError::NotFound { .. }) => {
            return Ok(Some(format!("xorb missing at {}", path.as_ref())));
        }
        Err(error) => return Err(error.into()),
    };
    if body.len() as u64 != expected_size {
        return Ok(Some(format!(
            "xorb size mismatch at {}: expected {expected_size}, found {}",
            path.as_ref(),
            body.len()
        )));
    }
    let path = path.to_string();
    let entry = entry.into_owned();
    tokio::task::spawn_blocking(move || {
        verify_xorb_body(
            &path,
            body,
            expected_hash,
            entry.body_digest(),
            entry.chunks(),
        )
    })
    .await
    .map_err(ReadError::ReadinessTask)?
}

fn verify_xorb_body(
    path: &str,
    body: bytes::Bytes,
    expected_hash: MerkleHash,
    expected_body_digest: &str,
    expected_chunks: &[crab_metadata::capsule_protocol::XorbChunkEntry],
) -> Result<Option<String>> {
    if blake3::hash(&body).to_hex().as_str() != expected_body_digest {
        return Ok(Some(format!("xorb body hash mismatch at {path}")));
    }
    let parser = crab_xet::xorb::parser::XorbParser::parse(body)?;
    if parser.hash() != expected_hash {
        return Ok(Some(format!("xorb identity mismatch at {path}")));
    }
    parser.verify_payload_digest()?;
    if parser.num_chunks() as usize != expected_chunks.len() {
        return Ok(Some(format!("xorb chunk count mismatch at {path}")));
    }
    for (index, expected) in expected_chunks.iter().enumerate() {
        let index = u32::try_from(index).map_err(|_| ReadError::CorruptObject {
            path: path.to_owned(),
            reason: "xorb chunk index overflowed".to_owned(),
        })?;
        let actual = parser.chunk_meta(index)?;
        if actual.hash.hex() != expected.hash()
            || actual.uncompressed_len != expected.uncompressed_size()
        {
            return Ok(Some(format!("xorb chunk catalog mismatch at {path}")));
        }
    }
    Ok(None)
}

fn readiness_probe_budget_exhausted(
    stats: &ReadinessProbeStats,
    options: ReadinessCheckOptions,
) -> bool {
    options.max_object_probes.is_some_and(|max| {
        stats
            .object_probe_count
            .saturating_add(stats.object_read_count)
            >= max
    })
}

fn parse_merkle_hash(value: &str, label: &str) -> Result<MerkleHash> {
    MerkleHash::from_hex(value).map_err(|error| ReadError::CorruptObject {
        path: label.to_owned(),
        reason: format!("invalid {label} hash {value}: {error}"),
    })
}

/// Result of probing one replica candidate for a read operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadReplicaProbeResult<T, F> {
    Ready(ReadyReadReplica<T>),
    Fallback(ReadReplicaFallback<F>),
}

impl<T, F> ReadReplicaProbeResult<T, F> {
    /// Creates a ready probe result for a replica target.
    pub fn ready(
        name: impl Into<String>,
        repo_prefix: impl Into<String>,
        target: T,
        primary_generation: Option<u64>,
        replica_generation: Option<u64>,
    ) -> Self {
        Self::Ready(ReadyReadReplica {
            name: name.into(),
            repo_prefix: repo_prefix.into(),
            target,
            primary_generation,
            replica_generation,
        })
    }

    /// Creates a fallback probe result for a candidate that could not serve a read.
    pub fn fallback(
        name: impl Into<String>,
        repo_prefix: impl Into<String>,
        target: F,
        primary_generation: Option<u64>,
        replica_generation: Option<u64>,
        reason: Option<String>,
    ) -> Self {
        Self::Fallback(ReadReplicaFallback {
            name: name.into(),
            repo_prefix: repo_prefix.into(),
            target,
            primary_generation,
            replica_generation,
            reason,
        })
    }

    /// Converts object-level readiness into the read-selection probe shape.
    pub fn from_readiness(
        name: impl Into<String>,
        repo_prefix: impl Into<String>,
        ready_target: T,
        fallback_target: F,
        readiness: ReadReplicaReadiness,
    ) -> Self {
        let name = name.into();
        let repo_prefix = repo_prefix.into();
        if readiness.ready {
            Self::ready(
                name,
                repo_prefix,
                ready_target,
                Some(readiness.primary_generation),
                readiness.replica_generation,
            )
        } else {
            Self::fallback(
                name,
                repo_prefix,
                fallback_target,
                Some(readiness.primary_generation),
                readiness.replica_generation,
                readiness.reason,
            )
        }
    }
}

/// Result of readiness-aware read-replica selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadReplicaSelection<T, F> {
    Replica {
        selected: ReadyReadReplica<T>,
        fallbacks: Vec<ReadReplicaFallback<F>>,
    },
    Primary {
        fallbacks: Vec<ReadReplicaFallback<F>>,
    },
}

/// Final read-source choice after policy filtering and readiness probing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadStoreChoice<Primary, Replica, Fallback> {
    Primary {
        primary: Primary,
        fallbacks: Vec<ReadReplicaFallback<Fallback>>,
    },
    Replica {
        selected: ReadyReadReplica<Replica>,
        fallbacks: Vec<ReadReplicaFallback<Fallback>>,
    },
}

/// Selects the first ready read replica, falling back to primary otherwise.
pub async fn select_ready_read_replica<C, T, Fallback, I, Probe, ProbeFuture>(
    candidates: I,
    mut probe: Probe,
) -> ReadReplicaSelection<T, Fallback>
where
    I: IntoIterator<Item = C>,
    Probe: FnMut(C) -> ProbeFuture,
    ProbeFuture: Future<Output = ReadReplicaProbeResult<T, Fallback>>,
{
    let mut fallbacks = Vec::new();
    for candidate in candidates {
        match probe(candidate).await {
            ReadReplicaProbeResult::Ready(selected) => {
                return ReadReplicaSelection::Replica {
                    selected,
                    fallbacks,
                };
            }
            ReadReplicaProbeResult::Fallback(fallback) => fallbacks.push(fallback),
        }
    }
    ReadReplicaSelection::Primary { fallbacks }
}

/// Selects a read store target according to operator policy and replica readiness.
pub async fn select_read_store_choice<C, Primary, Replica, Fallback, I, Probe, ProbeFuture>(
    primary: Primary,
    replicas: I,
    policy: &ReadRoutingPolicy,
    probe: Probe,
) -> Result<ReadStoreChoice<Primary, Replica, Fallback>>
where
    I: IntoIterator<Item = ReadReplicaCandidate<C>>,
    Probe: FnMut(C) -> ProbeFuture,
    ProbeFuture: Future<Output = ReadReplicaProbeResult<Replica, Fallback>>,
{
    if matches!(
        policy,
        ReadRoutingPolicy::PreferPrimary | ReadRoutingPolicy::ReadDisabled
    ) {
        return Ok(ReadStoreChoice::Primary {
            primary,
            fallbacks: Vec::new(),
        });
    }

    let replicas = select_read_replicas(replicas, policy)?;
    let selection = select_ready_read_replica(replicas, probe).await;
    Ok(match selection {
        ReadReplicaSelection::Replica {
            selected,
            fallbacks,
        } => ReadStoreChoice::Replica {
            selected,
            fallbacks,
        },
        ReadReplicaSelection::Primary { fallbacks } => {
            ReadStoreChoice::Primary { primary, fallbacks }
        }
    })
}

/// Storage source selected for a read operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadSource {
    Primary,
    Replica { name: String },
}

/// Concrete store/router pair that may become a selected read source.
pub struct ReadStoreTarget<Store, Router> {
    pub store: Store,
    pub router: Router,
}

impl<Store, Router> ReadStoreTarget<Store, Router> {
    /// Creates a source-neutral read target from an already built store/router pair.
    #[must_use]
    pub fn new(store: Store, router: Router) -> Self {
        Self { store, router }
    }

    /// Converts this target into a primary read selection.
    #[must_use]
    pub fn into_primary_selection(self) -> ReadStoreSelection<Store, Router> {
        ReadStoreSelection {
            store: self.store,
            router: self.router,
            source: ReadSource::Primary,
        }
    }

    /// Converts this target into a replica read selection.
    #[must_use]
    pub fn into_replica_selection(
        self,
        name: impl Into<String>,
    ) -> ReadStoreSelection<Store, Router> {
        ReadStoreSelection {
            store: self.store,
            router: self.router,
            source: ReadSource::Replica { name: name.into() },
        }
    }
}

/// Result of selecting a concrete store/router pair for a read operation.
pub struct ReadStoreSelection<Store, Router> {
    pub store: Store,
    pub router: Router,
    pub source: ReadSource,
}

impl<Store, Router> ReadStoreSelection<Store, Router> {
    /// Creates a primary read selection from an already built store/router pair.
    #[must_use]
    pub fn primary(store: Store, router: Router) -> Self {
        ReadStoreTarget::new(store, router).into_primary_selection()
    }

    /// Creates a replica read selection from an already built store/router pair.
    #[must_use]
    pub fn replica(store: Store, router: Router, name: impl Into<String>) -> Self {
        ReadStoreTarget::new(store, router).into_replica_selection(name)
    }
}

#[cfg(test)]
#[path = "selection_tests.rs"]
mod tests;
