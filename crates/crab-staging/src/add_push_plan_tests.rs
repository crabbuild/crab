use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crab_xet::hash::compute_data_hash;
use crab_xet::xorb::builder::{CompressionPolicy, FixedCompression};
use crab_xet::xorb::format::CompressionScheme;

const CHUNKS_ABOVE_OLD_REMOTE_LOOKUP_CAP: usize = 100_001;

fn recipe_pairs(
    staging: &StagingArea,
    recipe: &crate::recipe::FileRecipe,
) -> Vec<(MerkleHash, u64)> {
    let mut pairs = Vec::new();
    let mut next = 0u64;
    while next < recipe.chunk_count() {
        let page = staging.recipe_page(recipe, next).expect("recipe page");
        pairs.extend(
            page.chunks
                .iter()
                .map(|chunk| (chunk.chunk_hash, chunk.len)),
        );
        next = page.next_occurrence();
    }
    pairs
}

fn remote_chunks(
    staging: &StagingArea,
    recipe: &crate::recipe::FileRecipe,
) -> Vec<(MerkleHash, ExistingChunkCandidate)> {
    let mut chunks = Vec::new();
    let mut next = 0u64;
    while next < recipe.chunk_count() {
        let page = staging
            .recipe_remote_chunk_page(recipe, next)
            .expect("remote authority page");
        assert!(page.len() <= crate::recipe::RECIPE_PAGE_ENTRIES);
        chunks.extend(page);
        next += crate::recipe::RECIPE_PAGE_ENTRIES as u64;
    }
    chunks
}

struct AllExistingLookup {
    calls: AtomicUsize,
    chunks_seen: AtomicUsize,
}

impl AllExistingLookup {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            chunks_seen: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ExistingChunkLookup for AllExistingLookup {
    async fn lookup_existing_candidates(
        &self,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<Vec<Option<ExistingChunkCandidate>>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.chunks_seen.fetch_add(chunks.len(), Ordering::Relaxed);
        Ok(chunks
            .iter()
            .enumerate()
            .map(|(idx, (_, size))| {
                Some(existing_candidate(
                    XorbRef {
                        xorb_hash: numbered_hash(idx + 1_000_000),
                        chunk_index: idx as u32,
                        uncompressed_size: (*size).try_into().expect("test chunk size fits u32"),
                    },
                    idx,
                ))
            })
            .collect())
    }
}

struct NoExistingLookup {
    calls: AtomicUsize,
    chunks_seen: AtomicUsize,
}

impl NoExistingLookup {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            chunks_seen: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ExistingChunkLookup for NoExistingLookup {
    async fn lookup_existing_candidates(
        &self,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<Vec<Option<ExistingChunkCandidate>>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.chunks_seen.fetch_add(chunks.len(), Ordering::Relaxed);
        Ok(vec![None; chunks.len()])
    }
}

struct SelectiveExistingLookup {
    calls: AtomicUsize,
    chunks_seen: AtomicUsize,
    existing_hash: MerkleHash,
}

impl SelectiveExistingLookup {
    fn new(existing_hash: MerkleHash) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            chunks_seen: AtomicUsize::new(0),
            existing_hash,
        }
    }
}

#[async_trait]
impl ExistingChunkLookup for SelectiveExistingLookup {
    async fn lookup_existing_candidates(
        &self,
        chunks: &[(MerkleHash, u64)],
    ) -> Result<Vec<Option<ExistingChunkCandidate>>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.chunks_seen.fetch_add(chunks.len(), Ordering::Relaxed);
        Ok(chunks
            .iter()
            .enumerate()
            .map(|(idx, (chunk_hash, size))| {
                (*chunk_hash == self.existing_hash).then(|| {
                    existing_candidate(
                        XorbRef {
                            xorb_hash: numbered_hash(idx + 2_000_000),
                            chunk_index: idx as u32,
                            uncompressed_size: (*size)
                                .try_into()
                                .expect("test chunk size fits u32"),
                        },
                        idx,
                    )
                })
            })
            .collect())
    }
}

fn numbered_hash(idx: usize) -> MerkleHash {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&(idx as u64).to_le_bytes());
    bytes[8] = 0xA5;
    MerkleHash::from(bytes)
}

fn existing_candidate(xorb_ref: XorbRef, seed: usize) -> ExistingChunkCandidate {
    ExistingChunkCandidate {
        xorb_ref,
        placement_id: numbered_hash(seed + 2_000_000).into(),
        origin_proof_id: numbered_hash(seed + 3_000_000).into(),
    }
}

#[test]
fn uncached_xorb_recipients_follow_chunk_ownership() {
    let shared = numbered_hash(1);
    let first_only = numbered_hash(2);
    let mut first_chunks = HashSet::new();
    first_chunks.insert(shared);
    first_chunks.insert(first_only);
    let mut second_chunks = HashSet::new();
    second_chunks.insert(shared);
    let file_plans = vec![
        UncachedFilePlan {
            file_hash: numbered_hash(10),
            chunks: &[],
            uncovered_chunks: first_chunks,
            plan: FilePushPlan::new_verified_staging(numbered_hash(10), 0, &[]),
        },
        UncachedFilePlan {
            file_hash: numbered_hash(11),
            chunks: &[],
            uncovered_chunks: second_chunks,
            plan: FilePushPlan::new_verified_staging(numbered_hash(11), 0, &[]),
        },
    ];
    let owners = build_uncached_chunk_owners(&file_plans);
    let placements = vec![
        crab_xet::xorb::format::ChunkPlacement {
            chunk_hash: shared,
            xorb_hash: numbered_hash(20),
            chunk_index: 0,
            uncompressed_size: 1,
        },
        crab_xet::xorb::format::ChunkPlacement {
            chunk_hash: first_only,
            xorb_hash: numbered_hash(20),
            chunk_index: 1,
            uncompressed_size: 1,
        },
    ];

    assert_eq!(owners.get(&shared), Some(&vec![0, 1]));
    assert_eq!(
        recipient_indices(file_plans.len(), &placements, &owners),
        vec![0, 1]
    );
}

#[test]
fn multi_file_remote_lookup_deduplicates_shared_chunks() {
    let shared = numbered_hash(3);
    let first_only = numbered_hash(4);
    let second_only = numbered_hash(5);
    let first_chunks = [(shared, 1), (first_only, 1)];
    let second_chunks = [(shared, 1), (second_only, 1)];
    let files = [
        AddPlanFile {
            file_hash: numbered_hash(6).into(),
            size: 2,
            chunks: &first_chunks,
        },
        AddPlanFile {
            file_hash: numbered_hash(7).into(),
            size: 2,
            chunks: &second_chunks,
        },
    ];
    let unique = collect_unique_file_chunks(&files);
    assert_eq!(unique.len(), 3);
    assert_eq!(
        unique
            .iter()
            .map(|(chunk_hash, _)| *chunk_hash)
            .collect::<HashSet<_>>()
            .len(),
        unique.len()
    );
    let shared_candidate = Some(existing_candidate(
        XorbRef {
            xorb_hash: numbered_hash(8),
            chunk_index: 0,
            uncompressed_size: 1,
        },
        8,
    ));
    let unique_refs = unique
        .iter()
        .map(|(chunk_hash, _)| {
            (*chunk_hash == shared)
                .then_some(shared_candidate)
                .flatten()
        })
        .collect::<Vec<_>>();
    let indexed = index_existing_refs(&unique, Some(&unique_refs))
        .expect("index refs")
        .expect("indexed refs");
    assert_eq!(indexed.len(), 3);
    assert_eq!(indexed.get(&shared), Some(&shared_candidate));
    assert_eq!(indexed.get(&first_only), Some(&None));
    assert_eq!(indexed.get(&second_only), Some(&None));
}

#[test]
fn absent_remote_lookup_keeps_candidate_index_unallocated() {
    let unique = vec![(numbered_hash(9), 1)];

    let indexed = index_existing_refs(&unique, None).expect("index refs");

    assert!(indexed.is_none());
}

async fn stage_synthetic_file(staging: &StagingArea, chunks: &[(MerkleHash, u64)]) -> MerkleHash {
    let mut bytes = [0xF1; 32];
    bytes[..8].copy_from_slice(&(chunks.len() as u64).to_le_bytes());
    let file_hash = MerkleHash::from(bytes);
    staging
        .pre_register_file(&file_hash, chunks.len() as u64)
        .expect("pre-register synthetic file");

    let data = [0u8; 1];
    for (batch_idx, batch) in chunks.chunks(1024).enumerate() {
        let offset = batch_idx * 1024;
        let refs: Vec<(&MerkleHash, &[u8])> =
            batch.iter().map(|(hash, _)| (hash, &data[..])).collect();
        staging
            .stage_chunks_batch(&refs, &file_hash, offset as u64)
            .await
            .expect("stage synthetic chunk batch");
    }
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        file_hash,
        chunks.len() as u64,
        chunks,
    )
    .expect("synthetic recipe");
    staging
        .publish_verified_recipe_lease(
            &std::path::PathBuf::from(format!("synthetic-{}.bin", file_hash.hex())),
            &recipe,
        )
        .expect("publish synthetic recipe");
    file_hash
}

async fn stage_file_with_data(
    staging: &StagingArea,
    chunks: &[(MerkleHash, Vec<u8>)],
) -> MerkleHash {
    let mut hasher = blake3::Hasher::new();
    for (_, data) in chunks {
        hasher.update(data);
    }
    let file_hash = MerkleHash::from(*hasher.finalize().as_bytes());
    let total_bytes = chunks.iter().map(|(_, data)| data.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, total_bytes)
        .expect("pre-register test file");
    let refs: Vec<(&MerkleHash, &[u8])> = chunks
        .iter()
        .map(|(hash, data)| (hash, data.as_slice()))
        .collect();
    staging
        .stage_chunks_batch(&refs, &file_hash, 0)
        .await
        .expect("stage test file");
    let chunk_pairs = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect::<Vec<_>>();
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        file_hash,
        total_bytes,
        &chunk_pairs,
    )
    .expect("test recipe");
    staging
        .publish_verified_recipe_lease(
            &std::path::PathBuf::from(format!("test-{}.bin", file_hash.hex())),
            &recipe,
        )
        .expect("publish test recipe");
    file_hash
}

fn small_raw_xorb_builder() -> XorbBuilder {
    let policy =
        Arc::new(FixedCompression::new(CompressionScheme::None)) as Arc<dyn CompressionPolicy>;
    let mut builder = XorbBuilder::with_policy(policy)
        .with_size_bounds(1, 1024)
        .with_max_overshoot(0);
    builder.set_target_size(64);
    builder
}

#[tokio::test(flavor = "multi_thread")]
async fn large_add_batches_still_use_remote_existing_lookup() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let chunks: Vec<(MerkleHash, u64)> = (0..CHUNKS_ABOVE_OLD_REMOTE_LOOKUP_CAP)
        .map(|idx| (numbered_hash(idx), 1))
        .collect();
    let file_hash = stage_synthetic_file(&staging, &chunks).await;
    let file_hash_bytes: [u8; 32] = file_hash.into();
    let lookup = AllExistingLookup::new();
    let cancel = CancellationToken::new();

    let summary = prepare_file_push_plans(
        &staging,
        &[AddPlanFile {
            file_hash: file_hash_bytes,
            size: chunks.len() as u64,
            chunks: &chunks,
        }],
        &XorbBuilder::new,
        Some(&lookup),
        None,
        &cancel,
    )
    .await
    .expect("prepare push plan");

    assert!(summary.remote_lookup);
    assert_eq!(summary.chunks, CHUNKS_ABOVE_OLD_REMOTE_LOOKUP_CAP as u64);
    assert_eq!(
        summary.existing_candidates,
        CHUNKS_ABOVE_OLD_REMOTE_LOOKUP_CAP as u64
    );
    assert_eq!(summary.prepared_xorbs, 0);
    assert_eq!(summary.prepared_bytes, 0);
    assert_eq!(lookup.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        lookup.chunks_seen.load(Ordering::Relaxed),
        CHUNKS_ABOVE_OLD_REMOTE_LOOKUP_CAP
    );

    let plan = staging
        .load_file_push_plan(&file_hash)
        .await
        .expect("load file push plan")
        .expect("file push plan exists");
    assert!(plan.existing.is_empty());
    let recipe = staging
        .published_recipe_for_file(&file_hash)
        .expect("load published recipe")
        .expect("published recipe exists");
    let mut remote_chunks = 0usize;
    let mut next = 0u64;
    while next < recipe.chunk_count() {
        let page = staging
            .recipe_remote_chunk_page(&recipe, next)
            .expect("remote authority page");
        assert!(page.len() <= crate::recipe::RECIPE_PAGE_ENTRIES);
        remote_chunks += page.len();
        next += crate::recipe::RECIPE_PAGE_ENTRIES as u64;
    }
    assert_eq!(remote_chunks, CHUNKS_ABOVE_OLD_REMOTE_LOOKUP_CAP);
    assert!(plan.prepared_xorbs.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn all_new_multi_file_plan_packs_across_file_boundaries() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let first_data = vec![0x11; 10];
    let second_data = vec![0x22; 11];
    let first_chunks = vec![(compute_data_hash(&first_data), first_data)];
    let second_chunks = vec![(compute_data_hash(&second_data), second_data)];
    let first_hash = stage_file_with_data(&staging, &first_chunks).await;
    let second_hash = stage_file_with_data(&staging, &second_chunks).await;
    let first_pairs: Vec<(MerkleHash, u64)> = first_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let second_pairs: Vec<(MerkleHash, u64)> = second_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let summary = prepare_file_push_plans(
        &staging,
        &[
            AddPlanFile {
                file_hash: first_hash.into(),
                size: 10,
                chunks: &first_pairs,
            },
            AddPlanFile {
                file_hash: second_hash.into(),
                size: 11,
                chunks: &second_pairs,
            },
        ],
        &small_raw_xorb_builder,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare push plans");

    assert_eq!(summary.files, 2);
    assert_eq!(summary.prepared_xorbs, 1);

    let first_plan = staging
        .load_file_push_plan(&first_hash)
        .await
        .expect("load first plan")
        .expect("first plan exists");
    let second_plan = staging
        .load_file_push_plan(&second_hash)
        .await
        .expect("load second plan")
        .expect("second plan exists");

    assert_eq!(first_plan.prepared_xorbs.len(), 1);
    assert_eq!(second_plan.prepared_xorbs.len(), 1);
    assert_eq!(
        first_plan.prepared_xorbs[0].hash,
        second_plan.prepared_xorbs[0].hash
    );
    assert_eq!(first_plan.prepared_xorbs[0].placements.len(), 2);
    assert_eq!(second_plan.prepared_xorbs[0].placements.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_add_reuses_global_prepared_xorb() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let data = vec![0x77; 10];
    let chunks = vec![(compute_data_hash(&data), data)];
    let file_hash = stage_file_with_data(&staging, &chunks).await;
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let file_hash_bytes = file_hash.into();

    let first_summary = prepare_file_push_plans(
        &staging,
        &[AddPlanFile {
            file_hash: file_hash_bytes,
            size: 10,
            chunks: &chunk_pairs,
        }],
        &small_raw_xorb_builder,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare initial push plan");
    assert_eq!(first_summary.prepared_xorbs, 1);

    let first_plan = staging
        .load_file_push_plan(&file_hash)
        .await
        .expect("load first plan")
        .expect("first plan exists");
    let first_xorb_hash = first_plan.prepared_xorbs[0].hash.clone();

    let second_summary = prepare_file_push_plans(
        &staging,
        &[AddPlanFile {
            file_hash: file_hash_bytes,
            size: 10,
            chunks: &chunk_pairs,
        }],
        &small_raw_xorb_builder,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare repeated push plan");

    assert_eq!(second_summary.prepared_cache_chunks, 1);
    assert_eq!(second_summary.prepared_cache_xorbs, 1);
    assert_eq!(second_summary.prepared_xorbs, 1);

    let second_plan = staging
        .load_file_push_plan(&file_hash)
        .await
        .expect("load second plan")
        .expect("second plan exists");
    assert_eq!(second_plan.prepared_xorbs[0].hash, first_xorb_hash);
    let first_xorb_hash = first_plan.prepared_xorbs[0]
        .hash()
        .expect("first xorb hash");
    assert!(crate::push_plan::prepared_xorb_path(staging.root(), &first_xorb_hash).is_file());
}

#[test]
fn ranked_prepared_candidates_keeps_alternate_sources_for_same_xorb() {
    let chunk_hash = numbered_hash(30_001);
    let xorb_hash = numbered_hash(30_002);
    let planned = PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: blake3::hash(b"same prepared payload").to_hex().to_string(),
        bytes: 128,
        upload: true,
        placements: vec![PlannedPlacement {
            chunk_hash: chunk_hash.hex(),
            xorb_hash: xorb_hash.hex(),
            chunk_index: 0,
            uncompressed_size: 10,
        }],
    };
    let first_source = PreparedXorbSource::LocalCache("first.xorb".into());
    let second_source = PreparedXorbSource::LocalCache("second.xorb".into());
    let mut cache = PreparedXorbCache::default();
    cache
        .insert_cached_xorb("first.xorb".into(), &planned)
        .expect("insert first source");
    cache
        .insert_cached_xorb("second.xorb".into(), &planned)
        .expect("insert second source");

    let chunk_states = HashMap::from([(
        chunk_hash,
        FileChunkState {
            size: 10,
            ..FileChunkState::default()
        },
    )]);
    let mut matching_scratch = HashSet::new();
    let choices = ranked_prepared_candidates_with_scratch(
        &cache,
        &chunk_hash,
        10,
        &chunk_states,
        &HashSet::new(),
        &mut matching_scratch,
    );
    assert_eq!(choices.len(), 2);
    let first_candidate = choices
        .iter()
        .find(|choice| choice.candidate.source == first_source)
        .expect("first source candidate")
        .candidate;

    let filtered = ranked_prepared_candidates_with_scratch(
        &cache,
        &chunk_hash,
        10,
        &chunk_states,
        &HashSet::from([prepared_candidate_id(first_candidate)]),
        &mut matching_scratch,
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].candidate.source, second_source);
    assert_ne!(filtered[0].candidate.source, first_source);
}

#[tokio::test(flavor = "multi_thread")]
async fn retiring_segment_rows_preserves_recipe_prepared_authority() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let data = vec![0x7A; 10];
    let chunks = vec![(compute_data_hash(&data), data)];
    let file_hash = stage_file_with_data(&staging, &chunks).await;
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let summary = prepare_file_push_plans(
        &staging,
        &[AddPlanFile {
            file_hash: file_hash.into(),
            size: 10,
            chunks: &chunk_pairs,
        }],
        &small_raw_xorb_builder,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare push plan");
    assert_eq!(summary.prepared_xorbs, 1);
    assert!(
        staging
            .load_file_push_plan(&file_hash)
            .await
            .expect("load push plan")
            .is_some()
    );
    let plan = staging
        .load_file_push_plan(&file_hash)
        .await
        .expect("load prepared plan")
        .expect("prepared plan exists");
    let prepared_xorb_hash = plan.prepared_xorbs[0].hash().expect("prepared xorb hash");
    let prepared_xorb_path =
        crate::push_plan::prepared_xorb_path(staging.root(), &prepared_xorb_hash);
    assert!(prepared_xorb_path.exists());

    let retired = staging.retire_file(&file_hash).expect("retire file");
    assert_eq!(retired.rows_deleted, 1);

    assert!(
        !staging
            .load_prepared_xorb_cache_for_chunks(&chunk_pairs)
            .expect("load prepared cache after retire")
            .is_empty()
    );
    assert!(
        staging
            .load_file_push_plan(&file_hash)
            .await
            .expect("load retired push plan")
            .is_some()
    );
    assert!(prepared_xorb_path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_remote_multi_file_plan_packs_across_file_boundaries_after_one_lookup() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let first_data = vec![0x33; 10];
    let second_data = vec![0x44; 11];
    let first_chunks = vec![(compute_data_hash(&first_data), first_data)];
    let second_chunks = vec![(compute_data_hash(&second_data), second_data)];
    let first_hash = stage_file_with_data(&staging, &first_chunks).await;
    let second_hash = stage_file_with_data(&staging, &second_chunks).await;
    let first_pairs: Vec<(MerkleHash, u64)> = first_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let second_pairs: Vec<(MerkleHash, u64)> = second_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let lookup = NoExistingLookup::new();

    let summary = prepare_file_push_plans(
        &staging,
        &[
            AddPlanFile {
                file_hash: first_hash.into(),
                size: 10,
                chunks: &first_pairs,
            },
            AddPlanFile {
                file_hash: second_hash.into(),
                size: 11,
                chunks: &second_pairs,
            },
        ],
        &small_raw_xorb_builder,
        Some(&lookup),
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare push plans");

    assert!(summary.remote_lookup);
    assert_eq!(summary.files, 2);
    assert_eq!(summary.prepared_xorbs, 1);
    assert_eq!(lookup.calls.load(Ordering::Relaxed), 1);
    assert_eq!(lookup.chunks_seen.load(Ordering::Relaxed), 2);

    let first_plan = staging
        .load_file_push_plan(&first_hash)
        .await
        .expect("load first plan")
        .expect("first plan exists");
    let second_plan = staging
        .load_file_push_plan(&second_hash)
        .await
        .expect("load second plan")
        .expect("second plan exists");
    assert_eq!(
        first_plan.prepared_xorbs[0].hash,
        second_plan.prepared_xorbs[0].hash
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_remote_multi_file_plan_packs_uncovered_chunks_after_one_lookup() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let first_data = vec![0x55; 10];
    let second_data = vec![0x66; 11];
    let first_chunks = vec![(compute_data_hash(&first_data), first_data)];
    let second_chunks = vec![(compute_data_hash(&second_data), second_data)];
    let first_hash = stage_file_with_data(&staging, &first_chunks).await;
    let second_hash = stage_file_with_data(&staging, &second_chunks).await;
    let first_pairs: Vec<(MerkleHash, u64)> = first_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let second_pairs: Vec<(MerkleHash, u64)> = second_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let lookup = SelectiveExistingLookup::new(first_pairs[0].0);

    let summary = prepare_file_push_plans(
        &staging,
        &[
            AddPlanFile {
                file_hash: first_hash.into(),
                size: 10,
                chunks: &first_pairs,
            },
            AddPlanFile {
                file_hash: second_hash.into(),
                size: 11,
                chunks: &second_pairs,
            },
        ],
        &small_raw_xorb_builder,
        Some(&lookup),
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare push plans");

    assert!(summary.remote_lookup);
    assert_eq!(summary.existing_candidates, 1);
    assert_eq!(summary.prepared_xorbs, 1);
    assert_eq!(lookup.calls.load(Ordering::Relaxed), 1);
    assert_eq!(lookup.chunks_seen.load(Ordering::Relaxed), 2);

    let first_plan = staging
        .load_file_push_plan(&first_hash)
        .await
        .expect("load first plan")
        .expect("first plan exists");
    let second_plan = staging
        .load_file_push_plan(&second_hash)
        .await
        .expect("load second plan")
        .expect("second plan exists");
    assert!(first_plan.existing.is_empty());
    assert!(first_plan.prepared_xorbs.is_empty());
    assert!(second_plan.existing.is_empty());
    assert_eq!(second_plan.prepared_xorbs.len(), 1);
    let first_recipe = staging
        .published_recipe_for_file(&first_hash)
        .expect("load first recipe")
        .expect("first recipe exists");
    assert_eq!(remote_chunks(&staging, &first_recipe).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_remote_plan_repacks_from_direct_stream_xorb_authority() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("direct.bin");
    let mut data = vec![0u8; 2 * 1024 * 1024];
    let mut state = 0x9E37_79B9_u32;
    for byte in &mut data {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state as u8;
    }
    std::fs::write(&path, &data).expect("write direct fixture");
    let staging = StagingArea::open(tmp.path().join("staging"))
        .await
        .expect("open staging");
    let staged = crate::stream::stage_file_streaming(
        &path,
        tmp.path(),
        &staging,
        crate::stream::StreamStageProgress {
            xorb_builder: Some(crate::stream::StreamStageXorbBuilder::new(
                1,
                small_raw_xorb_builder,
            )),
            ..crate::stream::StreamStageProgress::default()
        },
        &CancellationToken::new(),
    )
    .await
    .expect("stage direct xorb authority");
    staging
        .mark_batch_published(&staged.batch_id)
        .expect("publish direct recipe");
    let staged_pairs = recipe_pairs(&staging, &staged.recipe);
    assert!(staged_pairs.len() > 1, "fixture must span chunks");
    let file_hash = MerkleHash::from(staged.file_hash);
    assert!(
        staging
            .segment_payloads_exist(&staged_pairs)
            .expect("raw chunk rows")
            .is_empty(),
        "direct staging must not retain a raw segment copy"
    );

    let lookup = SelectiveExistingLookup::new(staged_pairs[0].0);
    let summary = prepare_file_push_plans(
        &staging,
        &[AddPlanFile {
            file_hash: staged.file_hash,
            size: staged.size,
            chunks: &staged_pairs,
        }],
        &small_raw_xorb_builder,
        Some(&lookup),
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("repack uncovered chunks from direct authority");

    assert_eq!(summary.existing_candidates, 1);
    assert!(summary.prepared_xorbs > 0);
    let plan = staging
        .load_file_push_plan(&file_hash)
        .await
        .expect("load repacked plan")
        .expect("repacked plan exists");
    assert!(plan.existing.is_empty());
    assert_eq!(remote_chunks(&staging, &staged.recipe).len(), 1);
    assert!(
        plan.prepared_xorbs
            .iter()
            .filter(|xorb| xorb.upload)
            .all(|xorb| {
                xorb.placements
                    .iter()
                    .all(|placement| placement.chunk_hash != staged_pairs[0].0.hex())
            }),
        "the remotely present chunk must not be repacked"
    );
    assert_eq!(plan.chunk_count, staged.recipe.chunk_count());
    assert_eq!(
        plan.sequence_hash().expect("plan sequence"),
        staged.recipe.sequence_hash()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_cache_multi_file_plan_batches_remote_lookup_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let cached_data = vec![0x77; 10];
    let cached_chunk = (compute_data_hash(&cached_data), cached_data.clone());
    let source_hash = stage_file_with_data(&staging, std::slice::from_ref(&cached_chunk)).await;
    let source_pairs = [(cached_chunk.0, cached_chunk.1.len() as u64)];

    prepare_file_push_plans(
        &staging,
        &[AddPlanFile {
            file_hash: source_hash.into(),
            size: cached_chunk.1.len() as u64,
            chunks: &source_pairs,
        }],
        &small_raw_xorb_builder,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare cached source plan");

    let first_new = vec![0x88; 11];
    let second_new = vec![0x99; 12];
    let first_chunks = vec![
        cached_chunk.clone(),
        (compute_data_hash(&first_new), first_new),
    ];
    let second_chunks = vec![(compute_data_hash(&second_new), second_new)];
    let first_hash = stage_file_with_data(&staging, &first_chunks).await;
    let second_hash = stage_file_with_data(&staging, &second_chunks).await;
    let first_pairs: Vec<(MerkleHash, u64)> = first_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let second_pairs: Vec<(MerkleHash, u64)> = second_chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let lookup = NoExistingLookup::new();

    let summary = prepare_file_push_plans(
        &staging,
        &[
            AddPlanFile {
                file_hash: first_hash.into(),
                size: first_pairs.iter().map(|(_, size)| *size).sum(),
                chunks: &first_pairs,
            },
            AddPlanFile {
                file_hash: second_hash.into(),
                size: second_pairs.iter().map(|(_, size)| *size).sum(),
                chunks: &second_pairs,
            },
        ],
        &small_raw_xorb_builder,
        Some(&lookup),
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("prepare cached multi-file push plans");

    assert!(summary.remote_lookup);
    assert_eq!(summary.files, 2);
    assert_eq!(summary.prepared_cache_chunks, 1);
    assert_eq!(summary.prepared_cache_xorbs, 1);
    assert_eq!(lookup.calls.load(Ordering::Relaxed), 1);
    assert_eq!(lookup.chunks_seen.load(Ordering::Relaxed), 3);
}
