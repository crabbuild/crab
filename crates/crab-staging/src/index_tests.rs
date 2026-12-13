use super::*;
use proptest::prelude::*;

fn open_in_memory() -> Index {
    // Use a temp file so WAL mode works (in-memory doesn't support WAL).
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    Index::open(tmp.path()).expect("open index")
}

/// Create a deterministic 32-byte hash from a seed byte for tests.
fn test_hash(seed: u8) -> [u8; 32] {
    [seed; 32]
}

/// Insert a file row directly via SQL for test setup.
fn insert_test_file(idx: &Index, file_hash: &[u8; 32], total_bytes: i64) {
    let fh: &[u8] = file_hash;
    idx.conn
        .execute(
            "INSERT INTO files (file_hash, total_bytes) VALUES (?1, ?2)",
            params![fh, total_bytes],
        )
        .expect("insert test file");
}

fn assert_staging_corrupt_contains<T>(result: Result<T>, expected: &str) {
    match result {
        Err(StagingError::StagingCorrupt(reason)) => {
            assert!(
                reason.contains(expected),
                "expected staging corruption containing {expected:?}, got {reason:?}"
            );
        }
        Err(other) => panic!("expected staging corruption, got {other:?}"),
        Ok(_) => panic!("expected staging corruption, got success"),
    }
}

fn insert_test_recipe_lease(
    idx: &Index,
    batch_id: &str,
    path: &[u8],
    file_seed: u8,
    chunk_seed: u8,
) -> crate::recipe::FileRecipe {
    let segment_id = idx.allocate_segment_id().expect("allocate segment");
    let file_hash = test_hash(file_seed);
    let chunk_hash = test_hash(chunk_seed);
    insert_test_file(idx, &file_hash, 8);
    idx.conn
        .execute(
            "INSERT INTO chunks
                 (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 8, ?3, 0)",
            params![chunk_hash.as_slice(), file_hash.as_slice(), segment_id],
        )
        .expect("insert chunk");
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        crab_xet::hash::MerkleHash::from(file_hash),
        8,
        &[(crab_xet::hash::MerkleHash::from(chunk_hash), 8)],
    )
    .expect("recipe");
    idx.insert_batch(batch_id).expect("batch");
    idx.insert_recipe_lease(batch_id, path, &recipe, RecipeVerification::CallerVerified)
        .expect("recipe lease");
    recipe
}

#[test]
fn published_recipe_batch_returns_missing_and_published() {
    let idx = open_in_memory();
    let recipe = insert_test_recipe_lease(&idx, "batch-a", b"models/a.bin", 0xA1, 0xA2);
    idx.mark_batch_published("batch-a").expect("publish batch");
    let file_hash: [u8; 32] = recipe.file_hash().into();
    let missing_hash = test_hash(0xFF);

    let recipes = idx
        .published_recipes_for_files(&[file_hash, missing_hash])
        .expect("batch lookup");
    assert_eq!(recipes.get(&file_hash), Some(&Some(recipe)));
    assert_eq!(recipes.get(&missing_hash), Some(&None));
}

#[test]
fn delegation_freezes_recipe_membership_and_recording_terms() {
    let idx = open_in_memory();
    let path = b"model.bin";
    let original = insert_test_recipe_lease(&idx, "original", path, 0x71, 0x72);
    let replacement = insert_test_recipe_lease(&idx, "replacement", path, 0x73, 0x74);
    idx.delegate_publication(&[("original".to_owned(), path.to_vec())])
        .unwrap();
    let replace = idx.insert_recipe_lease(
        "original",
        path,
        &replacement,
        RecipeVerification::CallerVerified,
    );
    let append = idx.append_recipe_recording_terms(
        "original",
        0,
        0,
        &[(crab_xet::hash::MerkleHash::from(test_hash(0x74)), 8)],
    );
    let leases = idx.delegated_publications().unwrap();
    assert!(
        replace.is_err()
            && append.is_err()
            && leases.len() == 1
            && leases[0].file_hash == original.file_hash()
    );
}

#[test]
fn delegation_rejects_unfinished_recording_and_active_preparation() {
    for preparation in [false, true] {
        let idx = open_in_memory();
        let recipe = insert_test_recipe_lease(&idx, "unfinished", b"model", 0x75, 0x76);
        if preparation {
            idx.insert_add_preparation("active").unwrap();
            idx.attach_add_preparation_batch("active", "unfinished")
                .unwrap();
        } else {
            idx.append_recipe_recording_terms(
                "unfinished",
                0,
                0,
                &[(crab_xet::hash::MerkleHash::from(test_hash(0x76)), 8)],
            )
            .unwrap();
        }
        let handed = idx.delegate_publication(&[("unfinished".to_owned(), b"model".to_vec())]);
        assert!(
            handed.is_err()
                && idx.delegated_publications().unwrap().is_empty()
                && idx.has_file_owner(&recipe.file_hash().into()).unwrap()
        );
    }
}

#[test]
fn delegation_requires_complete_batch_handoff_and_publication_consumes_markers() {
    let idx = open_in_memory();
    let first = insert_test_recipe_lease(&idx, "shared", b"first", 0x81, 0x82);
    let second = insert_test_recipe_lease(&idx, "source", b"second", 0x83, 0x84);
    idx.insert_recipe_lease(
        "shared",
        b"second",
        &second,
        RecipeVerification::CallerVerified,
    )
    .unwrap();
    let partial = idx.delegate_publication(&[("shared".to_owned(), b"first".to_vec())]);
    assert!(partial.is_err() && idx.delegated_publications().unwrap().is_empty());
    idx.delegate_publication(&[
        ("shared".to_owned(), b"first".to_vec()),
        ("shared".to_owned(), b"second".to_vec()),
    ])
    .unwrap();
    idx.mark_batch_published("shared").unwrap();
    assert!(
        idx.delegated_publications().unwrap().is_empty()
            && idx
                .published_recipe_for_file(&first.file_hash().into())
                .unwrap()
                == Some(first)
            && idx
                .published_recipe_for_file(&second.file_hash().into())
                .unwrap()
                == Some(second)
    );
}

#[test]
fn delegated_listing_rejects_partial_or_unverified_ownership() {
    for unverified in [false, true] {
        let idx = open_in_memory();
        let recipe = insert_test_recipe_lease(&idx, "shared", b"first", 0x91, 0x92);
        if unverified {
            idx.conn
                .execute(
                    "DELETE FROM verified_recipes WHERE recipe_hash = ?1",
                    params![recipe.hash().as_slice()],
                )
                .unwrap();
        } else {
            idx.insert_recipe_lease(
                "shared",
                b"second",
                &recipe,
                RecipeVerification::CallerVerified,
            )
            .unwrap();
        }
        idx.conn
            .execute(
                "INSERT INTO external_publications (batch_id, path_bytes) VALUES ('shared', ?1)",
                params![b"first".as_slice()],
            )
            .unwrap();
        assert!(idx.delegated_publications().is_err());
    }
}

#[test]
fn external_snapshot_retires_only_captured_handoffs_and_keeps_native_owners() {
    let idx = open_in_memory();
    let path = b"model.bin";
    let recipe = insert_test_recipe_lease(&idx, "external", path, 0x51, 0x52);
    let file_hash: [u8; 32] = recipe.file_hash().into();
    idx.delegate_publication(&[("external".to_owned(), path.to_vec())])
        .unwrap();
    idx.insert_batch("native").unwrap();
    idx.insert_recipe_lease("native", path, &recipe, RecipeVerification::CallerVerified)
        .unwrap();
    assert!(idx.published_recipe_for_file(&file_hash).unwrap().is_none());
    assert_eq!(
        idx.external_recipes_for_files(&[file_hash]).unwrap()[&file_hash],
        Some(recipe.clone())
    );
    idx.create_push_snapshot("first", std::slice::from_ref(&recipe))
        .unwrap();
    idx.insert_batch("late").unwrap();
    idx.insert_recipe_lease("late", path, &recipe, RecipeVerification::CallerVerified)
        .unwrap();
    idx.delegate_publication(&[("late".to_owned(), path.to_vec())])
        .unwrap();
    idx.commit_push_snapshot("first").unwrap();
    let retired = idx.retire_push_snapshot("first").unwrap();
    let leases: Vec<String> = idx
        .conn
        .prepare("SELECT batch_id FROM path_leases ORDER BY batch_id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert!(retired.is_empty() && leases == ["late", "native"]);
    idx.rollback_batch("native").unwrap();
    idx.create_push_snapshot("second", std::slice::from_ref(&recipe))
        .unwrap();
    idx.commit_push_snapshot("second").unwrap();
    assert_eq!(idx.retire_push_snapshot("second").unwrap(), vec![file_hash]);
}

#[test]
fn external_delegation_is_atomic_and_cannot_share_a_native_intent() {
    let idx = open_in_memory();
    let path = b"model.bin";
    let recipe = insert_test_recipe_lease(&idx, "native", path, 0x61, 0x62);
    idx.create_publication_intent(
        "native-intent",
        &[(
            "native".to_owned(),
            path.to_vec(),
            "oid".to_owned(),
            "prior".to_owned(),
        )],
    )
    .unwrap();
    idx.insert_batch("external").unwrap();
    idx.insert_recipe_lease(
        "external",
        path,
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .unwrap();
    let failed = idx.delegate_publication(&[
        ("external".to_owned(), path.to_vec()),
        ("native".to_owned(), path.to_vec()),
    ]);
    let count: i64 = idx
        .conn
        .query_row("SELECT count(*) FROM external_publications", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        failed.is_err() && count == 0 && idx.unresolved_publication_intents().unwrap().len() == 1
    );
    idx.delegate_publication(&[("external".to_owned(), path.to_vec())])
        .unwrap();
    assert!(
        idx.create_publication_intent(
            "wrong-native",
            &[(
                "external".to_owned(),
                path.to_vec(),
                "oid".to_owned(),
                "prior".to_owned(),
            )]
        )
        .is_err()
    );
}

#[test]
fn publishing_a_path_preserves_another_callers_open_lease() {
    for through_intent in [false, true] {
        let idx = open_in_memory();
        let path = b"model.bin";
        let pending = insert_test_recipe_lease(&idx, "pending", path, 0x31, 0x32);
        let current = insert_test_recipe_lease(&idx, "current", path, 0x41, 0x42);
        let retired = if through_intent {
            idx.create_publication_intent(
                "current-intent",
                &[(
                    "current".to_owned(),
                    path.to_vec(),
                    "current-oid".to_owned(),
                    "prior".to_owned(),
                )],
            )
            .unwrap();
            idx.publish_publication_intent("current-intent").unwrap()
        } else {
            idx.mark_batch_published("current").unwrap()
        };
        let pending_hash: [u8; 32] = pending.file_hash().into();
        let current_hash: [u8; 32] = current.file_hash().into();
        let retained = idx.has_file_owner(&pending_hash).unwrap();
        let released = idx.rollback_batch("pending").unwrap();
        assert!(
            retired.is_empty()
                && retained
                && released == vec![pending_hash]
                && idx.published_recipe_for_file(&current_hash).unwrap() == Some(current),
            "publication must leave another active caller's lease for that caller to release"
        );
    }
}

#[test]
fn publication_intent_atomically_replaces_canonical_path_head() {
    let idx = open_in_memory();
    let path = b"models/large.bin";
    let first = insert_test_recipe_lease(&idx, "batch-a", path, 0xA1, 0xA2);
    idx.create_publication_intent(
        "intent-a",
        &[(
            "batch-a".to_owned(),
            path.to_vec(),
            "oid-a".to_owned(),
            "old-a".to_owned(),
        )],
    )
    .expect("create first intent");
    let unresolved = idx.unresolved_publication_intents().expect("list intents");
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].entries[0].previous_index_state, "old-a");
    assert!(
        idx.publish_publication_intent("intent-a")
            .expect("publish first")
            .is_empty()
    );
    let first_file_hash: [u8; 32] = first.file_hash().into();
    assert_eq!(
        idx.published_recipe_for_file(&first_file_hash)
            .expect("first lookup"),
        Some(first.clone())
    );

    let second = insert_test_recipe_lease(&idx, "batch-b", path, 0xB1, 0xB2);
    idx.create_publication_intent(
        "intent-b",
        &[(
            "batch-b".to_owned(),
            path.to_vec(),
            "oid-b".to_owned(),
            "old-b".to_owned(),
        )],
    )
    .expect("create second intent");
    let unleased = idx
        .publish_publication_intent("intent-b")
        .expect("publish second");
    assert_eq!(unleased, vec![first_file_hash]);
    assert_eq!(
        idx.published_recipe_for_file(&first_file_hash)
            .expect("superseded lookup"),
        None
    );
    let second_file_hash: [u8; 32] = second.file_hash().into();
    assert_eq!(
        idx.published_recipe_for_file(&second_file_hash)
            .expect("current lookup"),
        Some(second)
    );
    let heads: i64 = idx
        .conn
        .query_row("SELECT COUNT(*) FROM path_heads", [], |row| row.get(0))
        .expect("count heads");
    assert_eq!(heads, 1);
}

#[test]
fn releasing_one_path_preserves_shared_file_authority() {
    let idx = open_in_memory();
    let first_path = b"models/first.bin";
    let second_path = b"models/second.bin";
    let recipe = insert_test_recipe_lease(&idx, "batch-a", first_path, 0x91, 0x92);
    idx.mark_batch_published("batch-a").expect("publish first");
    idx.insert_batch("batch-b").expect("second batch");
    idx.insert_recipe_lease(
        "batch-b",
        second_path,
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .expect("second recipe lease");
    idx.mark_batch_published("batch-b").expect("publish second");
    let file_hash: [u8; 32] = recipe.file_hash().into();

    assert_eq!(
        idx.release_path_head(first_path, &file_hash)
            .expect("release first"),
        Some(Vec::new())
    );
    assert_eq!(
        idx.published_recipe_for_file(&file_hash)
            .expect("shared file remains published"),
        Some(recipe)
    );
    assert_eq!(
        idx.release_path_head(second_path, &file_hash)
            .expect("release second"),
        Some(vec![file_hash])
    );
}

#[test]
fn preparation_finalization_rejects_member_without_recipe_lease() {
    let idx = open_in_memory();
    idx.insert_add_preparation("preparation-a")
        .expect("preparation");
    idx.insert_batch("batch-a").expect("batch");
    idx.attach_add_preparation_batch("preparation-a", "batch-a")
        .expect("attach batch");

    assert_staging_corrupt_contains(
        idx.finalize_add_preparation("preparation-a"),
        "has no sealed recipe lease",
    );
}

#[test]
fn failed_prepared_reuse_claim_does_not_leave_retention() {
    for insertion_failure in [false, true] {
        let idx = open_in_memory();
        idx.insert_add_preparation("reuse").expect("preparation");
        idx.insert_batch("reuse-batch").expect("batch");
        idx.attach_add_preparation_batch("reuse", "reuse-batch")
            .expect("attach");
        let xorb = test_hash(0xA1);
        idx.conn.execute("INSERT INTO prepared_payloads (xorb_hash, payload_hash, bytes) VALUES (?1, ?2, 16)", params![xorb.as_slice(), test_hash(0xA2).as_slice()]).expect("prepared payload");
        for (position, chunk) in [test_hash(0xA3), test_hash(0xA4)].iter().enumerate() {
            idx.conn.execute("INSERT INTO prepared_payload_chunks (xorb_hash, chunk_index, chunk_hash, uncompressed_size) VALUES (?1, ?2, ?3, 8)", params![xorb.as_slice(), position, chunk.as_slice()]).expect("prepared placement");
        }
        if insertion_failure {
            idx.conn.execute_batch("CREATE TEMP TRIGGER reject_reuse_retention BEFORE INSERT ON preparation_payloads BEGIN SELECT RAISE(ABORT, 'retention failure'); END;").expect("failure injection");
        }
        let error = idx
            .claim_prepared_chunks(
                "reuse",
                "reuse-batch",
                &[(test_hash(0xA3), 8), (test_hash(0xA4), 9)],
            )
            .expect_err("claim fails");
        let leases: i64 = idx
            .conn
            .query_row(
                "SELECT COUNT(*) FROM preparation_payloads WHERE preparation_id = 'reuse'",
                [],
                |row| row.get(0),
            )
            .expect("retention count");
        let expected_error = if insertion_failure {
            matches!(error, StagingError::Io(ref source) if source.get_ref().is_some_and(|source| source.is::<rusqlite::Error>()))
        } else {
            matches!(error, StagingError::StagingCorrupt(_))
        };
        assert!(
            expected_error && leases == 0,
            "failed claim must roll back retention and preserve the cause"
        );
    }
}

#[test]
fn repeated_chunk_claim_has_one_winning_occurrence() {
    let idx = open_in_memory();
    idx.insert_add_preparation("preparation-a")
        .expect("preparation");
    idx.insert_batch("batch-a").expect("batch");
    idx.attach_add_preparation_batch("preparation-a", "batch-a")
        .expect("attach batch");
    let chunk_hash = test_hash(0x93);

    assert_eq!(
        idx.claim_prepared_chunks(
            "preparation-a",
            "batch-a",
            &[(chunk_hash, 8), (chunk_hash, 8)],
        )
        .expect("claim repeated chunk"),
        vec![PreparedChunkClaim::Claimed, PreparedChunkClaim::Pending]
    );
}

#[test]
fn prepared_claim_pages_large_unique_batch() {
    const CLAIMS: usize = 1024;

    let idx = open_in_memory();
    idx.insert_add_preparation("preparation-large")
        .expect("preparation");
    idx.insert_batch("batch-large").expect("batch");
    idx.attach_add_preparation_batch("preparation-large", "batch-large")
        .expect("attach batch");
    let chunks = (0..CLAIMS)
        .map(|index| {
            let mut hash = [0; 32];
            hash[..8].copy_from_slice(&u64::try_from(index).expect("hash index").to_le_bytes());
            (hash, 8)
        })
        .collect::<Vec<_>>();

    let outcomes = idx
        .claim_prepared_chunks("preparation-large", "batch-large", &chunks)
        .expect("paged prepared claims");
    assert_eq!(outcomes.len(), CLAIMS);
    assert!(
        outcomes
            .iter()
            .all(|outcome| *outcome == PreparedChunkClaim::Claimed)
    );
}

#[test]
fn unattached_batch_cannot_claim_prepared_chunks() {
    let idx = open_in_memory();
    idx.insert_add_preparation("preparation-a")
        .expect("preparation");
    idx.insert_batch("batch-a").expect("batch");

    assert!(matches!(
        idx.claim_prepared_chunks("preparation-a", "batch-a", &[(test_hash(0x94), 8)],),
        Err(StagingError::NotFound { .. })
    ));
}

proptest! {
    #[test]
    fn overlap_graph_claims_each_unique_chunk_once(
        files in prop::collection::vec(
            prop::collection::vec(0_u8..24, 1..32),
            1..8,
        )
    ) {
        let idx = open_in_memory();
        idx.insert_add_preparation("preparation-a").expect("preparation");
        let mut winners = HashMap::<u8, usize>::new();
        let mut expected = std::collections::HashSet::new();
        for (file_index, chunks) in files.iter().enumerate() {
            let batch_id = format!("batch-{file_index}");
            idx.insert_batch(&batch_id).expect("batch");
            idx.attach_add_preparation_batch("preparation-a", &batch_id)
                .expect("attach batch");
            let claims = chunks
                .iter()
                .map(|seed| {
                    expected.insert(*seed);
                    (test_hash(*seed), 8)
                })
                .collect::<Vec<_>>();
            let outcomes = idx
                .claim_prepared_chunks("preparation-a", &batch_id, &claims)
                .expect("claim file chunks");
            for (seed, outcome) in chunks.iter().zip(outcomes) {
                if outcome == PreparedChunkClaim::Claimed {
                    *winners.entry(*seed).or_default() += 1;
                }
            }
        }

        prop_assert_eq!(winners.len(), expected.len());
        prop_assert!(winners.values().all(|count| *count == 1));
    }
}

#[test]
fn open_push_snapshot_pins_superseded_path_until_retirement() {
    let idx = open_in_memory();
    let path = b"models/snapshot.bin";
    let first = insert_test_recipe_lease(&idx, "batch-a", path, 0xC1, 0xC2);
    idx.mark_batch_published("batch-a").expect("publish first");
    idx.create_push_snapshot("push-a", std::slice::from_ref(&first))
        .expect("snapshot first");

    let second = insert_test_recipe_lease(&idx, "batch-b", path, 0xD1, 0xD2);
    assert!(
        idx.mark_batch_published("batch-b")
            .expect("publish second")
            .is_empty(),
        "the open snapshot must retain the superseded file"
    );
    let old_lease: bool = idx
        .conn
        .query_row(
            "SELECT EXISTS(
                    SELECT 1 FROM path_leases WHERE recipe_hash = ?1
                )",
            params![first.hash().as_slice()],
            |row| row.get(0),
        )
        .expect("old lease");
    assert!(!old_lease);
    let snapshot_pin: bool = idx
        .conn
        .query_row(
            "SELECT EXISTS(
                    SELECT 1 FROM push_snapshot_recipes WHERE recipe_hash = ?1
                )",
            params![first.hash().as_slice()],
            |row| row.get(0),
        )
        .expect("snapshot recipe pin");
    assert!(snapshot_pin);
    let health = idx.lifecycle_health().expect("snapshot lifecycle health");
    assert_eq!(health.path_heads, 1);
    assert_eq!(health.path_leases, 1);
    assert_eq!(health.snapshot_pinned_superseded_leases, 1);
    assert_eq!(health.reclaimable_superseded_leases, 0);
    assert_eq!(health.reclaimable_files, 0);

    idx.commit_push_snapshot("push-a").expect("commit snapshot");
    let first_file_hash: [u8; 32] = first.file_hash().into();
    assert_eq!(
        idx.retire_push_snapshot("push-a").expect("retire snapshot"),
        vec![first_file_hash]
    );
    let second_file_hash: [u8; 32] = second.file_hash().into();
    assert_eq!(
        idx.published_recipe_for_file(&second_file_hash)
            .expect("current lookup"),
        Some(second)
    );
}

#[test]
fn discarding_open_snapshot_releases_superseded_path_lease() {
    let idx = open_in_memory();
    let path = b"models/cancelled.bin";
    let first = insert_test_recipe_lease(&idx, "batch-a", path, 0xE1, 0xE2);
    idx.mark_batch_published("batch-a").expect("publish first");
    idx.create_push_snapshot("push-a", std::slice::from_ref(&first))
        .expect("snapshot first");

    let second = insert_test_recipe_lease(&idx, "batch-b", path, 0xF1, 0xF2);
    assert!(
        idx.mark_batch_published("batch-b")
            .expect("publish second")
            .is_empty()
    );

    let first_file_hash: [u8; 32] = first.file_hash().into();
    assert_eq!(
        idx.discard_open_push_snapshot("push-a")
            .expect("discard cancelled snapshot"),
        vec![first_file_hash]
    );
    let second_file_hash: [u8; 32] = second.file_hash().into();
    assert_eq!(
        idx.published_recipe_for_file(&second_file_hash)
            .expect("current lookup"),
        Some(second)
    );
    let old_lease: bool = idx
        .conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM path_leases WHERE recipe_hash = ?1)",
            params![first.hash().as_slice()],
            |row| row.get(0),
        )
        .expect("old lease");
    assert!(!old_lease);
    assert_eq!(
        idx.published_recipe_for_file(&first_file_hash)
            .expect("superseded lookup"),
        None
    );
}

#[test]
fn repeated_path_publication_keeps_one_head_and_one_ordinary_lease() {
    let idx = open_in_memory();
    let path = b"models/repeated.bin";
    let mut previous_file_hash: Option<[u8; 32]> = None;
    let mut current_recipe = None;

    for generation in 0..=250_u16 {
        let file_seed = u8::try_from(generation % 251).expect("bounded seed");
        let recipe_seed = file_seed.wrapping_add(1);
        let batch_id = format!("batch-{generation}");
        let recipe = insert_test_recipe_lease(&idx, &batch_id, path, file_seed, recipe_seed);
        let unowned = idx
            .mark_batch_published(&batch_id)
            .expect("publish replacement");
        if let Some(previous) = previous_file_hash {
            assert_eq!(unowned, vec![previous]);
        } else {
            assert!(unowned.is_empty());
        }
        previous_file_hash = Some(recipe.file_hash().into());
        current_recipe = Some(recipe);
    }

    let current_recipe = current_recipe.expect("current recipe");
    for repetition in 0..1_000_u16 {
        let batch_id = format!("batch-identical-{repetition}");
        idx.insert_batch(&batch_id).expect("identical batch");
        idx.insert_recipe_lease(
            &batch_id,
            path,
            &current_recipe,
            RecipeVerification::CallerVerified,
        )
        .expect("identical recipe lease");
        assert!(
            idx.mark_batch_published(&batch_id)
                .expect("publish identical replacement")
                .is_empty(),
            "an identical re-add transfers ownership without reclaiming shared payload"
        );
    }

    let counts: (i64, i64, i64) = idx
        .conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM path_heads),
                        (SELECT COUNT(*) FROM path_leases),
                        (SELECT COUNT(*) FROM staging_batches)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("count canonical ownership");
    assert_eq!(counts, (1, 1, 1));
}

#[test]
fn rollback_preserves_snapshot_pin_and_rejects_published_batch() {
    let idx = open_in_memory();
    let path = b"models/rollback.bin";
    let first = insert_test_recipe_lease(&idx, "batch-first", path, 0x41, 0x42);
    idx.mark_batch_published("batch-first")
        .expect("publish first");
    idx.create_push_snapshot("push-first", std::slice::from_ref(&first))
        .expect("snapshot first");

    insert_test_recipe_lease(&idx, "batch-current", path, 0x51, 0x52);
    idx.mark_batch_published("batch-current")
        .expect("publish replacement");
    idx.insert_batch("batch-retry").expect("retry batch");
    idx.insert_recipe_lease(
        "batch-retry",
        b"models/retry.bin",
        &first,
        RecipeVerification::CallerVerified,
    )
    .expect("retry recipe lease");
    assert!(
        idx.rollback_batch("batch-retry")
            .expect("rollback open retry")
            .is_empty(),
        "the immutable snapshot recipe pin remains an owner"
    );

    idx.insert_batch("batch-intent-retry")
        .expect("intent retry batch");
    idx.insert_recipe_lease(
        "batch-intent-retry",
        b"models/intent-retry.bin",
        &first,
        RecipeVerification::CallerVerified,
    )
    .expect("intent retry recipe lease");
    idx.create_publication_intent(
        "intent-retry",
        &[(
            "batch-intent-retry".to_owned(),
            b"models/intent-retry.bin".to_vec(),
            "pointer".to_owned(),
            "absent".to_owned(),
        )],
    )
    .expect("retry publication intent");
    assert!(
        idx.rollback_publication_intent("intent-retry")
            .expect("rollback publication retry")
            .is_empty(),
        "publication rollback must also preserve the snapshot pin"
    );

    let error = idx
        .rollback_batch("batch-current")
        .expect_err("published ownership cannot roll back");
    assert!(matches!(error, StagingError::StagingCorrupt(_)));
    let first_file_hash: [u8; 32] = first.file_hash().into();
    assert_eq!(
        idx.discard_open_push_snapshot("push-first")
            .expect("release snapshot"),
        vec![first_file_hash]
    );
}

#[test]
fn segment_recording_retention_releases_only_after_last_batch() {
    let idx = open_in_memory();
    let file = test_hash(0xB1);
    let chunk = test_hash(0xB2);
    let segment = idx.allocate_segment_id().expect("segment");
    insert_test_file(&idx, &file, 8);
    idx.insert_pending(&[PendingRow {
        chunk_hash: chunk,
        file_hash: file,
        chunk_index: 0,
        size: 8,
        segment_id: segment,
        segment_offset: 0,
    }])
    .expect("payload");
    for batch in ["first", "second"] {
        idx.insert_batch(batch).expect("batch");
        idx.append_recipe_recording_terms(batch, 0, 0, &[(chunk.into(), 8)])
            .expect("record");
    }
    idx.remove_files(&[file]).expect("retire original");
    idx.rollback_batch("first").expect("retire first recording");
    let retained = idx.locate(&chunk).expect("lookup retained");
    idx.rollback_batch("second")
        .expect("retire second recording");
    assert!(retained.is_some() && idx.locate(&chunk).expect("lookup retired").is_none());
}

#[test]
fn incomplete_compaction_rolls_back_inventory_and_occurrences() {
    let idx = open_in_memory();
    let file = test_hash(0xB3);
    let old = idx.allocate_segment_id().expect("old segment");
    insert_test_file(&idx, &file, 16);
    let chunks = [test_hash(0xB4), test_hash(0xB5)];
    for (position, hash) in chunks.iter().enumerate() {
        idx.insert_pending(&[PendingRow {
            chunk_hash: *hash,
            file_hash: file,
            chunk_index: position as i64,
            size: 8,
            segment_id: old,
            segment_offset: position as u64 * 16,
        }])
        .expect("payload");
    }
    let before = idx.locate_batch(&chunks).expect("before");
    let (transaction, new) = idx.begin_compaction().expect("reserve output");
    let error = Index::swap_locators(transaction, old, new, 16, &[(chunks[0], 0)])
        .expect_err("partial coverage");
    let pending_segment: u64 = idx
        .conn
        .query_row(
            "SELECT segment_id FROM pending_chunks WHERE chunk_hash = ?1",
            params![chunks[0].as_slice()],
            |row| row.get(0),
        )
        .expect("occurrence");
    assert!(
        matches!(error, StagingError::StagingCorrupt(_))
            && idx.locate_batch(&chunks).expect("after") == before
            && pending_segment == old
    );
}

#[test]
fn released_compaction_inventory_upgrades_on_writable_and_shared_open() {
    for shared in [false, true] {
        let temp = tempfile::NamedTempFile::new().expect("database");
        let idx = Index::open(temp.path()).expect("index");
        insert_test_recipe_lease(&idx, "source", b"source", 0xB6, 0xB7);
        let chunk = test_hash(0xB7);
        let old = idx
            .locate(&chunk)
            .expect("old locator")
            .expect("payload")
            .segment_id;
        let new = idx.allocate_segment_id().expect("new segment");
        // The released compactor updated chunks, then removed the old
        // segment, leaving payload inventory at its original locator.
        idx.conn
            .execute(
                "UPDATE chunks SET segment_id = ?1, segment_offset = 16 WHERE chunk_hash = ?2",
                params![new, chunk.as_slice()],
            )
            .expect("released relocation");
        idx.drop_segment(old).expect("released retirement");
        idx.conn
            .execute_batch("DROP TABLE external_publications;")
            .unwrap();
        idx.conn
            .execute(
                "UPDATE staging_meta SET value = '1' WHERE key = 'layout_version'",
                [],
            )
            .expect("released admission");
        drop(idx);
        let reopened = if shared {
            Index::open_readonly(temp.path())
        } else {
            Index::open(temp.path())
        }
        .expect("upgrade");
        let locator = reopened
            .locate(&chunk)
            .expect("repaired locator")
            .expect("payload");
        let version: String = reopened
            .conn
            .query_row(
                "SELECT value FROM staging_meta WHERE key = 'layout_version'",
                [],
                |row| row.get(0),
            )
            .expect("admission");
        assert!(locator.segment_id == new && locator.offset == 16 && version == LAYOUT_VERSION);
    }
}

#[test]
fn failed_inventory_upgrade_preserves_released_admission_and_locator() {
    for fail_late in [false, true] {
        let mut idx = open_in_memory();
        insert_test_recipe_lease(&idx, "source", b"source", 0xB8, 0xB9);
        let chunk = test_hash(0xB9);
        let before = idx.locate(&chunk).expect("before");
        idx.conn
            .execute(
                "UPDATE chunks SET segment_offset = 16 WHERE chunk_hash = ?1",
                params![chunk.as_slice()],
            )
            .expect("released relocation");
        idx.conn
            .execute_batch("DROP TABLE external_publications;")
            .unwrap();
        idx.conn
            .execute(
                "UPDATE staging_meta SET value = '1' WHERE key = 'layout_version'",
                [],
            )
            .expect("released admission");
        let table = if fail_late {
            "staging_meta"
        } else {
            "chunk_payloads"
        };
        idx.conn.execute_batch(&format!("CREATE TEMP TRIGGER reject_upgrade BEFORE UPDATE ON {table} BEGIN SELECT RAISE(ABORT, 'upgrade failure'); END;")).expect("inject failure");
        let error = idx.open_canonical_schema().expect_err("upgrade fails");
        let version: String = idx
            .conn
            .query_row(
                "SELECT value FROM staging_meta WHERE key = 'layout_version'",
                [],
                |row| row.get(0),
            )
            .expect("admission");
        assert!(
            matches!(error, StagingError::Io(ref source) if source.get_ref().is_some_and(|source| source.is::<rusqlite::Error>()))
                && version == "1"
                && idx.locate(&chunk).expect("after") == before
                && !idx
                    .application_objects("table")
                    .unwrap()
                    .iter()
                    .any(|name| name == "external_publications")
        );
    }
}

#[test]
fn canonical_schema_reopens_without_change() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path();

    let idx1 = Index::open(path).expect("first open");
    drop(idx1);
    let idx2 = Index::open(path).expect("second open");

    let version: String = idx2
        .conn
        .query_row(
            "SELECT value FROM staging_meta WHERE key = 'layout_version'",
            [],
            |row| row.get(0),
        )
        .expect("read version");
    assert_eq!(version, LAYOUT_VERSION);
}

#[test]
fn canonical_schema_rejects_external_handoffs_without_lease_cascade() {
    let temp = tempfile::NamedTempFile::new().unwrap();
    let idx = Index::open(temp.path()).unwrap();
    idx.conn
        .execute_batch(
            "DROP TABLE external_publications;
            CREATE TABLE external_publications(batch_id TEXT NOT NULL, path_bytes BLOB NOT NULL,
                PRIMARY KEY(batch_id, path_bytes));",
        )
        .unwrap();
    drop(idx);
    assert_staging_corrupt_contains(Index::open(temp.path()), "canonical v3");
}

#[test]
fn canonical_schema_rejects_missing_required_index() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path();

    let idx = Index::open(path).expect("first open");
    idx.conn
        .execute("DROP INDEX IF EXISTS recipe_payload_leases_by_chunk", [])
        .expect("drop chunk lease index");
    drop(idx);

    assert_staging_corrupt_contains(Index::open(path), "canonical v3");
}

#[test]
fn canonical_schema_rejects_retired_publication_intent_shape() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path();

    let idx = Index::open(path).expect("first open");
    idx.conn
        .execute_batch(
            "DROP TABLE publication_intent_entries;
                 CREATE TABLE publication_intent_entries (
                    intent_id             TEXT NOT NULL,
                    batch_id              TEXT NOT NULL,
                    path_bytes            BLOB NOT NULL,
                    recipe_hash           BLOB NOT NULL,
                    expected_pointer_oid  TEXT NOT NULL,
                    PRIMARY KEY (intent_id, path_bytes)
                 );
                 CREATE INDEX publication_entries_by_batch
                    ON publication_intent_entries(batch_id, path_bytes);",
        )
        .expect("install retired publication table");
    drop(idx);

    assert_staging_corrupt_contains(Index::open(path), "canonical v3");
}

#[test]
fn canonical_schema_rejects_remote_authority_without_placement_identity() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path();

    let idx = Index::open(path).expect("first open");
    idx.conn
        .execute(
            "ALTER TABLE recording_remote_chunks DROP COLUMN placement_id",
            [],
        )
        .expect("install retired remote authority table");
    drop(idx);

    assert_staging_corrupt_contains(Index::open(path), "canonical v3");
}

#[test]
fn open_push_snapshot_pins_only_its_exact_recipe() {
    let idx = open_in_memory();
    let segment_id = idx.allocate_segment_id().expect("allocate segment");
    let file_hash = test_hash(0x71);
    let chunk_hash = test_hash(0x72);
    insert_test_file(&idx, &file_hash, 8);
    idx.conn
        .execute(
            "INSERT INTO chunks
                 (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 8, ?3, 0)",
            params![chunk_hash.as_slice(), file_hash.as_slice(), segment_id],
        )
        .expect("insert chunk");
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        crab_xet::hash::MerkleHash::from(file_hash),
        8,
        &[(crab_xet::hash::MerkleHash::from(chunk_hash), 8)],
    )
    .expect("recipe");
    idx.insert_batch("batch-a").expect("batch");
    idx.insert_recipe_lease(
        "batch-a",
        b"large.bin",
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .expect("recipe lease");
    idx.mark_batch_published("batch-a").expect("publish");

    idx.create_push_snapshot("push-a", std::slice::from_ref(&recipe))
        .expect("snapshot");
    assert!(
        idx.retire_push_snapshot("push-a").is_err(),
        "an open snapshot cannot be retired before manifest commit"
    );

    idx.insert_batch("batch-b").expect("concurrent batch");
    idx.insert_recipe_lease(
        "batch-b",
        b"copy.bin",
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .expect("concurrent recipe lease");
    idx.mark_batch_published("batch-b")
        .expect("publish concurrent batch");

    idx.commit_push_snapshot("push-a").expect("commit snapshot");
    assert!(
        idx.retire_push_snapshot("push-a")
            .expect("committed retirement")
            .is_empty(),
        "a lease published after the snapshot must retain the shared recipe"
    );
    let remaining: Vec<String> = idx
        .conn
        .prepare("SELECT batch_id FROM path_leases ORDER BY batch_id")
        .expect("prepare remaining leases")
        .query_map([], |row| row.get(0))
        .expect("query remaining leases")
        .collect::<std::result::Result<_, _>>()
        .expect("collect remaining leases");
    assert_eq!(remaining, vec!["batch-b".to_owned()]);
    idx.remove_push_snapshot("push-a").expect("remove snapshot");
}

#[test]
fn only_published_recipe_leases_are_visible_to_push() {
    let idx = open_in_memory();
    let segment_id = idx.allocate_segment_id().expect("allocate segment");
    let file_hash = test_hash(0x81);
    let chunk_hash = test_hash(0x82);
    insert_test_file(&idx, &file_hash, 8);
    idx.conn
        .execute(
            "INSERT INTO chunks
                 (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 8, ?3, 0)",
            params![chunk_hash.as_slice(), file_hash.as_slice(), segment_id],
        )
        .expect("insert chunk");
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        crab_xet::hash::MerkleHash::from(file_hash),
        8,
        &[(crab_xet::hash::MerkleHash::from(chunk_hash), 8)],
    )
    .expect("recipe");

    assert!(
        idx.published_recipe_for_file(&file_hash)
            .expect("headless lookup")
            .is_none(),
        "file/chunk rows without a published recipe lease cannot publish"
    );

    idx.insert_batch("batch-open").expect("batch");
    idx.insert_recipe_lease(
        "batch-open",
        b"large.bin",
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .expect("recipe lease");
    assert!(
        idx.published_recipe_for_file(&file_hash)
            .expect("open lookup")
            .is_none(),
        "an open batch is not visible before its Git index commit"
    );

    idx.mark_batch_published("batch-open").expect("publish");
    assert_eq!(
        idx.published_recipe_for_file(&file_hash)
            .expect("published lookup"),
        Some(recipe)
    );
}

#[test]
fn recipe_lease_publishes_large_repeated_recipe_exactly_once_per_occurrence() {
    const OCCURRENCES: usize = 10_000;

    let idx = open_in_memory();
    let segment_id = idx.allocate_segment_id().expect("allocate segment");
    let file_hash = test_hash(0x83);
    let chunk_hash = test_hash(0x84);
    let file_size = i64::try_from(OCCURRENCES * 8).expect("file size");
    insert_test_file(&idx, &file_hash, file_size);
    idx.conn
        .execute(
            "INSERT INTO chunks
                 (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 8, ?3, 0)",
            params![chunk_hash.as_slice(), file_hash.as_slice(), segment_id],
        )
        .expect("insert chunk payload");
    let chunks = vec![(crab_xet::hash::MerkleHash::from(chunk_hash), 8); OCCURRENCES];
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        crab_xet::hash::MerkleHash::from(file_hash),
        u64::try_from(file_size).expect("nonnegative file size"),
        &chunks,
    )
    .expect("recipe");
    idx.insert_batch("batch-large").expect("batch");
    let mut occurrence = 0u64;
    let mut offset = 0u64;
    for page in chunks.chunks(crate::stream::STAGE_BATCH_CHUNKS) {
        idx.append_recipe_recording_terms("batch-large", occurrence, offset, page)
            .expect("record repeated recipe terms");
        occurrence += u64::try_from(page.len()).expect("page length");
        offset += page.iter().map(|(_, size)| size).sum::<u64>();
    }
    let recording_tail: (i64, i64) = idx
        .conn
        .query_row(
            "SELECT recording_term_count, recording_byte_size
                 FROM staging_batches WHERE batch_id = 'batch-large'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("recording tail");
    assert_eq!(
        recording_tail,
        (
            i64::try_from(OCCURRENCES).expect("occurrence count"),
            file_size
        )
    );

    idx.insert_recipe_lease(
        "batch-large",
        b"large.bin",
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .expect("recipe lease");

    let counts: (i64, i64) = idx
        .conn
        .query_row(
            "SELECT
                    (SELECT COUNT(*) FROM recipe_occurrences),
                    (SELECT COUNT(*) FROM recipe_payload_leases)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("recipe row counts");
    assert_eq!(
        counts,
        (i64::try_from(OCCURRENCES).expect("occurrence count"), 1)
    );
}

#[test]
fn recipe_recording_rejects_corrupt_persisted_tail() {
    let idx = open_in_memory();
    idx.insert_batch("batch-tail").expect("batch");
    idx.conn
        .execute(
            "UPDATE staging_batches
                 SET recording_term_count = -1
                 WHERE batch_id = 'batch-tail'",
            [],
        )
        .expect("corrupt recording tail");

    assert_staging_corrupt_contains(
        idx.append_recipe_recording_terms(
            "batch-tail",
            0,
            0,
            &[(crab_xet::hash::MerkleHash::from(test_hash(0x87)), 8)],
        ),
        "recipe recording count is negative",
    );
}

#[test]
fn recipe_lease_rolls_back_when_payload_is_missing() {
    let idx = open_in_memory();
    let file_hash = test_hash(0x85);
    let missing_chunk = test_hash(0x86);
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        crab_xet::hash::MerkleHash::from(file_hash),
        8,
        &[(crab_xet::hash::MerkleHash::from(missing_chunk), 8)],
    )
    .expect("recipe");
    idx.insert_batch("batch-missing").expect("batch");
    idx.append_recipe_recording_terms(
        "batch-missing",
        0,
        0,
        &[(crab_xet::hash::MerkleHash::from(missing_chunk), 8)],
    )
    .expect("record missing recipe term");

    assert_staging_corrupt_contains(
        idx.insert_recipe_lease(
            "batch-missing",
            b"missing.bin",
            &recipe,
            RecipeVerification::CallerVerified,
        ),
        "no exact staged payload",
    );

    let counts: (i64, i64, i64) = idx
        .conn
        .query_row(
            "SELECT
                    (SELECT COUNT(*) FROM file_recipes),
                    (SELECT COUNT(*) FROM recipe_occurrences),
                    (SELECT COUNT(*) FROM path_leases)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("rollback counts");
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn removing_multiple_files_preserves_shared_prepared_payload() {
    let idx = open_in_memory();
    let first = insert_test_recipe_lease(&idx, "first", b"first.bin", 0x61, 0x51);
    let second = insert_test_recipe_lease(&idx, "second", b"second.bin", 0x62, 0x52);
    let survivor = insert_test_recipe_lease(&idx, "survivor", b"survivor.bin", 0x63, 0x53);
    let xorb = test_hash(0x64);
    idx.conn
        .execute(
            "INSERT INTO prepared_payloads (xorb_hash, payload_hash, bytes) VALUES (?1, ?1, 24)",
            params![xorb.as_slice()],
        )
        .unwrap();
    for recipe in [&first, &second, &survivor] {
        idx.conn
            .execute(
                "INSERT INTO prepared_leases (recipe_hash, xorb_hash) VALUES (?1, ?2)",
                params![recipe.hash().as_slice(), xorb.as_slice()],
            )
            .unwrap();
    }
    idx.rollback_batch("first").unwrap();
    idx.rollback_batch("second").unwrap();
    let (retired, payloads) = idx
        .remove_files(&[first.file_hash().into(), second.file_hash().into()])
        .unwrap();
    let surviving_rows: (i64, i64, i64) = idx
        .conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM files),
                    (SELECT COUNT(*) FROM prepared_payloads),
                    (SELECT COUNT(*) FROM prepared_leases)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (
            retired.iter().map(|stats| stats.rows_deleted).sum::<u64>(),
            payloads,
            surviving_rows
        ),
        (2, Vec::new(), (1, 1, 1)),
    );
}

#[test]
fn remove_files_rolls_back_the_whole_batch_on_failure() {
    let idx = open_in_memory();
    let first = test_hash(0x71);
    let second = test_hash(0x72);
    insert_test_file(&idx, &first, 8);
    insert_test_file(&idx, &second, 8);
    idx.conn.execute_batch(
        "CREATE TRIGGER fail_second_removal BEFORE DELETE ON files
             WHEN OLD.file_hash = X'7272727272727272727272727272727272727272727272727272727272727272'
             BEGIN SELECT RAISE(ABORT, 'injected retirement failure'); END;"
    ).unwrap();
    assert!(idx.remove_files(&[first, second]).is_err());
    assert!(
        idx.file_exists(&first).unwrap(),
        "failed retirement must retain every file"
    );
}

#[test]
fn retiring_last_recipe_reclaims_payload_inventory() {
    let idx = open_in_memory();
    let segment_id = idx.allocate_segment_id().expect("allocate segment");
    let file_hash = test_hash(0x91);
    let chunk_hash = test_hash(0x92);
    let xorb_hash = test_hash(0x93);
    insert_test_file(&idx, &file_hash, 8);
    idx.conn
        .execute(
            "INSERT INTO chunks
                 (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 8, ?3, 0)",
            params![chunk_hash.as_slice(), file_hash.as_slice(), segment_id],
        )
        .expect("insert chunk");
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        crab_xet::hash::MerkleHash::from(file_hash),
        8,
        &[(crab_xet::hash::MerkleHash::from(chunk_hash), 8)],
    )
    .expect("recipe");
    idx.insert_batch("batch-retire").expect("batch");
    idx.insert_recipe_lease(
        "batch-retire",
        b"large.bin",
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .expect("recipe lease");
    idx.mark_batch_published("batch-retire").expect("publish");
    idx.conn
        .execute(
            "INSERT INTO prepared_payloads (xorb_hash, payload_hash, bytes)
                 VALUES (?1, ?2, 16)",
            params![xorb_hash.as_slice(), xorb_hash.as_slice()],
        )
        .expect("prepared payload");
    idx.conn
        .execute(
            "INSERT INTO prepared_leases (recipe_hash, xorb_hash) VALUES (?1, ?2)",
            params![recipe.hash().as_slice(), xorb_hash.as_slice()],
        )
        .expect("prepared lease");

    idx.create_push_snapshot("push-retire", std::slice::from_ref(&recipe))
        .expect("snapshot");
    idx.commit_push_snapshot("push-retire")
        .expect("commit snapshot");
    assert_eq!(
        idx.retire_push_snapshot("push-retire")
            .expect("retire exact snapshot"),
        vec![file_hash]
    );
    idx.remove_files(&[file_hash]).expect("remove file");
    idx.remove_push_snapshot("push-retire")
        .expect("remove snapshot");

    let remaining: (i64, i64, i64, i64) = idx
        .conn
        .query_row(
            "SELECT
                    (SELECT COUNT(*) FROM file_recipes),
                    (SELECT COUNT(*) FROM recipe_payload_leases),
                    (SELECT COUNT(*) FROM chunk_payloads),
                    (SELECT COUNT(*) FROM prepared_payloads)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("remaining ownership rows");
    assert_eq!(remaining, (0, 0, 0, 0));
}

#[test]
fn prepared_xorb_chunk_lookup_returns_batched_placements() {
    let idx = open_in_memory();
    let first_xorb = test_hash(0xA1);
    let second_xorb = test_hash(0xA2);
    let first_chunk = test_hash(0xB1);
    let second_chunk = test_hash(0xB2);
    for (xorb_hash, chunk_hash) in [(first_xorb, first_chunk), (second_xorb, second_chunk)] {
        idx.conn
            .execute(
                "INSERT INTO prepared_payloads (xorb_hash, payload_hash, bytes)
                     VALUES (?1, ?2, 64)",
                params![xorb_hash.as_slice(), xorb_hash.as_slice()],
            )
            .expect("prepared payload");
        idx.conn
            .execute(
                "INSERT INTO prepared_payload_chunks
                     (xorb_hash, chunk_index, chunk_hash, uncompressed_size)
                     VALUES (?1, 0, ?2, 32)",
                params![xorb_hash.as_slice(), chunk_hash.as_slice()],
            )
            .expect("prepared placement");
    }

    let stored = idx
        .prepared_xorbs_for_chunks(&[first_chunk, second_chunk, first_chunk])
        .expect("prepared xorb lookup");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].xorb_hash, first_xorb);
    assert_eq!(stored[0].placements.len(), 1);
    assert_eq!(stored[0].placements[0].chunk_hash, first_chunk);
    assert_eq!(stored[1].xorb_hash, second_xorb);
    assert_eq!(stored[1].placements.len(), 1);
    assert_eq!(stored[1].placements[0].chunk_hash, second_chunk);
}

#[test]
fn prepared_xorb_recipe_lookup_returns_grouped_authority() {
    let idx = open_in_memory();
    let first_recipe = test_hash(0xC1);
    let second_recipe = test_hash(0xC2);
    let first_xorb = test_hash(0xD1);
    let second_xorb = test_hash(0xD2);
    let first_chunk = test_hash(0xE1);
    let second_chunk = test_hash(0xE2);
    for recipe_hash in [first_recipe, second_recipe] {
        idx.conn
            .execute(
                "INSERT INTO file_recipes
                     (recipe_hash, file_hash, file_size, chunk_count, sequence_hash,
                      page_count, page_root_hash, policy_id)
                     VALUES (?1, ?1, 0, 0, ?1, 0, ?1, 'test')",
                params![recipe_hash.as_slice()],
            )
            .expect("file recipe");
    }
    for (recipe_hash, xorb_hash, chunk_hash) in [
        (first_recipe, first_xorb, first_chunk),
        (second_recipe, second_xorb, second_chunk),
    ] {
        idx.conn
            .execute(
                "INSERT INTO prepared_payloads (xorb_hash, payload_hash, bytes)
                     VALUES (?1, ?2, 64)",
                params![xorb_hash.as_slice(), xorb_hash.as_slice()],
            )
            .expect("prepared payload");
        idx.conn
            .execute(
                "INSERT INTO prepared_leases (recipe_hash, xorb_hash) VALUES (?1, ?2)",
                params![recipe_hash.as_slice(), xorb_hash.as_slice()],
            )
            .expect("prepared lease");
        idx.conn
            .execute(
                "INSERT INTO prepared_payload_chunks
                     (xorb_hash, chunk_index, chunk_hash, uncompressed_size)
                     VALUES (?1, 0, ?2, 32)",
                params![xorb_hash.as_slice(), chunk_hash.as_slice()],
            )
            .expect("prepared placement");
    }
    idx.conn
        .execute(
            "INSERT INTO prepared_leases (recipe_hash, xorb_hash) VALUES (?1, ?2)",
            params![second_recipe.as_slice(), first_xorb.as_slice()],
        )
        .expect("shared prepared lease");

    let grouped = idx
        .prepared_xorbs_for_recipes(&[first_recipe, second_recipe, first_recipe])
        .expect("prepared recipe lookup");
    assert_eq!(grouped.len(), 2);
    assert_eq!(grouped[&first_recipe][0].xorb_hash, first_xorb);
    assert_eq!(
        grouped[&first_recipe][0].placements[0].chunk_hash,
        first_chunk
    );
    assert_eq!(grouped[&second_recipe].len(), 2);
    assert_eq!(grouped[&second_recipe][0].xorb_hash, first_xorb);
    assert_eq!(
        grouped[&second_recipe][0].placements[0].chunk_hash,
        first_chunk
    );
    assert_eq!(grouped[&second_recipe][1].xorb_hash, second_xorb);
    assert_eq!(
        grouped[&second_recipe][1].placements[0].chunk_hash,
        second_chunk
    );
}

#[test]
fn batch_locator_queries_page_large_unique_hashes() {
    let idx = open_in_memory();
    let hashes = (0..1024)
        .map(|index| {
            let mut hash = [0u8; 32];
            hash[..8].copy_from_slice(&(index as u64).to_le_bytes());
            hash
        })
        .collect::<Vec<_>>();

    let segment_locators = idx.locate_batch(&hashes).expect("segment locator lookup");
    assert_eq!(segment_locators.len(), hashes.len());
    assert!(segment_locators.iter().all(Option::is_none));

    let prepared_locators = idx
        .locate_prepared_batch(&hashes)
        .expect("prepared locator lookup");
    assert_eq!(prepared_locators.len(), hashes.len());
    assert!(prepared_locators.iter().all(Option::is_none));
}

#[test]
fn retired_schema_is_rejected_without_mutation() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path().to_path_buf();
    {
        let connection = Connection::open(&path).expect("open retired db");
        connection
            .execute("CREATE TABLE files (file_hash BLOB PRIMARY KEY)", [])
            .expect("create retired schema");
    }

    assert_staging_corrupt_contains(Index::open(&path), "canonical v3");

    let connection = Connection::open(&path).expect("reopen retired db");
    let tables: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
        )
        .expect("prepare table inventory")
        .query_map([], |row| row.get(0))
        .expect("query table inventory")
        .collect::<std::result::Result<_, _>>()
        .expect("collect table inventory");
    assert_eq!(tables, vec!["files"]);
}

#[test]
fn wal_mode_is_active() {
    let idx = open_in_memory();
    let mode: String = idx
        .conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("query journal_mode");
    assert_eq!(mode.to_lowercase(), "wal");
}

#[test]
fn foreign_keys_enforced() {
    let idx = open_in_memory();

    let seg_id = idx.allocate_segment_id().expect("alloc");
    let ch: &[u8] = &[0xAA; 32];
    let fh: &[u8] = &[0xBB; 32]; // non-existent file
    let result = idx.conn.execute(
        "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
             VALUES (?1, ?2, 0, 10, ?3, 0)",
        params![ch, fh, seg_id],
    );
    assert!(
        result.is_err(),
        "FK violation on file_hash should be rejected"
    );
}

#[test]
fn allocate_segment_id_returns_increasing_ids() {
    let idx = open_in_memory();
    let id1 = idx.allocate_segment_id().expect("alloc 1");
    let id2 = idx.allocate_segment_id().expect("alloc 2");
    assert!(id2 > id1, "segment ids should be monotonically increasing");
}

#[test]
fn insert_pending_and_flush_updates_segment_size() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    let fh = test_hash(0xF1);
    insert_test_file(&idx, &fh, 100);

    let rows = vec![
        PendingRow {
            chunk_hash: test_hash(0xC1),
            file_hash: fh,
            chunk_index: 0,
            size: 50,
            segment_id: seg_id,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: test_hash(0xC2),
            file_hash: fh,
            chunk_index: 1,
            size: 50,
            segment_id: seg_id,
            segment_offset: 58,
        },
    ];

    idx.insert_pending(&rows).expect("insert pending");

    let pending_count: i64 = idx
        .conn
        .query_row("SELECT COUNT(*) FROM pending_chunks", [], |r| r.get(0))
        .expect("count pending");
    assert_eq!(pending_count, 2);

    let flushed = idx.flush_pending(seg_id, 116).expect("flush");
    assert_eq!(flushed, 2);

    let pending_after: i64 = idx
        .conn
        .query_row("SELECT COUNT(*) FROM pending_chunks", [], |r| r.get(0))
        .expect("count pending after");
    assert_eq!(pending_after, 2);

    let chunk_count: i64 = idx
        .conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .expect("count chunks");
    assert_eq!(chunk_count, 0);

    let size: i64 = idx
        .conn
        .query_row(
            "SELECT size_bytes FROM segments WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("read segment");
    assert_eq!(size, 116);
}

#[test]
fn insert_pending_accepts_identical_retry_without_duplicate_row() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xF3);
    insert_test_file(&idx, &fh, 50);

    let row = PendingRow {
        chunk_hash: test_hash(0xC3),
        file_hash: fh,
        chunk_index: 0,
        size: 50,
        segment_id: seg_id,
        segment_offset: 0,
    };
    idx.insert_pending(std::slice::from_ref(&row))
        .expect("first insert");
    idx.insert_pending(std::slice::from_ref(&row))
        .expect("identical retry");

    let pending_count: i64 = idx
        .conn
        .query_row("SELECT COUNT(*) FROM pending_chunks", [], |r| r.get(0))
        .expect("count pending");
    assert_eq!(pending_count, 1);
}

#[test]
fn insert_pending_validates_large_retry_in_bounded_batches() {
    const ROWS: usize = 801;

    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let file_hash = test_hash(0xF5);
    let file_size = i64::try_from(ROWS * 8).expect("file size");
    insert_test_file(&idx, &file_hash, file_size);
    let rows = (0..ROWS)
        .map(|index| PendingRow {
            chunk_hash: test_hash(u8::try_from(index % 256).expect("chunk hash seed")),
            file_hash,
            chunk_index: i64::try_from(index).expect("chunk index"),
            size: 8,
            segment_id: seg_id,
            segment_offset: u64::try_from(index * 8).expect("segment offset"),
        })
        .collect::<Vec<_>>();

    idx.insert_pending(&rows).expect("first insert");
    idx.insert_pending(&rows).expect("identical retry");

    let pending_count: i64 = idx
        .conn
        .query_row("SELECT COUNT(*) FROM pending_chunks", [], |row| row.get(0))
        .expect("count pending");
    assert_eq!(pending_count, i64::try_from(ROWS).expect("row count"));
}

#[test]
fn insert_pending_rejects_conflicting_file_position() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xF4);
    insert_test_file(&idx, &fh, 100);

    idx.insert_pending(&[PendingRow {
        chunk_hash: test_hash(0xC4),
        file_hash: fh,
        chunk_index: 0,
        size: 50,
        segment_id: seg_id,
        segment_offset: 0,
    }])
    .expect("seed pending");

    let err = idx
        .insert_pending(&[PendingRow {
            chunk_hash: test_hash(0xC5),
            file_hash: fh,
            chunk_index: 0,
            size: 50,
            segment_id: seg_id,
            segment_offset: 58,
        }])
        .expect_err("conflicting pending row must fail");

    assert!(
        matches!(err, StagingError::StagingCorrupt(ref msg) if msg.contains("pending chunk collision")),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        idx.chunks_for_file(&fh).expect("chunks"),
        vec![test_hash(0xC4)]
    );
}

#[test]
fn batch_dedup_preserves_occurrences_and_committed_precedence() {
    let idx = open_in_memory();
    let file_hash = test_hash(0xA0);
    let segment_id = idx.allocate_segment_id().unwrap();
    insert_test_file(&idx, &file_hash, 3);
    let a = test_hash(1);
    let b = test_hash(2);
    let c = test_hash(3);
    for (table, position, hash, offset) in [
        ("chunks", 0, a, 10),
        ("chunks", 1, c, 20),
        ("pending_chunks", 0, a, 30),
        ("pending_chunks", 1, b, 40),
    ] {
        idx.conn.execute(
            &format!("INSERT INTO {table} (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                          VALUES (?1, ?2, ?3, 1, ?4, ?5)"),
            params![hash.as_slice(), file_hash.as_slice(), position, segment_id, offset],
        ).unwrap();
    }
    let (existing, missing) = idx
        .batch_dedup_check(&[(0, a), (1, b), (2, a), (3, c), (4, test_hash(4))])
        .unwrap();
    let mut locations = existing
        .into_iter()
        .map(|(index, hash, locator)| (index, hash, locator.offset))
        .collect::<Vec<_>>();
    locations.sort_by_key(|(index, _, _)| *index);
    assert_eq!(
        (locations, missing),
        (
            vec![(0, a, 10), (1, b, 40), (2, a, 10), (3, c, 20)],
            vec![4]
        )
    );
}

#[test]
fn batch_dedup_work_is_bounded_by_requested_chunks() {
    let idx = open_in_memory();
    let source = test_hash(0xA1);
    let target = test_hash(0xA2);
    let segment_id = idx.allocate_segment_id().unwrap();
    insert_test_file(&idx, &source, 64);
    insert_test_file(&idx, &target, 32_000);
    let hash = |index: u64| {
        let mut hash = [0; 32];
        hash[..8].copy_from_slice(&index.to_le_bytes());
        hash
    };
    let rows = (0..32_064_u64)
        .map(|index| PendingRow {
            chunk_hash: hash(index),
            file_hash: if index < 64 { source } else { target },
            chunk_index: index as i64,
            size: 1,
            segment_id,
            segment_offset: index * 9,
        })
        .collect::<Vec<_>>();
    idx.insert_pending(&rows).unwrap();
    let requested = (0..64)
        .map(|index| (index, hash(index as u64)))
        .collect::<Vec<_>>();

    extern "C" fn interrupt_over_budget(_: *mut std::ffi::c_void) -> std::ffi::c_int {
        1
    }
    // Bound SQLite work, not wall time: a file-membership scan per reused
    // chunk exceeds this budget even though callers need only its locator.
    // SAFETY: this test owns the live connection; the callback accesses no
    // state and is removed before asserting or dropping the connection.
    unsafe {
        rusqlite::ffi::sqlite3_progress_handler(
            idx.conn.handle(),
            1_000_000,
            Some(interrupt_over_budget),
            std::ptr::null_mut(),
        );
    }
    let result = idx.batch_dedup_check(&requested);
    // SAFETY: the same live connection is exclusively owned by this test.
    unsafe {
        rusqlite::ffi::sqlite3_progress_handler(idx.conn.handle(), 0, None, std::ptr::null_mut());
    }
    let (existing, missing) = result.expect("bounded dedup lookup");
    assert_eq!((existing.len(), missing), (requested.len(), Vec::new()));
}

#[test]
fn batch_dedup_check_pages_unique_hashes_below_sqlite_bind_limit() {
    const HASHES: usize = 1024;

    let idx = open_in_memory();
    let file_hash = test_hash(0xF6);
    insert_test_file(&idx, &file_hash, i64::try_from(HASHES).expect("file size"));
    let hashes = (0..HASHES)
        .map(|index| {
            let mut hash = [0; 32];
            hash[..8].copy_from_slice(&u64::try_from(index).expect("hash index").to_le_bytes());
            (index, hash)
        })
        .collect::<Vec<_>>();

    let (existing, new_indices) = idx
        .batch_dedup_check(&hashes)
        .expect("paged batch dedup check");
    assert!(existing.is_empty());
    assert_eq!(new_indices.len(), HASHES);
}

#[test]
fn first_pending_position_pages_large_probe() {
    const POSITIONS: usize = 1024;

    let idx = open_in_memory();
    let segment_id = idx.allocate_segment_id().expect("alloc segment");
    let file_hash = test_hash(0xF7);
    insert_test_file(&idx, &file_hash, 16);
    idx.insert_pending(&[
        PendingRow {
            chunk_hash: test_hash(0xC7),
            file_hash,
            chunk_index: 0,
            size: 8,
            segment_id,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: test_hash(0xC8),
            file_hash,
            chunk_index: 1023,
            size: 8,
            segment_id,
            segment_offset: 8,
        },
    ])
    .expect("seed pending rows");
    let positions = (0..POSITIONS)
        .map(|position| i64::try_from(position).expect("position"))
        .collect::<Vec<_>>();

    assert_eq!(
        idx.first_pending_position_for_file(&file_hash, &positions)
            .expect("paged position lookup"),
        Some(0)
    );
}

#[test]
fn chunk_payload_batch_lookup_checks_exact_sizes() {
    let idx = open_in_memory();
    let requested = (0..600_u16)
        .map(|index| {
            let mut hash = [0; 32];
            hash[..2].copy_from_slice(&index.to_le_bytes());
            let size = u64::from(index) + 1;
            idx.conn
                .execute(
                    "INSERT INTO chunk_payloads
                         (chunk_hash, size, segment_id, segment_offset)
                         VALUES (?1, ?2, ?3, ?4)",
                    params![hash.as_slice(), size as i64, 1_i64, index as i64],
                )
                .expect("insert payload");
            (hash, size)
        })
        .collect::<Vec<_>>();
    let mut requested = requested;
    requested[0].1 += 1;

    let found = idx
        .chunk_payloads_exist(&requested)
        .expect("batch payload lookup");

    assert_eq!(found.len(), 599);
    assert!(!found.contains(&requested[0].0));
    assert!(requested[1..].iter().all(|(hash, _)| found.contains(hash)));
}

#[test]
fn adopt_file_hash_reuses_identical_target_without_retiring_it() {
    let idx = open_in_memory();
    let source_seg = idx.allocate_segment_id().expect("alloc source");
    let target_seg = idx.allocate_segment_id().expect("alloc target");
    let source = test_hash(0xA1);
    let target = test_hash(0xA2);
    let source_chunks = [test_hash(0xC1), test_hash(0xC2)];

    insert_test_file(&idx, &source, 0);
    insert_test_file(&idx, &target, 23);
    idx.insert_pending(&[
        PendingRow {
            chunk_hash: source_chunks[0],
            file_hash: source,
            chunk_index: 0,
            size: 11,
            segment_id: source_seg,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: source_chunks[1],
            file_hash: source,
            chunk_index: 1,
            size: 12,
            segment_id: source_seg,
            segment_offset: 19,
        },
        PendingRow {
            chunk_hash: source_chunks[0],
            file_hash: target,
            chunk_index: 0,
            size: 11,
            segment_id: target_seg,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: source_chunks[1],
            file_hash: target,
            chunk_index: 1,
            size: 12,
            segment_id: target_seg,
            segment_offset: 19,
        },
    ])
    .expect("seed pending rows");
    idx.insert_chunks_for_file(&target, &[(source_chunks[0], 11), (source_chunks[1], 12)])
        .expect("promote target chunk");

    let adopted = idx
        .adopt_file_hash(&source, &target, 23)
        .expect("adopt source into target");

    assert_eq!(adopted, 2);
    assert!(!idx.file_exists(&source).expect("source existence"));
    assert!(idx.file_exists(&target).expect("target existence"));
    assert_eq!(
        idx.chunks_for_file_with_sizes(&target)
            .expect("target chunks"),
        vec![(source_chunks[0], 11), (source_chunks[1], 12)]
    );

    let source_rows: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM pending_chunks WHERE file_hash = ?1",
            params![&source[..]],
            |r| r.get(0),
        )
        .expect("count source rows");
    assert_eq!(source_rows, 0);

    let target_live: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![target_seg],
            |r| r.get(0),
        )
        .expect("target live count");
    assert_eq!(target_live, 0);

    let total_bytes: i64 = idx
        .conn
        .query_row(
            "SELECT total_bytes FROM files WHERE file_hash = ?1",
            params![&target[..]],
            |r| r.get(0),
        )
        .expect("target total bytes");
    assert_eq!(total_bytes, 23);
}

#[test]
fn locate_returns_correct_locator() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    let fh = test_hash(0xF1);
    insert_test_file(&idx, &fh, 100);

    let ch = test_hash(0xAB);
    let rows = vec![PendingRow {
        chunk_hash: ch,
        file_hash: fh,
        chunk_index: 0,
        size: 64,
        segment_id: seg_id,
        segment_offset: 42,
    }];
    idx.insert_pending(&rows).expect("insert pending");
    idx.flush_pending(seg_id, 72).expect("flush");

    let loc = idx
        .locate_pending(&ch)
        .expect("locate")
        .expect("should find");
    assert_eq!(loc.segment_id, seg_id);
    assert_eq!(loc.offset, 42);
    assert_eq!(loc.length, 64);

    let missing = test_hash(0xFF);
    assert!(idx.locate_pending(&missing).expect("locate none").is_none());
}

#[test]
fn max_committed_offset_returns_correct_value() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    assert_eq!(idx.max_committed_offset(seg_id).expect("empty"), 0);

    let fh = test_hash(0xF1);
    insert_test_file(&idx, &fh, 200);

    let rows = vec![
        PendingRow {
            chunk_hash: test_hash(0xC1),
            file_hash: fh,
            chunk_index: 0,
            size: 50,
            segment_id: seg_id,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: test_hash(0xC2),
            file_hash: fh,
            chunk_index: 1,
            size: 50,
            segment_id: seg_id,
            segment_offset: 58,
        },
    ];
    idx.insert_pending(&rows).expect("insert");
    idx.flush_pending(seg_id, 116).expect("flush");

    assert_eq!(idx.max_committed_offset(seg_id).expect("offset"), 116);
}

#[test]
fn sweep_candidates_returns_sealed_zero_live() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    assert!(idx.sweep_candidates().expect("sweep").is_empty());

    idx.conn
        .execute(
            "UPDATE segments SET sealed_at = datetime('now') WHERE segment_id = ?1",
            params![seg_id],
        )
        .expect("seal");

    let candidates = idx.sweep_candidates().expect("sweep after seal");
    assert_eq!(candidates, vec![seg_id]);
}

#[test]
fn sweep_candidates_keep_sealed_segments_with_pending_rows() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xF1);
    insert_test_file(&idx, &fh, 100);

    idx.insert_pending(&[PendingRow {
        chunk_hash: test_hash(0xC1),
        file_hash: fh,
        chunk_index: 0,
        size: 50,
        segment_id: seg_id,
        segment_offset: 0,
    }])
    .expect("insert pending");
    idx.seal_segment(seg_id, 58).expect("seal");

    assert!(
        idx.sweep_candidates().expect("sweep").is_empty(),
        "pending-only staged rows must keep their sealed segment"
    );
}

#[test]
fn abandoned_segments_keep_pending_only_segments() {
    let idx = open_in_memory();
    let current = idx.allocate_segment_id().expect("alloc current");
    let pending_seg = idx.allocate_segment_id().expect("alloc pending");
    let empty_seg = idx.allocate_segment_id().expect("alloc empty");
    let fh = test_hash(0xF2);
    insert_test_file(&idx, &fh, 100);

    idx.insert_pending(&[PendingRow {
        chunk_hash: test_hash(0xC2),
        file_hash: fh,
        chunk_index: 0,
        size: 50,
        segment_id: pending_seg,
        segment_offset: 0,
    }])
    .expect("insert pending");
    idx.flush_pending(pending_seg, 58).expect("flush pending");
    idx.seal_segment(empty_seg, 4096).expect("seal empty");

    let abandoned = idx.abandoned_segments(current).expect("abandoned");
    assert!(
        abandoned.iter().all(|(seg_id, _)| *seg_id != pending_seg),
        "pending-only staged segment must not be abandoned"
    );
    assert!(
        abandoned.iter().any(|(seg_id, _)| *seg_id == empty_seg),
        "empty segment remains reclaimable"
    );
}

#[test]
fn drop_segment_removes_chunks_and_segment() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    let fh = test_hash(0xF1);
    insert_test_file(&idx, &fh, 100);

    let rows = vec![PendingRow {
        chunk_hash: test_hash(0xC1),
        file_hash: fh,
        chunk_index: 0,
        size: 50,
        segment_id: seg_id,
        segment_offset: 0,
    }];
    idx.insert_pending(&rows).expect("insert");
    idx.flush_pending(seg_id, 58).expect("flush");

    idx.drop_segment(seg_id).expect("drop");

    let seg_count: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM segments WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("count segments");
    assert_eq!(seg_count, 0);

    let chunk_count: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM chunks WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("count chunks");
    assert_eq!(chunk_count, 0);
}

#[test]
fn list_files_with_chunks_rejects_malformed_file_hash() {
    let idx = open_in_memory();
    idx.conn
        .execute(
            "INSERT INTO files (file_hash, total_bytes) VALUES (?1, ?2)",
            params![vec![0xF1_u8], 100_i64],
        )
        .expect("insert malformed file hash");

    assert_staging_corrupt_contains(
        idx.list_files_with_chunks(),
        "file hash has 1 bytes, expected 32",
    );
}

#[test]
fn list_files_with_chunks_rejects_negative_total_bytes() {
    let idx = open_in_memory();
    let fh = test_hash(0xF1);
    insert_test_file(&idx, &fh, -1);

    assert_staging_corrupt_contains(
        idx.list_files_with_chunks(),
        "file total_bytes is negative: -1",
    );
}

#[test]
fn delete_chunks_for_file_removes_rows_and_updates_segment_counts() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    // Two distinct files sharing a single segment; non-overlapping
    // chunks so the accounting is easy to reason about.
    let fh_a = test_hash(0xA1);
    let fh_b = test_hash(0xB2);
    insert_test_file(&idx, &fh_a, 100);
    insert_test_file(&idx, &fh_b, 50);

    // Establish locators via `pending_chunks` so
    // `insert_chunks_for_file` can promote them to `chunks` (and
    // transactionally drop the now-redundant pending rows).
    let pending = vec![
        PendingRow {
            chunk_hash: test_hash(0xC1),
            file_hash: fh_a,
            chunk_index: 0,
            size: 50,
            segment_id: seg_id,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: test_hash(0xC2),
            file_hash: fh_a,
            chunk_index: 1,
            size: 50,
            segment_id: seg_id,
            segment_offset: 58,
        },
        PendingRow {
            chunk_hash: test_hash(0xC3),
            file_hash: fh_b,
            chunk_index: 0,
            size: 50,
            segment_id: seg_id,
            segment_offset: 116,
        },
    ];
    idx.insert_pending(&pending).expect("insert pending");

    idx.insert_chunks_for_file(&fh_a, &[(test_hash(0xC1), 50), (test_hash(0xC2), 50)])
        .expect("insert chunks for file A");
    idx.insert_chunks_for_file(&fh_b, &[(test_hash(0xC3), 50)])
        .expect("insert chunks for file B");

    // Seal the segment so it can become a sweep candidate.
    idx.seal_segment(seg_id, 174).expect("seal");

    let (rows_deleted, touched) = idx.delete_chunks_for_file(&fh_a).expect("delete");

    assert_eq!(rows_deleted, 2, "should delete both file-A chunk rows");
    assert_eq!(touched, vec![seg_id]);

    // File-A rows gone; file-B row preserved.
    let a_rows: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM chunks WHERE file_hash = ?1",
            params![fh_a.as_slice()],
            |r| r.get(0),
        )
        .expect("count A");
    assert_eq!(a_rows, 0);

    let b_rows: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM chunks WHERE file_hash = ?1",
            params![fh_b.as_slice()],
            |r| r.get(0),
        )
        .expect("count B");
    assert_eq!(b_rows, 1);

    // live_chunk_count dropped by exactly 2.
    let live: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("read live_chunk_count");
    assert_eq!(live, 1, "one chunk still lives in the segment");

    // Segment is not yet a sweep candidate (file B still references it).
    assert!(idx.sweep_candidates().expect("sweep").is_empty());

    // Retiring file B drops the last chunk and makes the segment empty.
    let (b_deleted, _) = idx.delete_chunks_for_file(&fh_b).expect("delete B");
    assert_eq!(b_deleted, 1);

    let live_after: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("read live_chunk_count");
    assert_eq!(live_after, 0);
    assert_eq!(
        idx.sweep_candidates().expect("sweep"),
        vec![seg_id],
        "empty sealed segment should be a sweep candidate"
    );
}

#[test]
fn insert_chunks_for_file_replaces_live_counts_for_existing_file() {
    let idx = open_in_memory();
    let old_seg = idx.allocate_segment_id().expect("alloc old");
    let new_seg = idx.allocate_segment_id().expect("alloc new");

    let fh = test_hash(0xA1);
    insert_test_file(&idx, &fh, 100);

    let old_pending = vec![
        PendingRow {
            chunk_hash: test_hash(0xC1),
            file_hash: fh,
            chunk_index: 0,
            size: 50,
            segment_id: old_seg,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: test_hash(0xC2),
            file_hash: fh,
            chunk_index: 1,
            size: 50,
            segment_id: old_seg,
            segment_offset: 58,
        },
    ];
    idx.insert_pending(&old_pending)
        .expect("insert old pending");
    idx.insert_chunks_for_file(&fh, &[(test_hash(0xC1), 50), (test_hash(0xC2), 50)])
        .expect("insert old chunks");
    idx.seal_segment(old_seg, 116).expect("seal old");

    let old_live_before: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![old_seg],
            |r| r.get(0),
        )
        .expect("read old live before");
    assert_eq!(old_live_before, 2);

    let new_pending = vec![PendingRow {
        chunk_hash: test_hash(0xC3),
        file_hash: fh,
        chunk_index: 0,
        size: 100,
        segment_id: new_seg,
        segment_offset: 0,
    }];
    idx.insert_pending(&new_pending)
        .expect("insert new pending");
    idx.insert_chunks_for_file(&fh, &[(test_hash(0xC3), 100)])
        .expect("replace chunks");

    let old_live_after: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![old_seg],
            |r| r.get(0),
        )
        .expect("read old live after");
    assert_eq!(
        old_live_after, 0,
        "replacement must release the old segment's live count"
    );

    let new_live_after: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![new_seg],
            |r| r.get(0),
        )
        .expect("read new live after");
    assert_eq!(new_live_after, 1);

    let old_rows: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM chunks WHERE file_hash = ?1 AND segment_id = ?2",
            params![fh.as_slice(), old_seg],
            |r| r.get(0),
        )
        .expect("count old rows");
    assert_eq!(old_rows, 0);

    assert_eq!(
        idx.sweep_candidates().expect("sweep"),
        vec![old_seg],
        "the sealed replaced segment should no longer stay pinned"
    );
}

#[test]
fn insert_file_updates_metadata_without_replacing_chunk_parent() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA4);
    let chunk = test_hash(0xC4);

    idx.insert_file(&fh, 10).expect("insert file");
    idx.insert_pending(&[PendingRow {
        chunk_hash: chunk,
        file_hash: fh,
        chunk_index: 0,
        size: 10,
        segment_id: seg_id,
        segment_offset: 0,
    }])
    .expect("insert pending");
    idx.insert_chunks_for_file(&fh, &[(chunk, 10)])
        .expect("promote chunk");

    idx.insert_file(&fh, 12)
        .expect("metadata update should not disturb child chunks");

    let total_bytes: i64 = idx
        .conn
        .query_row(
            "SELECT total_bytes FROM files WHERE file_hash = ?1",
            params![&fh[..]],
            |r| r.get(0),
        )
        .expect("read total bytes");
    assert_eq!(total_bytes, 12);
    assert_eq!(
        idx.chunks_for_file_with_sizes(&fh).expect("chunks"),
        vec![(chunk, 10)]
    );
}

#[test]
fn delete_chunks_for_file_missing_file_is_noop() {
    let idx = open_in_memory();
    let (rows, segs) = idx
        .delete_chunks_for_file(&test_hash(0xDE))
        .expect("delete missing");
    assert_eq!(rows, 0);
    assert!(segs.is_empty());
}

/// Regression: before this test, `delete_chunks_for_file` targeted
/// only the `chunks` table, so a file whose rows still lived in
/// `pending_chunks` (the common case — `flush_pending` does not
/// promote rows across) left phantom chunks behind after
/// `retire_file`. That made re-add collide with stale rows and
/// either fail staging or produce truncated staging data.
#[test]
fn delete_chunks_for_file_also_clears_pending_rows() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    let fh = test_hash(0xA1);
    insert_test_file(&idx, &fh, 100);

    // File lives only in `pending_chunks` — the post-`flush_pending`
    // steady state for any file the clean filter or `crab add`
    // staged without ever being retired.
    let rows = vec![
        PendingRow {
            chunk_hash: test_hash(0xC1),
            file_hash: fh,
            chunk_index: 0,
            size: 50,
            segment_id: seg_id,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: test_hash(0xC2),
            file_hash: fh,
            chunk_index: 1,
            size: 50,
            segment_id: seg_id,
            segment_offset: 58,
        },
    ];
    idx.insert_pending(&rows).expect("insert pending");

    let (rows_deleted, touched) = idx.delete_chunks_for_file(&fh).expect("delete");

    assert_eq!(rows_deleted, 2, "both pending rows must be deleted");
    assert_eq!(touched, vec![seg_id]);

    let pending_rows: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM pending_chunks WHERE file_hash = ?1",
            params![fh.as_slice()],
            |r| r.get(0),
        )
        .expect("count pending");
    assert_eq!(
        pending_rows, 0,
        "retire must purge pending rows so re-add sees an empty slate"
    );

    let live: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("read live_chunk_count");
    assert_eq!(
        live, 0,
        "pending-only rows must not affect live_chunk_count"
    );
}

#[test]
fn delete_pending_rows_does_not_make_live_segment_sweepable() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");

    let file_a = test_hash(0xA1);
    let file_b = test_hash(0xB1);
    let chunk_a = test_hash(0xC1);
    let chunk_b = test_hash(0xC2);
    insert_test_file(&idx, &file_a, 50);
    insert_test_file(&idx, &file_b, 50);

    idx.insert_pending(&[PendingRow {
        chunk_hash: chunk_a,
        file_hash: file_a,
        chunk_index: 0,
        size: 50,
        segment_id: seg_id,
        segment_offset: 0,
    }])
    .expect("insert pending A");
    idx.flush_pending(seg_id, 58).expect("flush A");
    idx.insert_chunks_for_file(&file_a, &[(chunk_a, 50)])
        .expect("promote A");

    idx.insert_pending(&[PendingRow {
        chunk_hash: chunk_b,
        file_hash: file_b,
        chunk_index: 0,
        size: 50,
        segment_id: seg_id,
        segment_offset: 58,
    }])
    .expect("insert pending B");
    idx.flush_pending(seg_id, 116).expect("flush B");
    idx.seal_segment(seg_id, 116).expect("seal");

    let before_live: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("read live before");
    assert_eq!(before_live, 1, "file A should pin the segment");

    let (rows_deleted, touched) = idx.delete_chunks_for_file(&file_b).expect("delete B");
    assert_eq!(rows_deleted, 1, "pending B row should be deleted");
    assert_eq!(touched, vec![seg_id]);

    let after_live: i64 = idx
        .conn
        .query_row(
            "SELECT live_chunk_count FROM segments WHERE segment_id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .expect("read live after");
    assert_eq!(
        after_live, 1,
        "deleting pending B must not unpin committed file A"
    );
    assert!(
        idx.sweep_candidates().expect("sweep").is_empty(),
        "segment with committed file A must not become sweepable"
    );
}

#[test]
fn chunks_for_file_with_sizes_reads_committed_chunks_in_order() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA1);
    insert_test_file(&idx, &fh, 100);

    idx.conn
        .execute(
            "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 1, 60, ?3, 0), (?4, ?2, 0, 40, ?3, 68)",
            params![
                test_hash(0xC2).as_slice(),
                fh.as_slice(),
                seg_id,
                test_hash(0xC1).as_slice()
            ],
        )
        .expect("insert committed chunks");

    let chunks = idx.chunks_for_file_with_sizes(&fh).expect("chunks");

    assert_eq!(chunks, vec![(test_hash(0xC1), 40), (test_hash(0xC2), 60)]);
}

#[test]
fn file_chunks_match_streams_order_and_size_without_locators() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA4);
    insert_test_file(&idx, &fh, 100);
    idx.conn
        .execute(
            "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 1, 60, ?3, 68), (?4, ?2, 0, 40, ?3, 0)",
            params![
                test_hash(0xF2).as_slice(),
                fh.as_slice(),
                seg_id,
                test_hash(0xF1).as_slice()
            ],
        )
        .expect("insert committed chunks");

    let expected = vec![(test_hash(0xF1).into(), 40), (test_hash(0xF2).into(), 60)];

    assert!(
        idx.file_chunks_match(&fh, &expected, 100)
            .expect("verify chunks")
    );
}

#[test]
fn chunks_for_file_with_sizes_reads_pending_chunks_in_order() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA2);
    insert_test_file(&idx, &fh, 100);

    let rows = vec![
        PendingRow {
            chunk_hash: test_hash(0xD2),
            file_hash: fh,
            chunk_index: 1,
            size: 60,
            segment_id: seg_id,
            segment_offset: 0,
        },
        PendingRow {
            chunk_hash: test_hash(0xD1),
            file_hash: fh,
            chunk_index: 0,
            size: 40,
            segment_id: seg_id,
            segment_offset: 68,
        },
    ];
    idx.insert_pending(&rows).expect("insert pending");

    let chunks = idx.chunks_for_file_with_sizes(&fh).expect("chunks");

    assert_eq!(chunks, vec![(test_hash(0xD1), 40), (test_hash(0xD2), 60)]);
}

#[test]
fn chunks_for_file_with_sizes_prefers_committed_row_for_duplicate_index() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA3);
    insert_test_file(&idx, &fh, 100);

    idx.conn
        .execute(
            "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 40, ?3, 0)",
            params![test_hash(0xE1).as_slice(), fh.as_slice(), seg_id],
        )
        .expect("insert committed chunk");
    idx.conn
        .execute(
            "INSERT INTO pending_chunks
                 (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 99, ?3, 48)",
            params![test_hash(0xEF).as_slice(), fh.as_slice(), seg_id],
        )
        .expect("insert duplicate pending chunk");

    let chunks = idx.chunks_for_file_with_sizes(&fh).expect("chunks");

    assert_eq!(chunks, vec![(test_hash(0xE1), 40)]);
}

#[test]
fn chunks_for_file_with_locators_returns_selected_file_row_locator() {
    let idx = open_in_memory();
    let other_seg = idx.allocate_segment_id().expect("alloc other");
    let target_seg = idx.allocate_segment_id().expect("alloc target");
    let other_file = test_hash(0xA4);
    let target_file = test_hash(0xA5);
    let shared_chunk = test_hash(0xE2);
    insert_test_file(&idx, &other_file, 40);
    insert_test_file(&idx, &target_file, 40);

    idx.conn
        .execute(
            "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 40, ?3, 11), (?1, ?4, 0, 40, ?5, 99)",
            params![
                shared_chunk.as_slice(),
                other_file.as_slice(),
                other_seg,
                target_file.as_slice(),
                target_seg
            ],
        )
        .expect("insert duplicate hash rows");

    let chunks = idx
        .chunks_for_file_with_locators(&target_file)
        .expect("chunks");

    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].chunk_hash, shared_chunk);
    assert_eq!(chunks[0].size, 40);
    assert_eq!(chunks[0].locator.segment_id, target_seg);
    assert_eq!(chunks[0].locator.offset, 99);
}

#[test]
fn chunks_for_file_prefers_committed_row_for_duplicate_index() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA4);
    insert_test_file(&idx, &fh, 100);

    idx.conn
        .execute(
            "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 40, ?3, 0)",
            params![test_hash(0xF1).as_slice(), fh.as_slice(), seg_id],
        )
        .expect("insert committed chunk");
    idx.conn
        .execute(
            "INSERT INTO pending_chunks
                 (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 99, ?3, 48)",
            params![test_hash(0xFF).as_slice(), fh.as_slice(), seg_id],
        )
        .expect("insert duplicate pending chunk");

    let chunks = idx.chunks_for_file(&fh).expect("chunks");

    assert_eq!(chunks, vec![test_hash(0xF1)]);
}

#[test]
fn chunks_for_file_rejects_malformed_chunk_hash_blob() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA5);
    insert_test_file(&idx, &fh, 100);

    idx.conn
        .execute(
            "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 40, ?3, 0)",
            params![&[0xC1_u8][..], fh.as_slice(), seg_id],
        )
        .expect("insert malformed chunk hash");

    let err = idx.chunks_for_file(&fh).expect_err("malformed hash");

    assert!(matches!(err, StagingError::StagingCorrupt(_)));
    assert!(err.to_string().contains("chunk hash has 1 bytes"));
}

#[test]
fn chunks_for_file_rejects_chunk_index_gap() {
    let idx = open_in_memory();
    let seg_id = idx.allocate_segment_id().expect("alloc");
    let fh = test_hash(0xA6);
    insert_test_file(&idx, &fh, 100);

    idx.conn
        .execute(
            "INSERT INTO chunks (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                 VALUES (?1, ?2, 0, 40, ?3, 0), (?4, ?2, 2, 60, ?3, 48)",
            params![
                test_hash(0xB1).as_slice(),
                fh.as_slice(),
                seg_id,
                test_hash(0xB2).as_slice()
            ],
        )
        .expect("insert chunks with index gap");

    let err = idx.chunks_for_file(&fh).expect_err("chunk index gap");
    assert!(matches!(err, StagingError::StagingCorrupt(_)));
    assert!(err.to_string().contains("expected 1, found 2"));

    let err = idx
        .chunks_for_file_with_sizes(&fh)
        .expect_err("chunk index gap");
    assert!(matches!(err, StagingError::StagingCorrupt(_)));
    assert!(err.to_string().contains("expected 1, found 2"));
}

#[test]
fn chunks_for_file_with_sizes_missing_file_hash_is_empty() {
    let idx = open_in_memory();

    let chunks = idx
        .chunks_for_file_with_sizes(&test_hash(0xDD))
        .expect("chunks");

    assert!(chunks.is_empty());
}

#[test]
fn recording_batch_rejects_conflicting_remote_authority() {
    let idx = open_in_memory();
    idx.insert_batch("remote-batch").expect("batch");
    let authority = ExistingChunkWrite {
        chunk_hash: test_hash(0xE7),
        xorb_hash: test_hash(0xE8),
        chunk_index: 3,
        uncompressed_size: 4096,
        placement_id: test_hash(0xE9),
        origin_proof_id: test_hash(0xEA),
    };

    idx.append_recording_batch("remote-batch", 0, 0, &[], std::slice::from_ref(&authority))
        .expect("initial authority");
    assert_staging_corrupt_contains(
        idx.append_recording_batch(
            "remote-batch",
            0,
            0,
            &[],
            &[ExistingChunkWrite {
                chunk_hash: authority.chunk_hash,
                xorb_hash: test_hash(0xEB),
                chunk_index: authority.chunk_index,
                uncompressed_size: authority.uncompressed_size,
                placement_id: authority.placement_id,
                origin_proof_id: authority.origin_proof_id,
            }],
        ),
        "changed within one add",
    );
}

#[test]
fn recording_batch_commits_recipe_and_remote_authority_atomically() {
    let idx = open_in_memory();
    idx.insert_batch("combined-batch").expect("batch");
    let first_hash = test_hash(0xF3);
    let first_authority = ExistingChunkWrite {
        chunk_hash: first_hash,
        xorb_hash: test_hash(0xF4),
        chunk_index: 0,
        uncompressed_size: 8,
        placement_id: test_hash(0xF5),
        origin_proof_id: test_hash(0xF6),
    };
    idx.append_recording_batch(
        "combined-batch",
        0,
        0,
        &[(crab_xet::hash::MerkleHash::from(first_hash), 8)],
        std::slice::from_ref(&first_authority),
    )
    .expect("combined recording append");

    let second_hash = test_hash(0xF7);
    let second_authority = ExistingChunkWrite {
        chunk_hash: second_hash,
        xorb_hash: first_authority.xorb_hash,
        chunk_index: first_authority.chunk_index,
        uncompressed_size: first_authority.uncompressed_size,
        placement_id: first_authority.placement_id,
        origin_proof_id: first_authority.origin_proof_id,
    };
    assert_staging_corrupt_contains(
        idx.append_recording_batch(
            "combined-batch",
            9,
            8,
            &[(crab_xet::hash::MerkleHash::from(second_hash), 8)],
            std::slice::from_ref(&second_authority),
        ),
        "not contiguous",
    );
    let counts: (i64, i64) = idx
        .conn
        .query_row(
            "SELECT
                    (SELECT COUNT(*) FROM recipe_recording_terms),
                    (SELECT COUNT(*) FROM recording_remote_chunks)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("combined recording counts");
    assert_eq!(counts, (1, 1));
}

#[test]
fn planned_existing_authority_batch_round_trips_large_file() {
    const CHUNK_COUNT: usize = 129;

    let idx = open_in_memory();
    let segment_id = idx.allocate_segment_id().expect("allocate segment");
    let file_hash = test_hash(0xF0);
    insert_test_file(
        &idx,
        &file_hash,
        i64::try_from(CHUNK_COUNT * 8).expect("file size"),
    );
    let chunks = (0..CHUNK_COUNT)
        .map(|index| {
            let chunk_hash = test_hash(u8::try_from(index + 1).expect("chunk seed"));
            idx.conn
                .execute(
                    "INSERT INTO chunks
                         (chunk_hash, file_hash, chunk_index, size, segment_id, segment_offset)
                         VALUES (?1, ?2, ?3, 8, ?4, ?5)",
                    params![
                        chunk_hash.as_slice(),
                        file_hash.as_slice(),
                        i64::try_from(index).expect("chunk index"),
                        segment_id,
                        i64::try_from(index * 8).expect("chunk offset")
                    ],
                )
                .expect("insert chunk");
            (crab_xet::hash::MerkleHash::from(chunk_hash), 8)
        })
        .collect::<Vec<_>>();
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        crab_xet::hash::MerkleHash::from(file_hash),
        u64::try_from(CHUNK_COUNT * 8).expect("file size"),
        &chunks,
    )
    .expect("recipe");
    idx.insert_batch("planned-batch").expect("batch");
    idx.append_recipe_recording_terms("planned-batch", 0, 0, &chunks)
        .expect("record recipe terms");
    idx.insert_recipe_lease(
        "planned-batch",
        b"large.bin",
        &recipe,
        RecipeVerification::CallerVerified,
    )
    .expect("recipe lease");

    let existing = chunks
        .iter()
        .enumerate()
        .map(|(index, (chunk_hash, size))| ExistingChunkWrite {
            chunk_hash: (*chunk_hash).into(),
            xorb_hash: test_hash(0xD0),
            chunk_index: u32::try_from(index).expect("chunk index"),
            uncompressed_size: u32::try_from(*size).expect("chunk size"),
            placement_id: test_hash(0xD1),
            origin_proof_id: test_hash(0xD2),
        })
        .collect::<Vec<_>>();
    let recipe_hash: [u8; 32] = recipe.hash();
    let write = FilePushPlanWrite {
        file_hash: &file_hash,
        recipe_hash: &recipe_hash,
        recording_batch_id: None,
        existing_chunks: &existing,
        prepared_xorbs: &[],
    };
    idx.insert_file_push_plans(std::slice::from_ref(&write))
        .expect("planned existing authority");

    let stored: i64 = idx
        .conn
        .query_row(
            "SELECT COUNT(*) FROM recipe_remote_chunks WHERE recipe_hash = ?1",
            params![recipe_hash.as_slice()],
            |row| row.get(0),
        )
        .expect("count planned existing authorities");
    assert_eq!(stored, i64::try_from(CHUNK_COUNT).expect("chunk count"));
}
