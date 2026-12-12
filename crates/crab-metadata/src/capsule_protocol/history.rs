use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::validation::{validate_content_hash, validate_sha1};

use super::root::{validate_capsule_pointer, validate_checkpoint_pointer};
use super::{CapsulePointer, CheckpointPointer, valid_ref_name, valid_ref_namespace};

const HISTORY_SEGMENT_VERSION: u32 = 1;
/// Maximum encoded history-segment size accepted by readers and writers.
pub const MAX_HISTORY_SEGMENT_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum authenticated segments retained by one repository root.
pub const MAX_HISTORY_CHAIN_SEGMENTS: usize = 100_000;
/// Maximum encoded history bytes retained by one repository root.
pub const MAX_HISTORY_CHAIN_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// Authenticated pointer to one immutable checkpoint-history segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySegmentPointer {
    hash: String,
    size: u64,
    covered_generation: u64,
    covered_root_digest: String,
    previous_segment_hash: Option<String>,
    transaction_count: u32,
}

impl HistorySegmentPointer {
    /// Return the segment's BLAKE3 object identity.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the complete encoded segment size.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Return the root generation captured by the segment checkpoint.
    #[must_use]
    pub fn covered_generation(&self) -> u64 {
        self.covered_generation
    }

    /// Return the exact root digest captured by the segment checkpoint.
    #[must_use]
    pub fn covered_root_digest(&self) -> &str {
        &self.covered_root_digest
    }

    /// Return the preceding segment identity, when this is not the first segment.
    #[must_use]
    pub fn previous_segment_hash(&self) -> Option<&str> {
        self.previous_segment_hash.as_deref()
    }

    /// Return the number of distinct transactions retained by this segment.
    #[must_use]
    pub fn transaction_count(&self) -> u32 {
        self.transaction_count
    }
}

/// Exact ref state and capsule runs folded into one checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistorySegmentState {
    refs: BTreeMap<String, String>,
    peeled_refs: BTreeMap<String, String>,
    head: String,
    compacted_ref_transactions: BTreeMap<String, String>,
    capsule_runs: Vec<CapsulePointer>,
}

impl HistorySegmentState {
    /// Capture the complete logical state folded by checkpoint maintenance.
    #[must_use]
    pub fn new(
        refs: BTreeMap<String, String>,
        peeled_refs: BTreeMap<String, String>,
        head: String,
        compacted_ref_transactions: BTreeMap<String, String>,
        capsule_runs: Vec<CapsulePointer>,
    ) -> Self {
        Self {
            refs,
            peeled_refs,
            head,
            compacted_ref_transactions,
            capsule_runs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistorySegmentPayload {
    version: u32,
    checkpoint: CheckpointPointer,
    previous: Option<HistorySegmentPointer>,
    refs: BTreeMap<String, String>,
    peeled_refs: BTreeMap<String, String>,
    head: String,
    compacted_ref_transactions: BTreeMap<String, String>,
    capsule_runs: Vec<CapsulePointer>,
}

/// Immutable checkpoint recovery point plus the capsule runs it compacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistorySegment {
    bytes: Bytes,
    hash: String,
    payload: HistorySegmentPayload,
}

impl HistorySegment {
    /// Build one canonical segment before checkpoint/root publication.
    pub fn build(
        checkpoint: CheckpointPointer,
        previous: Option<HistorySegmentPointer>,
        state: HistorySegmentState,
    ) -> Result<Self> {
        let payload = HistorySegmentPayload {
            version: HISTORY_SEGMENT_VERSION,
            checkpoint,
            previous,
            refs: state.refs,
            peeled_refs: state.peeled_refs,
            head: state.head,
            compacted_ref_transactions: state.compacted_ref_transactions,
            capsule_runs: state.capsule_runs,
        };
        validate_payload(&payload)?;
        let bytes = serde_json::to_vec(&payload).map_err(|source| {
            MetadataError::Internal(format!("history segment serialization failed: {source}"))
        })?;
        enforce_size(bytes.len())?;
        let bytes = Bytes::from(bytes);
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Ok(Self {
            bytes,
            hash,
            payload,
        })
    }

    /// Decode and authenticate one canonical history segment.
    pub fn decode(bytes: Bytes) -> Result<Self> {
        enforce_size(bytes.len()).map_err(as_corruption)?;
        let payload: HistorySegmentPayload = serde_json::from_slice(&bytes)
            .map_err(|source| corrupt(format!("history segment is invalid JSON: {source}")))?;
        validate_payload(&payload).map_err(as_corruption)?;
        let canonical = serde_json::to_vec(&payload).map_err(|source| {
            MetadataError::Internal(format!("history segment serialization failed: {source}"))
        })?;
        if canonical.as_slice() != bytes.as_ref() {
            return Err(corrupt("history segment is not canonically encoded"));
        }
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Ok(Self {
            bytes,
            hash,
            payload,
        })
    }

    /// Return the complete canonical segment bytes.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Return the segment's BLAKE3 object identity.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Build the exact pointer installed in the repository root.
    pub fn pointer(&self) -> Result<HistorySegmentPointer> {
        // A multi-ref publication can be retained in several runs that
        // compacted independently. Keep each run and count the publication once.
        let transactions = self
            .payload
            .capsule_runs
            .iter()
            .flat_map(CapsulePointer::transaction_ids)
            .collect::<BTreeSet<_>>();
        let transaction_count = u32::try_from(transactions.len())
            .map_err(|_| contract_error("history transaction count overflowed"))?;
        Ok(HistorySegmentPointer {
            hash: self.hash.clone(),
            size: self.bytes.len() as u64,
            covered_generation: self.payload.checkpoint.covered_generation(),
            covered_root_digest: self.payload.checkpoint.covered_root_digest().to_owned(),
            previous_segment_hash: self
                .payload
                .previous
                .as_ref()
                .map(|previous| previous.hash.clone()),
            transaction_count,
        })
    }

    /// Return the checkpoint recovery point authenticated by this segment.
    #[must_use]
    pub fn checkpoint(&self) -> &CheckpointPointer {
        &self.payload.checkpoint
    }

    /// Return the preceding history segment, when present.
    #[must_use]
    pub fn previous(&self) -> Option<&HistorySegmentPointer> {
        self.payload.previous.as_ref()
    }

    /// Return the exact refs captured by checkpoint maintenance.
    #[must_use]
    pub fn refs(&self) -> &BTreeMap<String, String> {
        &self.payload.refs
    }

    /// Return the exact peeled refs captured by checkpoint maintenance.
    #[must_use]
    pub fn peeled_refs(&self) -> &BTreeMap<String, String> {
        &self.payload.peeled_refs
    }

    /// Return the symbolic HEAD captured by checkpoint maintenance.
    #[must_use]
    pub fn head(&self) -> &str {
        &self.payload.head
    }

    /// Return per-ref transaction positions captured by checkpoint maintenance.
    #[must_use]
    pub fn compacted_ref_transactions(&self) -> &BTreeMap<String, String> {
        &self.payload.compacted_ref_transactions
    }

    /// Return immutable capsule runs retained by this segment.
    #[must_use]
    pub fn capsule_runs(&self) -> &[CapsulePointer] {
        &self.payload.capsule_runs
    }
}

fn validate_payload(payload: &HistorySegmentPayload) -> Result<()> {
    if payload.version != HISTORY_SEGMENT_VERSION {
        return Err(contract_error(format!(
            "history segment must use version {HISTORY_SEGMENT_VERSION}"
        )));
    }
    // Validate the stored descriptors themselves. Reconstructing pointers would
    // discard the checkpoint format and normalize an inconsistent capsule count.
    validate_checkpoint_pointer(&payload.checkpoint)?;
    if let Some(previous) = &payload.previous {
        validate_history_pointer(previous)?;
        if previous.covered_generation >= payload.checkpoint.covered_generation() {
            return Err(contract_error(
                "history predecessor generation must be older than its checkpoint",
            ));
        }
    }
    if !payload.head.starts_with("refs/heads/") || !valid_ref_name(&payload.head) {
        return Err(contract_error("history HEAD must name a branch"));
    }
    for (name, oid) in payload.refs.iter().chain(payload.peeled_refs.iter()) {
        if !name.starts_with("refs/") || !valid_ref_name(name) {
            return Err(contract_error(
                "history segment contains an invalid ref name",
            ));
        }
        validate_sha1(oid, "history ref object id", "capsule-protocol history")?;
    }
    if !valid_ref_namespace(payload.refs.keys().map(String::as_str)) {
        return Err(contract_error(
            "history segment contains conflicting ref names",
        ));
    }
    if payload
        .peeled_refs
        .keys()
        .any(|name| !payload.refs.contains_key(name))
    {
        return Err(contract_error(
            "history segment has a peeled target without its ref",
        ));
    }
    for (name, transaction_id) in &payload.compacted_ref_transactions {
        if !name.starts_with("refs/") || !valid_ref_name(name) {
            return Err(contract_error(
                "history segment contains an invalid compacted ref position",
            ));
        }
        validate_content_hash(
            transaction_id,
            "history compacted transaction id",
            "capsule-protocol history",
        )?;
    }
    // Metadata-only checkpoints can retain an existing pack universe without
    // compacting new transactions. Their sources remain owned by the checkpoint;
    // requiring a new run would make an already-checkpointed state unrestorable.
    let mut run_hashes = BTreeSet::new();
    for run in &payload.capsule_runs {
        validate_capsule_pointer(run)?;
        if !run_hashes.insert(run.hash()) {
            return Err(contract_error("history segment repeats a capsule run"));
        }
    }
    Ok(())
}

pub(super) fn validate_history_pointer(pointer: &HistorySegmentPointer) -> Result<()> {
    validate_content_hash(
        &pointer.hash,
        "history segment hash",
        "capsule-protocol history pointer",
    )?;
    validate_content_hash(
        &pointer.covered_root_digest,
        "history covered root digest",
        "capsule-protocol history pointer",
    )?;
    if let Some(previous) = &pointer.previous_segment_hash {
        validate_content_hash(
            previous,
            "history predecessor hash",
            "capsule-protocol history pointer",
        )?;
    }
    if pointer.size == 0 || pointer.size > MAX_HISTORY_SEGMENT_BYTES {
        return Err(contract_error("history segment pointer is out of bounds"));
    }
    Ok(())
}

fn enforce_size(size: usize) -> Result<()> {
    if size as u64 > MAX_HISTORY_SEGMENT_BYTES {
        return Err(contract_error(format!(
            "history segment exceeds its {MAX_HISTORY_SEGMENT_BYTES}-byte limit"
        )));
    }
    Ok(())
}

fn as_corruption(error: MetadataError) -> MetadataError {
    corrupt(error.to_string())
}

fn contract_error(reason: impl Into<String>) -> MetadataError {
    MetadataError::CapsuleContract {
        record: "history segment",
        reason: reason.into(),
    }
}

fn corrupt(reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: "capsule-protocol history segment".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod tests {
    use super::*;

    fn checkpoint() -> CheckpointPointer {
        CheckpointPointer::new_layered(
            "1".repeat(64),
            100,
            0,
            100,
            "0".repeat(64),
            7,
            "2".repeat(64),
            1,
            3,
        )
        .unwrap()
    }

    fn run() -> CapsulePointer {
        CapsulePointer::new(
            "3".repeat(64),
            200,
            100,
            100,
            "5".repeat(64),
            0,
            vec!["4".repeat(64)],
            "2".repeat(64),
        )
        .unwrap()
    }

    fn state() -> HistorySegmentState {
        HistorySegmentState::new(
            BTreeMap::from([("refs/heads/main".to_owned(), "5".repeat(40))]),
            BTreeMap::new(),
            "refs/heads/main".to_owned(),
            BTreeMap::from([("refs/heads/main".to_owned(), "4".repeat(64))]),
            vec![run()],
        )
    }

    fn history_with_unvalidated_pointers(format: u32, capsule_count: u32) -> HistorySegment {
        let mut segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
        let mut pointer = serde_json::to_value(&segment.payload.checkpoint).unwrap();
        pointer["format"] = format.into();
        segment.payload.checkpoint = serde_json::from_value(pointer).unwrap();
        let mut pointer = serde_json::to_value(&segment.payload.capsule_runs[0]).unwrap();
        pointer["capsule_count"] = capsule_count.into();
        segment.payload.capsule_runs[0] = serde_json::from_value(pointer).unwrap();
        segment.payload.previous = Some(HistorySegmentPointer {
            hash: "6".repeat(64),
            size: 100,
            covered_generation: 6,
            covered_root_digest: "7".repeat(64),
            previous_segment_hash: None,
            transaction_count: 1,
        });
        // Preserve canonical encoding and the content hash so neither masks a
        // malformed descriptor during history admission.
        segment.bytes = Bytes::from(serde_json::to_vec(&segment.payload).unwrap());
        segment.hash = blake3::hash(&segment.bytes).to_hex().to_string();
        segment
    }

    #[test]
    fn history_rejects_unsupported_checkpoint_formats() {
        for format in [0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, u32::MAX] {
            let segment = history_with_unvalidated_pointers(format, 1);
            let built = HistorySegment::build(
                segment.checkpoint().clone(),
                segment.previous().cloned(),
                state(),
            );
            let decoded = HistorySegment::decode(segment.bytes().clone());

            assert!(
                matches!(built, Err(MetadataError::CapsuleContract { reason, .. })
                    if reason.contains("checkpoint format is unsupported")),
                "builder admitted checkpoint format {format}"
            );
            assert!(
                matches!(decoded, Err(MetadataError::CorruptObject { reason, .. })
                    if reason.contains("checkpoint format is unsupported")),
                "decoder admitted checkpoint format {format}"
            );
        }
    }

    #[test]
    fn history_rejects_implicit_checkpoint_format() {
        let segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
        let body = std::str::from_utf8(segment.bytes()).unwrap();
        let field = format!("\"format\":{},", super::super::layered::CHECKPOINT_VERSION);
        assert_eq!(body.matches(&field).count(), 1);
        let bytes = Bytes::from(body.replace(&field, ""));

        let error = HistorySegment::decode(bytes)
            .expect_err("an implicit retired checkpoint format must fail");

        assert!(matches!(error, MetadataError::CorruptObject { reason, .. }
            if reason.contains("format")));
    }

    #[test]
    fn history_rejects_inconsistent_capsule_counts() {
        for count in [0, 2, u32::MAX] {
            let segment =
                history_with_unvalidated_pointers(super::super::layered::CHECKPOINT_VERSION, count);
            let mut state = state();
            state.capsule_runs = segment.capsule_runs().to_vec();
            let built = HistorySegment::build(
                segment.checkpoint().clone(),
                segment.previous().cloned(),
                state,
            );
            let decoded = HistorySegment::decode(segment.bytes().clone());

            assert!(
                matches!(built, Err(MetadataError::CapsuleContract { reason, .. })
                    if reason.contains("root capsule run descriptor is invalid")),
                "builder admitted inconsistent capsule count {count}"
            );
            assert!(
                matches!(decoded, Err(MetadataError::CorruptObject { reason, .. })
                    if reason.contains("root capsule run descriptor is invalid")),
                "decoder admitted inconsistent capsule count {count}"
            );
        }
    }

    #[cfg(feature = "storage")]
    #[tokio::test]
    async fn stored_history_rejects_invalid_pointers_before_traversal() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let reads = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&reads);
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_read_request_observer(Arc::new(move |_| {
                observed.fetch_add(1, Ordering::SeqCst);
            }));
        let layout = crab_storage::StoreLayout::new(store, "history-format".to_owned());
        for (format, count, reason) in [
            (u32::MAX, 1, "checkpoint format is unsupported"),
            (
                super::super::layered::CHECKPOINT_VERSION,
                2,
                "root capsule run descriptor is invalid",
            ),
        ] {
            let segment = history_with_unvalidated_pointers(format, count);
            let pointer = segment.pointer().unwrap();
            layout
                .store()
                .put(
                    &layout.capsule_history_segment_path(segment.hash()),
                    segment.bytes().clone(),
                )
                .await
                .unwrap();
            reads.store(0, Ordering::SeqCst);

            let result = super::super::load_history_chain(&layout, &pointer, 8, 1024 * 1024).await;

            assert!(
                matches!(result, Err(MetadataError::CorruptObject { reason: actual, .. })
                if actual.contains(reason))
            );
            assert_eq!(reads.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn history_segment_round_trips_with_exact_pointer() {
        let segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
        let decoded = HistorySegment::decode(segment.bytes().clone()).unwrap();

        assert_eq!(decoded, segment);
        assert_eq!(decoded.pointer().unwrap().hash(), segment.hash());
        assert_eq!(decoded.pointer().unwrap().transaction_count(), 1);
        assert_eq!(decoded.refs()["refs/heads/main"], "5".repeat(40));
    }

    #[test]
    fn history_segment_retry_has_stable_identity() {
        let first = HistorySegment::build(checkpoint(), None, state()).unwrap();
        let retry = HistorySegment::build(checkpoint(), None, state()).unwrap();

        assert_eq!(first.bytes(), retry.bytes());
        assert_eq!(first.hash(), retry.hash());
    }

    #[test]
    fn history_without_new_transactions_retains_checkpoint_and_refs() {
        let mut state = state();
        state.capsule_runs.clear();
        let checkpoint = CheckpointPointer::new_layered(
            "1".repeat(64),
            100,
            0,
            100,
            "0".repeat(64),
            7,
            "2".repeat(64),
            1,
            3,
        )
        .unwrap();
        let segment = HistorySegment::build(checkpoint.clone(), None, state.clone()).unwrap();
        let decoded = HistorySegment::decode(segment.bytes().clone()).unwrap();
        let pointer = decoded.pointer().unwrap();

        validate_history_pointer(&pointer).unwrap();
        assert_eq!(pointer.transaction_count(), 0);
        assert_eq!(decoded.checkpoint(), &checkpoint);
        assert_eq!(decoded.refs(), &state.refs);
        assert_eq!(
            decoded.compacted_ref_transactions(),
            &state.compacted_ref_transactions
        );
    }

    #[test]
    fn history_retains_shared_transactions_in_distinct_runs() {
        let mut state = state();
        // Another ref compacted the shared publication together with its own
        // successor. Both physical runs can still be used by the checkpoint.
        state.capsule_runs.push(
            CapsulePointer::new(
                "6".repeat(64),
                300,
                200,
                100,
                "5".repeat(64),
                1,
                vec!["4".repeat(64), "7".repeat(64)],
                "2".repeat(64),
            )
            .unwrap(),
        );
        let segment = HistorySegment::build(checkpoint(), None, state.clone()).unwrap();
        let decoded = HistorySegment::decode(segment.bytes().clone()).unwrap();

        assert_eq!(decoded.capsule_runs(), state.capsule_runs);
        assert_eq!(decoded.pointer().unwrap().transaction_count(), 2);
    }

    #[test]
    fn history_segment_rejects_duplicate_physical_runs() {
        let mut state = state();
        state.capsule_runs.push(run());

        let error = HistorySegment::build(checkpoint(), None, state)
            .expect_err("duplicate capsule run must fail");

        assert!(
            matches!(error, MetadataError::CapsuleContract { reason, .. }
            if reason == "history segment repeats a capsule run")
        );
    }

    #[test]
    fn history_segment_detects_noncanonical_or_corrupt_bytes() {
        let segment = HistorySegment::build(checkpoint(), None, state()).unwrap();
        let mut bytes = segment.bytes().to_vec();
        bytes.push(b' ');

        let error = HistorySegment::decode(Bytes::from(bytes))
            .expect_err("noncanonical history bytes must fail");

        assert!(matches!(error, MetadataError::CorruptObject { .. }));
    }
}
