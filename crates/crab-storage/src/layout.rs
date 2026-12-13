//! Repository object path routing.

use std::fmt::Display;

use crab_types::storage::StorageScope;
use object_store::path::Path as ObjectPath;

use crate::cdn::CdnReadFamily;

/// The default bucket-level prefix for all content-addressed objects.
pub const GLOBAL_PREFIX: &str = ".crab";
/// Number of leading hash characters used to partition global content.
pub const GLOBAL_CONTENT_FANOUT_WIDTH: usize = 2;
/// Global immutable pages owned by the rebuildable capsule chunk-hint root.
pub const CAPSULE_CHUNK_PAGE_KIND: &str = "capsule-chunk-pages";

/// Build the directory containing one global content kind.
#[must_use]
pub fn global_content_prefix(global_prefix: &str, kind: &str) -> ObjectPath {
    ObjectPath::from(format!("{global_prefix}/{kind}"))
}

/// Build one populated hash-partition directory below a global content kind.
#[must_use]
pub fn global_content_partition_prefix(
    global_prefix: &str,
    kind: &str,
    partition: &str,
) -> ObjectPath {
    ObjectPath::from(format!("{global_prefix}/{kind}/{partition}"))
}

/// Build a two-hex-fan-out path for one global content-addressed object.
///
/// `hash` must be a lowercase 64-character hexadecimal content hash.
#[must_use]
pub fn global_content_path(global_prefix: &str, kind: &str, hash: &str) -> ObjectPath {
    let partition = hash.get(..GLOBAL_CONTENT_FANOUT_WIDTH).unwrap_or(hash);
    global_content_partition_prefix(global_prefix, kind, partition).join(hash)
}

/// Build a global content path under Crab's canonical bucket prefix.
///
/// `hash` must be a lowercase 64-character hexadecimal content hash.
#[must_use]
pub fn canonical_global_content_path(kind: &str, hash: &str) -> ObjectPath {
    global_content_path(GLOBAL_PREFIX, kind, hash)
}

/// Extract and validate the hash from a canonical fan-out content path.
#[must_use]
pub fn content_hash_from_path<'a>(path: &'a str, kind: &str) -> Option<&'a str> {
    let mut parts = path.rsplit('/');
    let hash = parts.next()?;
    let partition = parts.next()?;
    if parts.next()? != kind || !has_content_fanout(partition, hash) {
        return None;
    }
    Some(hash)
}

fn has_content_fanout(partition: &str, hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        && hash.starts_with(partition)
        && partition.len() == GLOBAL_CONTENT_FANOUT_WIDTH
}

fn below_prefix<'a>(key: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        Some(key)
    } else {
        key.strip_prefix(prefix)?.strip_prefix('/')
    }
}

/// Provides optional scoped prefixes for path-limited repository views.
pub trait StorageScopeProvider {
    fn storage_scope(&self) -> Option<&StorageScope>;
}

impl StorageScopeProvider for crate::store::Store {
    fn storage_scope(&self) -> Option<&StorageScope> {
        self.storage_scope()
    }
}

/// Routes content-addressed paths to a global prefix and mutable paths to `{repo}/`.
#[derive(Clone)]
pub struct StoreLayout<S> {
    /// Underlying object store or store facade.
    store: S,
    /// Per-repo prefix such as `org/models`.
    repo_prefix: String,
    /// Global prefix, normally `.crab` or a scoped view-local `.crab`.
    global_prefix: String,
}

/// Object type classification for routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectType {
    /// Content-addressed, stored globally: xorbs and shards.
    Global,
    /// Per-repo mutable state: refs, manifests, packs, locks.
    RepoLocal,
}

impl<S: StorageScopeProvider> StoreLayout<S> {
    /// Creates a new layout routing content-addressed objects to `.crab/`
    /// and per-repo state to `repo_prefix`.
    #[must_use]
    pub fn new(store: S, repo_prefix: String) -> Self {
        let (repo_prefix, global_prefix) = match store.storage_scope() {
            Some(scope) => (scope.repo_prefix.clone(), scope.global_prefix.clone()),
            None => (repo_prefix, GLOBAL_PREFIX.to_owned()),
        };
        Self {
            store,
            repo_prefix,
            global_prefix,
        }
    }
}

impl<S> StoreLayout<S> {
    /// Creates a layout with an explicit global prefix.
    ///
    /// Used by service-owned ACL view builders that need to write a
    /// filtered repository's content-addressed objects under the view
    /// prefix before scoped client credentials exist.
    #[must_use]
    pub fn with_global_prefix(store: S, repo_prefix: String, global_prefix: String) -> Self {
        Self {
            store,
            repo_prefix,
            global_prefix,
        }
    }

    /// Classify an object kind for routing.
    ///
    /// Content-addressed kinds (`"xorbs"`, `"shards"`) route to the
    /// global prefix. Everything else is per-repo.
    #[must_use]
    pub fn classify(kind: &str) -> ObjectType {
        match kind {
            "xorbs" | "shards" => ObjectType::Global,
            _ => ObjectType::RepoLocal,
        }
    }

    /// Build the full object-store path for a content-addressed object.
    ///
    /// Returns `.crab/{kind}/{first-two-hex}/{hash}`.
    #[must_use]
    pub fn global_path(&self, kind: &str, hash: &str) -> ObjectPath {
        global_content_path(&self.global_prefix, kind, hash)
    }

    /// Build the full object-store path for a per-repo object.
    ///
    /// Returns `{repo_prefix}/{relative_path}`.
    #[must_use]
    pub fn repo_path(&self, relative_path: &str) -> ObjectPath {
        ObjectPath::from(format!("{}/{relative_path}", self.repo_prefix))
    }

    /// Match only known immutable key shapes in this physical layout.
    ///
    /// Callers also need proof of access to the whole object and a verifier for
    /// the requested bytes. This classifier supplies neither authorization.
    #[must_use]
    pub fn cdn_read_family(&self, path: &ObjectPath) -> Option<CdnReadFamily> {
        if let Some(key) = below_prefix(path.as_ref(), &self.repo_prefix) {
            let mut parts = key.split('/');
            let first = parts.next();
            let second = parts.next();
            let shape = match (first, second) {
                (Some("v2"), Some("history")) => {
                    let next = parts.next();
                    let partition = if next == Some("source-roots") {
                        parts.next()
                    } else {
                        next
                    };
                    partition
                        .zip(parts.next())
                        .is_some_and(|(part, hash)| has_content_fanout(part, hash))
                        .then_some(CdnReadFamily::Capsule)
                }
                (
                    Some("v2"),
                    Some(kind @ ("capsules" | "checkpoints" | "catalogs" | "pack-layers")),
                ) => parts
                    .next()
                    .zip(parts.next())
                    .is_some_and(|(part, hash)| has_content_fanout(part, hash))
                    .then_some(if kind == "pack-layers" {
                        CdnReadFamily::Git
                    } else {
                        CdnReadFamily::Capsule
                    }),
                (Some("lfs"), Some("objects")) => parts
                    .next()
                    .zip(parts.next())
                    .zip(parts.next())
                    .is_some_and(|((first, second), oid)| {
                        has_content_fanout(first, oid) && oid.get(2..4) == Some(second)
                    })
                    .then_some(CdnReadFamily::Lfs),
                _ => None,
            };
            if shape.is_some() && parts.next().is_none() {
                return shape;
            }
        }

        let key = below_prefix(path.as_ref(), &self.global_prefix)?;
        let (kind, suffix) = key.split_once('/')?;
        let family = match kind {
            "xorbs" => CdnReadFamily::Xorb,
            "shards" => CdnReadFamily::Shard,
            CAPSULE_CHUNK_PAGE_KIND => CdnReadFamily::ChunkPage,
            _ => return None,
        };
        let (partition, hash) = suffix.split_once('/')?;
        has_content_fanout(partition, hash).then_some(family)
    }

    /// Convenience: xorb path at `.crab/xorbs/{first-two-hex}/{hash}`.
    #[must_use]
    pub fn xorb_path(&self, hash: &(impl Display + ?Sized)) -> ObjectPath {
        self.global_path("xorbs", &hash.to_string())
    }

    /// Convenience: shard path at `.crab/shards/{first-two-hex}/{hash}`.
    #[must_use]
    pub fn shard_path(&self, hash: &(impl Display + ?Sized)) -> ObjectPath {
        self.global_path("shards", &hash.to_string())
    }

    /// Path to the compacted repository snapshot: `{repo}/manifest`.
    #[must_use]
    pub fn manifest_path(&self) -> ObjectPath {
        self.repo_path("manifest")
    }

    /// Path to the authoritative canonical-v1 repository layout descriptor.
    #[must_use]
    pub fn layout_descriptor_path(&self) -> ObjectPath {
        self.repo_path("layout")
    }

    /// Path to the capsule-protocol repository root.
    #[must_use]
    pub fn capsule_root_path(&self) -> ObjectPath {
        self.repo_path("v2/root")
    }

    /// Prefix containing private captured-read owners and their immutable descriptors.
    #[must_use]
    pub fn read_retention_prefix(&self) -> ObjectPath {
        self.repo_path("v2/readers")
    }

    /// Prefix authorized to one captured-read owner.
    #[must_use]
    pub fn read_retention_owner_prefix(&self, owner: &str) -> ObjectPath {
        self.repo_path(&format!("v2/readers/{owner}"))
    }

    /// Conditional lifetime claim for one captured-read owner.
    #[must_use]
    pub fn read_retention_claim_path(&self, owner: &str) -> ObjectPath {
        self.repo_path(&format!("v2/readers/{owner}/claim"))
    }

    /// Immutable descriptor page belonging to one captured-read owner.
    #[must_use]
    pub fn read_retention_object_path(&self, owner: &str, hash: &str) -> ObjectPath {
        self.repo_path(&format!("v2/readers/{owner}/objects/{hash}"))
    }

    /// Path to the optional, exact-state-bound Git browse indexes.
    #[must_use]
    pub fn capsule_browse_indexes_path(&self) -> ObjectPath {
        self.repo_path("v2/browse-indexes")
    }

    /// Path to the mutable lifetime root for published browse captures.
    #[must_use]
    pub fn browse_retained_head_path(&self) -> ObjectPath {
        self.repo_path("v2/browse-retention")
    }

    /// Path to one authenticated browse capture retained until explicit history pruning.
    #[must_use]
    pub fn browse_retained_root_path(&self, hash: &str) -> ObjectPath {
        self.repo_path(&format!("v2/browse-roots/{hash}"))
    }

    /// Path to one immutable capsule-protocol capsule.
    #[must_use]
    pub fn capsule_path(&self, hash: &str) -> ObjectPath {
        let partition = hash.get(..GLOBAL_CONTENT_FANOUT_WIDTH).unwrap_or(hash);
        self.repo_path(&format!("v2/capsules/{partition}/{hash}"))
    }

    /// Path to one immutable capsule-protocol checkpoint.
    #[must_use]
    pub fn capsule_checkpoint_path(&self, hash: &str) -> ObjectPath {
        let partition = hash.get(..GLOBAL_CONTENT_FANOUT_WIDTH).unwrap_or(hash);
        self.repo_path(&format!("v2/checkpoints/{partition}/{hash}"))
    }

    /// Path to the conditional global root of rebuildable capsule chunk hints.
    #[must_use]
    pub fn capsule_chunk_index_path(&self) -> ObjectPath {
        ObjectPath::from(format!("{}/capsule-chunk-index", self.global_prefix))
    }

    /// Prefix containing immutable packed page objects owned by the global hint root.
    #[must_use]
    pub fn capsule_chunk_pages_prefix(&self) -> ObjectPath {
        global_content_prefix(&self.global_prefix, CAPSULE_CHUNK_PAGE_KIND)
    }

    /// Prefix containing immutable checkpoint catalog objects.
    #[must_use]
    pub fn capsule_catalog_prefix(&self) -> ObjectPath {
        self.repo_path("v2/catalogs/")
    }

    /// Path to an immutable checkpoint catalog object.
    #[must_use]
    pub fn capsule_catalog_path(&self, hash: &str) -> ObjectPath {
        let partition = hash.get(..GLOBAL_CONTENT_FANOUT_WIDTH).unwrap_or(hash);
        self.repo_path(&format!("v2/catalogs/{partition}/{hash}"))
    }

    /// Path to one immutable protocol-v2 geometric Git pack layer.
    #[must_use]
    pub fn capsule_pack_layer_path(&self, hash: &str) -> ObjectPath {
        let partition = hash.get(..GLOBAL_CONTENT_FANOUT_WIDTH).unwrap_or(hash);
        self.repo_path(&format!("v2/pack-layers/{partition}/{hash}"))
    }

    /// Path to one immutable capsule-protocol history segment.
    #[must_use]
    pub fn capsule_history_segment_path(&self, hash: &str) -> ObjectPath {
        let partition = hash.get(..GLOBAL_CONTENT_FANOUT_WIDTH).unwrap_or(hash);
        self.repo_path(&format!("v2/history/{partition}/{hash}"))
    }

    /// Prefix of per-ref source-lifetime heads, separate from ref visibility.
    #[must_use]
    pub fn capsule_source_heads_prefix(&self) -> ObjectPath {
        self.repo_path("v2/history/source-heads/")
    }

    /// Path to the source-lifetime generation floor committed by explicit pruning.
    #[must_use]
    pub fn capsule_source_floor_path(&self) -> ObjectPath {
        self.repo_path("v2/history/source-floor")
    }

    /// Path to one per-ref source-lifetime head.
    #[must_use]
    pub fn capsule_source_head_path(&self, ref_key: &str) -> ObjectPath {
        self.repo_path(&format!("v2/history/source-heads/{ref_key}.json"))
    }

    /// Path to one immutable source-lifetime history segment.
    #[must_use]
    pub fn capsule_source_segment_path(&self, hash: &str) -> ObjectPath {
        let partition = hash.get(..GLOBAL_CONTENT_FANOUT_WIDTH).unwrap_or(hash);
        self.repo_path(&format!("v2/history/source-roots/{partition}/{hash}"))
    }

    /// Prefix containing independently mutable capsule-protocol ref heads.
    #[must_use]
    pub fn capsule_ref_heads_prefix(&self) -> ObjectPath {
        self.repo_path("v2/refs/heads")
    }

    /// Path to one independently mutable capsule-protocol ref head.
    #[must_use]
    pub fn capsule_ref_head_path(&self, ref_name_key: &str) -> ObjectPath {
        self.repo_path(&format!("v2/refs/heads/{ref_name_key}.json"))
    }

    /// Prefix containing independently coordinated multi-ref transactions.
    #[must_use]
    pub fn capsule_transactions_prefix(&self) -> ObjectPath {
        self.repo_path("v2/transactions/records")
    }

    /// Path to one capsule-protocol multi-ref transaction record.
    #[must_use]
    pub fn capsule_transaction_path(&self, activation_id: &str) -> ObjectPath {
        self.repo_path(&format!("v2/transactions/records/{activation_id}.json"))
    }

    /// Prefix containing immutable committed multi-ref publication markers.
    #[must_use]
    pub fn capsule_committed_transactions_prefix(&self) -> ObjectPath {
        self.repo_path("v2/transactions/committed")
    }

    /// Path to one immutable committed multi-ref publication marker.
    #[must_use]
    pub fn capsule_committed_transaction_path(&self, activation_id: &str) -> ObjectPath {
        self.repo_path(&format!("v2/transactions/committed/{activation_id}.json"))
    }

    /// Path to the immutable pre-commit binding for one reviewed mirror plan.
    #[must_use]
    pub fn capsule_plan_intent_path(&self, plan_id: &str) -> ObjectPath {
        self.repo_path(&format!("v2/plans/{plan_id}/intent.json"))
    }

    /// Path to the immutable terminal receipt for one reviewed mirror plan.
    #[must_use]
    pub fn capsule_plan_receipt_path(&self, plan_id: &str) -> ObjectPath {
        self.repo_path(&format!("v2/plans/{plan_id}/terminal.json"))
    }

    /// Durable normalized pack for one native capsule plan.
    #[must_use]
    pub fn capsule_plan_recovery_pack_path(&self, plan_id: &str) -> ObjectPath {
        self.repo_path(&format!("v2/plans/{plan_id}/recovery/pack"))
    }

    /// Durable recovery xorb owned by one native capsule plan.
    #[must_use]
    pub fn capsule_plan_recovery_xorb_path(
        &self,
        plan_id: &str,
        hash: &(impl Display + ?Sized),
    ) -> ObjectPath {
        self.repo_path(&format!("v2/plans/{plan_id}/recovery/xorbs/{hash}"))
    }

    /// Durable recovery shard owned by one native capsule plan.
    #[must_use]
    pub fn capsule_plan_recovery_shard_path(
        &self,
        plan_id: &str,
        hash: &(impl Display + ?Sized),
    ) -> ObjectPath {
        self.repo_path(&format!("v2/plans/{plan_id}/recovery/shards/{hash}"))
    }

    /// Durable recovery LFS payload owned by one native capsule plan.
    #[must_use]
    pub fn capsule_plan_recovery_lfs_path(&self, plan_id: &str, oid: &str) -> ObjectPath {
        self.repo_path(&format!("v2/plans/{plan_id}/recovery/lfs/{oid}"))
    }

    /// Path to the fresh-clone replica discovery document.
    #[must_use]
    pub fn replica_discovery_path(&self) -> ObjectPath {
        self.repo_path("metadata/replica-discovery.json")
    }

    /// Prefix containing immutable historical manifest roots.
    #[must_use]
    pub fn manifest_history_prefix(&self) -> ObjectPath {
        self.repo_path("manifests/history")
    }

    /// Prefix containing immutable historical manifests for one generation.
    #[must_use]
    pub fn manifest_history_generation_prefix(&self, generation: u64) -> ObjectPath {
        self.repo_path(&format!("manifests/history/{generation:020}-"))
    }

    /// Path to one immutable historical manifest root.
    #[must_use]
    pub fn manifest_history_path(&self, generation: u64, digest: &str) -> ObjectPath {
        self.repo_path(&format!("manifests/history/{generation:020}-{digest}.json"))
    }

    /// Prefix containing independently mutable ref-journal heads.
    #[must_use]
    pub fn ref_journal_heads_prefix(&self) -> ObjectPath {
        self.repo_path("refs/journal/heads")
    }

    /// Path to one independently mutable ref-journal head.
    #[must_use]
    pub fn ref_journal_head_path(&self, ref_name_hash: &str) -> ObjectPath {
        self.repo_path(&format!("refs/journal/heads/{ref_name_hash}.json"))
    }

    /// Path to one immutable ref-journal transaction body.
    #[must_use]
    pub fn ref_journal_transaction_path(&self, transaction_id: &str) -> ObjectPath {
        self.repo_path(&format!("refs/journal/transactions/{transaction_id}.json"))
    }

    /// Prefix containing committed transactions not yet cleaned by compaction.
    #[must_use]
    pub fn ref_journal_active_prefix(&self) -> ObjectPath {
        self.repo_path("refs/journal/active")
    }

    /// Path to one atomic ref-journal visibility marker.
    #[must_use]
    pub fn ref_journal_active_path(&self, transaction_id: &str) -> ObjectPath {
        self.repo_path(&format!("refs/journal/active/{transaction_id}.json"))
    }

    /// Path to the immutable compaction frontier for one manifest Git state.
    #[must_use]
    pub fn ref_journal_frontier_path(&self, git_validation_digest: &str) -> ObjectPath {
        self.repo_path(&format!(
            "refs/journal/frontiers/{git_validation_digest}.json"
        ))
    }

    /// Prefix containing bounded commit attempts for one mirror plan.
    #[must_use]
    pub fn ref_journal_plan_attempts_prefix(&self, plan_id: &str) -> ObjectPath {
        self.repo_path(&format!("refs/journal/plans/v1/{plan_id}/attempts"))
    }

    /// Path to one immutable mirror-plan commit intent.
    #[must_use]
    pub fn ref_journal_plan_intent_path(&self, plan_id: &str, attempt: u32) -> ObjectPath {
        self.repo_path(&format!(
            "refs/journal/plans/v1/{plan_id}/attempts/{attempt:08}.json"
        ))
    }

    /// Path to the immutable terminal receipt for one mirror plan.
    #[must_use]
    pub fn ref_journal_plan_receipt_path(&self, plan_id: &str) -> ObjectPath {
        self.repo_path(&format!("refs/journal/plans/v1/{plan_id}/terminal.json"))
    }

    /// Path to an Iceberg table storage object: `{repo}/tables/{key}`.
    ///
    /// Keys are relative to the repository's table storage, such as
    /// `<table uuid>/metadata/<file>`. An empty key names the storage root.
    #[must_use]
    pub fn table_path(&self, key: &str) -> ObjectPath {
        self.repo_path(&format!("tables/{key}"))
    }

    /// Root identity for the repository's managed table storage.
    #[must_use]
    pub fn table_gc_identity_path(&self) -> ObjectPath {
        self.repo_path("table-maintenance/v1/repository")
    }

    /// Provider-timestamped marker that protects an in-progress table write.
    #[must_use]
    pub fn table_write_marker(&self, table: &str) -> ObjectPath {
        self.repo_path(&format!("table-maintenance/v1/writes/{table}"))
    }

    /// Prefix for private Iceberg multipart objects awaiting conditional promotion.
    #[must_use]
    pub fn table_upload_prefix(&self) -> ObjectPath {
        self.repo_path("table-uploads")
    }

    /// Path to a repository's immutable Iceberg catalog replay artifact.
    #[must_use]
    pub fn table_replay_path(&self, digest: &str) -> ObjectPath {
        self.repo_path(&format!("table-catalog-replay/{digest}"))
    }

    /// Path to a bulk manifest object: `{repo}/manifests/{prefix}-{hash}`.
    ///
    /// Bulk objects are immutable and content-addressed. `prefix` is one of
    /// `"shard-list"`, `"pack-list"`, etc. `hash` is the blake3 hex digest
    /// of the serialized content.
    #[must_use]
    pub fn bulk_manifest_path(&self, prefix: &str, hash: &str) -> ObjectPath {
        self.repo_path(&format!("manifests/{prefix}-{hash}"))
    }

    /// Path to a repo-local Git pack object: `{repo}/packs/pack-{id}.pack`.
    #[must_use]
    pub fn pack_path(&self, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
        repo_pack_path(&self.repo_prefix, pack_id)
    }

    /// Path to a repo-local Git pack index object: `{repo}/packs/pack-{id}.idx`.
    #[must_use]
    pub fn pack_index_path(&self, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
        repo_pack_index_path(&self.repo_prefix, pack_id)
    }

    /// Path to a repo-local Git reverse index: `{repo}/packs/pack-{id}.rev`.
    #[must_use]
    pub fn pack_reverse_index_path(&self, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
        repo_pack_reverse_index_path(&self.repo_prefix, pack_id)
    }

    /// Path to a repo-local Git pack metadata object: `{repo}/packs/pack-{id}.meta`.
    #[must_use]
    pub fn pack_metadata_path(&self, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
        repo_pack_metadata_path(&self.repo_prefix, pack_id)
    }

    /// Path to compact Git object-kind metadata: `{repo}/packs/pack-{id}.kinds`.
    #[must_use]
    pub fn pack_kind_metadata_path(&self, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
        repo_pack_kind_metadata_path(&self.repo_prefix, pack_id)
    }

    /// Durable pre-publication pack used to resume one nonce-bound plan.
    #[must_use]
    pub fn ref_journal_recovery_pack_path(&self, plan_id: &(impl Display + ?Sized)) -> ObjectPath {
        self.repo_path(&format!("refs/journal/recovery/v1/{plan_id}.pack"))
    }

    /// Durable recovery copy of one prepared xorb, rooted by publication plan.
    #[must_use]
    pub fn ref_journal_recovery_xorb_path(
        &self,
        plan_id: &(impl Display + ?Sized),
        hash: &(impl Display + ?Sized),
    ) -> ObjectPath {
        self.repo_path(&format!("refs/journal/recovery/v1/{plan_id}/xorbs/{hash}"))
    }

    /// Durable recovery copy of one prepared shard, rooted by publication plan.
    #[must_use]
    pub fn ref_journal_recovery_shard_path(
        &self,
        plan_id: &(impl Display + ?Sized),
        hash: &(impl Display + ?Sized),
    ) -> ObjectPath {
        self.repo_path(&format!("refs/journal/recovery/v1/{plan_id}/shards/{hash}"))
    }

    /// Path to the version-bound integrity receipt for a Git pack body.
    #[must_use]
    pub fn pack_origin_receipt_path(&self, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
        self.repo_path(&format!("metadata/pack-origin/{pack_id}.json"))
    }

    /// Path to one immutable generated response-pack artifact.
    #[must_use]
    pub fn generated_pack_artifact_path(&self, content_hash: &str) -> ObjectPath {
        let partition = content_hash
            .get(..GLOBAL_CONTENT_FANOUT_WIDTH)
            .unwrap_or(content_hash);
        self.repo_path(&format!(
            "generated-packs/v1/artifacts/{partition}/{content_hash}.pack"
        ))
    }

    /// Path to one immutable generated response-pack request descriptor.
    #[must_use]
    pub fn generated_pack_descriptor_path(&self, request_hash: &str) -> ObjectPath {
        let partition = request_hash
            .get(..GLOBAL_CONTENT_FANOUT_WIDTH)
            .unwrap_or(request_hash);
        self.repo_path(&format!(
            "generated-packs/v1/requests/{partition}/{request_hash}.json"
        ))
    }

    /// Path to one immutable Git object visibility proof.
    #[must_use]
    pub fn git_visibility_path(&self, git_validation_digest: &str) -> ObjectPath {
        self.repo_path(&format!(
            "metadata/git-visibility/v1/digest/{git_validation_digest}.json"
        ))
    }

    /// Path to one catalog-ordinal Git object visibility proof.
    #[must_use]
    pub fn git_visibility_catalog_path(&self, git_validation_digest: &str) -> ObjectPath {
        self.repo_path(&format!(
            "metadata/git-visibility/v1/catalog/{git_validation_digest}.json"
        ))
    }

    /// Path to a pending catalog-bound visibility compaction.
    #[must_use]
    pub fn git_visibility_pending_path(&self, git_validation_digest: &str) -> ObjectPath {
        self.repo_path(&format!(
            "metadata/git-visibility-pending/v1/{git_validation_digest}.json"
        ))
    }

    /// Path to the manifest-digest-bound shallow object closure descriptor.
    #[must_use]
    pub fn shallow_closure_path(&self, git_validation_digest: &str) -> ObjectPath {
        self.repo_path(&format!(
            "metadata/shallow-closure/{git_validation_digest}.json"
        ))
    }

    /// Path to immutable ref-update visibility evidence.
    #[must_use]
    pub fn git_visibility_edit_path(&self, evidence_hash: &str) -> ObjectPath {
        self.repo_path(&format!(
            "metadata/git-visibility-edits/{evidence_hash}.json"
        ))
    }

    /// Convenience: bucket-level ref-registry path.
    #[must_use]
    pub fn ref_registry_path(&self) -> ObjectPath {
        ObjectPath::from(format!("{}/ref-registry", self.global_prefix))
    }

    /// Access the underlying store.
    #[must_use]
    pub fn store(&self) -> &S {
        &self.store
    }

    /// The repo prefix.
    #[must_use]
    pub fn repo_prefix(&self) -> &str {
        &self.repo_prefix
    }

    /// The global content-addressed prefix.
    #[must_use]
    pub fn global_prefix(&self) -> &str {
        &self.global_prefix
    }
}

/// Build a repo-local Git pack object path for callers that have only a prefix.
#[must_use]
pub fn repo_pack_path(repo_prefix: &str, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
    ObjectPath::from(format!("{repo_prefix}/{}", pack_relative_path(pack_id)))
}

/// Build a repo-local Git pack index path for callers that have only a prefix.
#[must_use]
pub fn repo_pack_index_path(repo_prefix: &str, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
    ObjectPath::from(format!(
        "{repo_prefix}/{}",
        pack_index_relative_path(pack_id)
    ))
}

/// Build a repo-local Git reverse-index path for callers that have only a prefix.
#[must_use]
pub fn repo_pack_reverse_index_path(
    repo_prefix: &str,
    pack_id: &(impl Display + ?Sized),
) -> ObjectPath {
    ObjectPath::from(format!(
        "{repo_prefix}/{}",
        pack_reverse_index_relative_path(pack_id)
    ))
}

/// Build a repo-local Git pack metadata path for callers that have only a prefix.
#[must_use]
pub fn repo_pack_metadata_path(repo_prefix: &str, pack_id: &(impl Display + ?Sized)) -> ObjectPath {
    ObjectPath::from(format!(
        "{repo_prefix}/{}",
        pack_metadata_relative_path(pack_id)
    ))
}

/// Build a repo-local Git pack object-kind metadata path for callers that
/// have only a prefix.
#[must_use]
pub fn repo_pack_kind_metadata_path(
    repo_prefix: &str,
    pack_id: &(impl Display + ?Sized),
) -> ObjectPath {
    ObjectPath::from(format!(
        "{repo_prefix}/{}",
        pack_kind_metadata_relative_path(pack_id)
    ))
}

fn pack_relative_path(pack_id: &(impl Display + ?Sized)) -> String {
    format!("packs/pack-{pack_id}.pack")
}

fn pack_index_relative_path(pack_id: &(impl Display + ?Sized)) -> String {
    format!("packs/pack-{pack_id}.idx")
}

fn pack_reverse_index_relative_path(pack_id: &(impl Display + ?Sized)) -> String {
    format!("packs/pack-{pack_id}.rev")
}

fn pack_metadata_relative_path(pack_id: &(impl Display + ?Sized)) -> String {
    format!("packs/pack-{pack_id}.meta")
}

fn pack_kind_metadata_relative_path(pack_id: &(impl Display + ?Sized)) -> String {
    format!("packs/pack-{pack_id}.kinds")
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
