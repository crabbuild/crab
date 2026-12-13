use super::*;
use bytes::Bytes;
use crab_storage::StorageError;
use object_store::memory::InMemory;
use std::sync::Arc;

fn oid(ch: char) -> String {
    std::iter::repeat_n(ch, 40).collect()
}

fn hash(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn ref_update(old_oid: Option<String>, new_oid: String) -> PushRefUpdate {
    PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid,
        new_oid,
    }
}

fn staged_object_for_bytes(canonical_key: String, bytes: &[u8]) -> StagedWrite {
    StagedWrite {
        staged_key: format!(
            "org/repo/staging/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/objects/{canonical_key}"
        ),
        canonical_key,
        blake3: blake3_hex(bytes),
        size: bytes.len() as u64,
    }
}

fn staged_object(canonical_key: String) -> StagedWrite {
    StagedWrite {
        staged_key: format!(
            "org/repo/staging/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/objects/{canonical_key}"
        ),
        canonical_key,
        blake3: hash('b'),
        size: 7,
    }
}

fn store() -> Store {
    Store::new(Arc::new(InMemory::new()))
}

async fn put_staged(store: &Store, object: &StagedWrite, bytes: Bytes) -> Result<()> {
    store
        .put_exact(&ObjectPath::from(object.staged_key.clone()), bytes)
        .await?;
    Ok(())
}

fn capsule_push_plan() -> ProtectedCapsulePushPlan {
    let run_hash = hash('a');
    ProtectedCapsulePushPlan {
        schema_version: crab_remote::protected::PROTECTED_CAPSULE_PUSH_PLAN_SCHEMA_VERSION,
        repo_prefix: "org/repo".to_owned(),
        push_id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
        upload_prefix: "org/repo/staging/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/".to_owned(),
        base_root_digest: hash('c'),
        transaction_id: hash('d'),
        run_hash: run_hash.clone(),
        run_size: 7,
        ref_updates: vec![ref_update(Some(oid('1')), oid('2'))],
        staged_objects: vec![StagedWrite {
            canonical_key: format!("org/repo/v2/capsules/aa/{run_hash}"),
            staged_key: format!(
                "org/repo/staging/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/objects/org/repo/v2/capsules/aa/{run_hash}"
            ),
            blake3: run_hash,
            size: 7,
        }],
    }
}

fn active_active_replication() -> ActiveActiveReplicationConfig {
    ActiveActiveReplicationConfig {
        mode: coordination_active_active::ActiveActiveMode::ActiveActive,
        coordinator: Some(coordination_active_active::ActiveActiveCoordinatorConfig {
            kind: coordination_active_active::ActiveActiveCoordinatorKind::Managed,
            url: "dynamodb://crab-coordinator".to_owned(),
            region: "us-east-1".to_owned(),
            failover_regions: vec!["us-west-2".to_owned()],
            consistency:
                coordination_active_active::ActiveActiveCoordinatorConsistency::Linearizable,
        }),
        writers: vec![coordination_active_active::ActiveActiveWriterConfig {
            name: "east".to_owned(),
            url: "crab://bucket/org/repo".to_owned(),
            region: "us-east-1".to_owned(),
            enabled: true,
        }],
    }
}

#[test]
fn active_active_receive_config_requires_matching_writer() {
    let config = ActiveActiveReceiveConfig {
        replication: active_active_replication(),
        writer: "east".to_owned(),
    };
    let json = serde_json::to_string(&config).expect("active-active config should serialize");

    assert!(
        parse_active_active_receive_config(Some(&json), "crab://bucket/org/repo")
            .expect("active-active config should parse")
            .is_some()
    );

    let wrong_writer = ActiveActiveReceiveConfig {
        replication: active_active_replication(),
        writer: "west".to_owned(),
    };
    let wrong_writer_json =
        serde_json::to_string(&wrong_writer).expect("active-active config should serialize");

    let wrong_repo =
        parse_active_active_receive_config(Some(&wrong_writer_json), "crab://bucket/org/repo")
            .expect_err("wrong writer should be rejected");
    assert!(
        wrong_repo
            .to_string()
            .contains("does not match repo_url writer")
    );
}

#[test]
fn active_active_registration_uses_validated_coordinator_url_scheme() {
    let registration = active_active_coordinator_registration(&active_active_replication())
        .expect("valid active-active config should build registration");

    assert_eq!(registration.provider, "dynamodb");
    assert_eq!(registration.url, "dynamodb://crab-coordinator");
    assert_eq!(registration.region, "us-east-1");
    assert_eq!(registration.failover_regions, vec!["us-west-2"]);
}

#[test]
fn push_id_accepts_only_lowercase_hex_session_tokens() {
    assert!(validate_push_id("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").is_ok());

    for push_id in [
        "push-123",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "../aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        assert!(
            validate_push_id(push_id).is_err(),
            "expected {push_id} to be rejected"
        );
    }
}

#[test]
fn receive_provider_accepts_cloud_aliases_only() {
    assert_eq!(
        receive_provider("s3").expect("valid s3 alias"),
        StorageProviderKind::S3
    );
    assert_eq!(
        receive_provider("gcs").expect("valid gcs alias"),
        StorageProviderKind::Gcs
    );
    assert_eq!(
        receive_provider("azure").expect("valid azure alias"),
        StorageProviderKind::Azure
    );

    assert!(receive_provider("local").is_err());
    assert!(receive_provider("auto").is_err());
}

#[test]
fn push_plan_shape_rejects_excessive_ref_updates() {
    let mut plan = capsule_push_plan();
    plan.ref_updates = (0..=MAX_PUSH_REF_UPDATES)
        .map(|idx| PushRefUpdate {
            ref_name: format!("refs/heads/branch-{idx}"),
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
        })
        .collect();

    let err = validate_protected_capsule_plan_shape(
        &plan,
        "org/repo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .expect_err("oversized ref update list must be rejected");

    assert!(
        err.to_string().contains("too many ref updates"),
        "unexpected error: {err}"
    );
}

#[test]
fn capsule_push_plan_shape_binds_staged_capsule() {
    validate_protected_capsule_plan_shape(
        &capsule_push_plan(),
        "org/repo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .expect("valid capsule plan");
}

#[test]
fn capsule_push_plan_shape_rejects_mismatched_staged_capsule() {
    let mut plan = capsule_push_plan();
    plan.staged_objects[0].size += 1;

    let error = validate_protected_capsule_plan_shape(
        &plan,
        "org/repo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .expect_err("capsule metadata mismatch must be rejected");

    assert!(error.to_string().contains("staged capsule metadata"));
}

#[test]
fn push_plan_shape_rejects_excessive_staged_object_list() {
    let mut plan = capsule_push_plan();
    plan.staged_objects = (0..=MAX_PUSH_STAGED_OBJECTS)
        .map(|idx| staged_object(format!("org/repo/packs/pack-{}-{idx}.pack", hash('a'))))
        .collect();

    let err = validate_protected_capsule_plan_shape(
        &plan,
        "org/repo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .expect_err("oversized staged object list must be rejected");

    assert!(
        err.to_string().contains("too many staged objects"),
        "unexpected error: {err}"
    );
}

#[test]
fn push_plan_rejects_unknown_top_level_fields() {
    let mut value = serde_json::to_value(capsule_push_plan()).expect("push plan should serialize");
    value
        .as_object_mut()
        .expect("push plan should serialize as object")
        .insert("legacy_mode".to_owned(), serde_json::json!(true));

    let err = serde_json::from_value::<ProtectedCapsulePushPlan>(value)
        .expect_err("unknown push-plan fields must be rejected");

    assert!(
        err.to_string().contains("unknown field"),
        "unexpected error: {err}"
    );
}

#[test]
fn push_plan_rejects_unknown_ref_update_fields() {
    let mut value = serde_json::to_value(capsule_push_plan()).expect("push plan should serialize");
    value["ref_updates"][0]
        .as_object_mut()
        .expect("ref update should serialize as object")
        .insert("force".to_owned(), serde_json::json!(true));

    let err = serde_json::from_value::<ProtectedCapsulePushPlan>(value)
        .expect_err("unknown ref update fields must be rejected");

    assert!(
        err.to_string().contains("unknown field"),
        "unexpected error: {err}"
    );
}

#[test]
fn push_plan_rejects_unknown_staged_object_fields() {
    let mut value = serde_json::to_value(capsule_push_plan()).expect("push plan should serialize");
    value["staged_objects"][0]
        .as_object_mut()
        .expect("staged object should serialize as object")
        .insert("canonical_write".to_owned(), serde_json::json!(true));

    let err = serde_json::from_value::<ProtectedCapsulePushPlan>(value)
        .expect_err("unknown staged object fields must be rejected");

    assert!(
        err.to_string().contains("unknown field"),
        "unexpected error: {err}"
    );
}

#[test]
fn staged_object_shapes_reject_duplicate_canonical_keys() {
    let mut plan = capsule_push_plan();
    let duplicate = plan
        .staged_objects
        .first()
        .expect("push plan should have a staged object")
        .clone();
    plan.staged_objects.push(duplicate);

    let err = validate_staged_write_shapes(
        &plan.staged_objects,
        "org/repo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .expect_err("duplicate canonical key must be rejected");

    assert!(
        err.to_string().contains("duplicate canonical"),
        "unexpected error: {err}"
    );
}

#[test]
fn staged_object_shapes_reject_wrong_staging_prefix() {
    let mut plan = capsule_push_plan();
    plan.staged_objects[0].staged_key =
        "org/repo/staging/other/objects/org/repo/v2/capsules/aa/bad".to_owned();

    let err = validate_staged_write_shapes(
        &plan.staged_objects,
        "org/repo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .expect_err("staged object path must match push id");

    assert!(
        err.to_string().contains("path does not match"),
        "unexpected error: {err}"
    );
}

#[test]
fn canonical_key_allowlist_accepts_push_immutable_objects() {
    let repo = "org/repo";
    for key in [
        format!(".crab/xorbs/aa/{}", hash('a')),
        format!(".crab/shards/bb/{}", hash('b')),
        format!("{repo}/.crab/xorbs/aa/{}", hash('a')),
        format!("{repo}/.crab/shards/bb/{}", hash('b')),
        format!("{repo}/v2/capsules/aa/{}", hash('a')),
    ] {
        assert!(
            validate_canonical_key(repo, &key).is_ok(),
            "expected {key} to be allowed"
        );
    }
}

#[test]
fn canonical_key_allowlist_rejects_mutable_and_escaped_objects() {
    let repo = "org/repo";
    for key in [
        "other/repo/packs/pack-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.pack".to_owned(),
        format!("{repo}/packs/pack-{}.pack", hash('c')),
        format!("{repo}/packs/pack-{}.meta", hash('c')),
        format!("{repo}/packs/pack-{}.kinds", hash('c')),
        format!("{repo}/metadata/pack/segments/{}.jsonl", hash('d')),
        format!("{repo}/metadata/pack/indexes/{}.json", hash('e')),
        format!("{repo}/metadata/shard/segments/{}.jsonl", hash('f')),
        format!("{repo}/metadata/shard/indexes/{}.json", hash('1')),
        format!("{repo}/manifest"),
        format!("{repo}/refs/heads/main"),
        format!("{repo}/locks/main"),
        format!("{repo}/staging/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/object"),
        format!("{repo}/.crab/ref-registry"),
        format!("{repo}/.crab/chunk_index_db/{}", hash('a')),
        format!("evil/.crab/xorbs/aa/{}", hash('a')),
        ".crab/ref-registry".to_owned(),
        format!(".crab/chunk_index_db/{}", hash('a')),
        format!("{repo}/packs/pack-{}.idx", hash('a')),
        format!("{repo}/metadata/pack/indexes/not-a-hash.json"),
        format!("{repo}/manifests/shard-list"),
        format!("{repo}/manifests/shard-list-{}", hash('a')),
        format!("{repo}/manifests/pack-list-{}", hash('b')),
        format!("{repo}/packs/../manifest"),
    ] {
        assert!(
            validate_canonical_key(repo, &key).is_err(),
            "expected {key} to be rejected"
        );
    }
}

#[test]
fn staged_object_bytes_bind_content_addressed_keys() -> Result<()> {
    let bytes = b"pack bytes";
    let actual = blake3_hex(bytes);
    let object = staged_object_for_bytes(
        format!("org/repo/v2/capsules/{}/{actual}", &actual[..2]),
        bytes,
    );

    validate_staged_object_bytes(&object, bytes)
}

#[test]
fn staged_object_bytes_reject_content_addressed_mismatch() {
    let bytes = b"pack bytes";
    let object = staged_object_for_bytes(format!("org/repo/v2/capsules/aa/{}", hash('a')), bytes);

    let err = validate_staged_object_bytes(&object, bytes)
        .expect_err("pack key must match staged content hash");

    assert!(
        err.to_string()
            .contains("content-addressed staged object hash mismatch"),
        "unexpected error: {err}"
    );
}

fn test_xorb_reference() -> Result<(String, Bytes, Vec<ExpectedXorbChunk>, Vec<u8>)> {
    use crab_xet::shard::{
        MDBXorbInfo, ShardWriter, XorbChunkSequenceEntry, XorbChunkSequenceHeader,
    };
    use crab_xet::xorb::builder::{RunId, XorbBuilder};
    use crab_xet::xorb::format::Chunk;

    let chunk = Chunk::new(Bytes::from_static(b"enterprise xorb payload"));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0))?;
    let xorb = builder
        .finalize()?
        .into_iter()
        .next()
        .ok_or_else(|| invalid("test xorb was not finalized"))?;

    let mut byte_offset = 0u32;
    let mut entries = Vec::with_capacity(xorb.placements.len());
    for placement in &xorb.placements {
        entries.push(XorbChunkSequenceEntry::new(
            placement.chunk_hash,
            placement.uncompressed_size,
            byte_offset,
        ));
        byte_offset = byte_offset
            .checked_add(placement.uncompressed_size)
            .ok_or_else(|| invalid("test xorb size overflow"))?;
    }

    let mut writer = ShardWriter::new();
    writer.add_xorb(Arc::new(MDBXorbInfo {
        metadata: XorbChunkSequenceHeader::new(xorb.hash, entries.len(), byte_offset),
        chunks: entries,
    }))?;
    let (shard_bytes, _) = writer.finalize()?;

    let key = canonical_global_content_path("xorbs", &xorb.hash.hex()).to_string();
    let refs = strict_xorb_references_from_shard(&shard_bytes)?;
    let expected_chunks = refs
        .get(&key)
        .cloned()
        .ok_or_else(|| invalid("test shard did not reference test xorb"))?;

    Ok((key, xorb.bytes, expected_chunks, shard_bytes))
}

#[test]
fn strict_shard_parse_reports_referenced_xorbs() -> Result<()> {
    let (key, xorb_bytes, expected_chunks, shard_bytes) = test_xorb_reference()?;
    let refs = strict_xorb_references_from_shard(&shard_bytes)?;

    assert_eq!(
        refs,
        BTreeMap::from([(key.clone(), expected_chunks.clone())])
    );
    validate_staged_xorb(&key, &xorb_bytes, &expected_chunks)?;
    validate_staged_xorb(&format!("org/repo/{key}"), &xorb_bytes, &expected_chunks)?;
    assert!(strict_xorb_references_from_shard(b"not a shard").is_err());
    Ok(())
}

#[test]
fn staged_xorb_validation_rejects_malformed_or_mismatched_bytes() -> Result<()> {
    let (key, xorb_bytes, mut expected_chunks, _) = test_xorb_reference()?;

    let malformed = validate_staged_xorb(&key, b"not a xorb", &expected_chunks)
        .expect_err("malformed staged xorb bytes must be rejected");
    assert!(
        malformed.to_string().contains("invalid staged xorb"),
        "unexpected error: {malformed}"
    );

    let first = expected_chunks
        .first_mut()
        .ok_or_else(|| invalid("test xorb had no chunks"))?;
    first.uncompressed_size = first.uncompressed_size.saturating_add(1);
    let mismatch = validate_staged_xorb(&key, &xorb_bytes, &expected_chunks)
        .expect_err("xorb metadata must match shard-declared chunk metadata");
    assert!(
        mismatch
            .to_string()
            .contains("chunk metadata does not match"),
        "unexpected error: {mismatch}"
    );
    Ok(())
}

#[tokio::test]
async fn promote_staged_objects_revalidates_staged_bytes_before_canonical_write() -> Result<()> {
    let store = store();
    let original = Bytes::from_static(b"pack");
    let pack_id = blake3_hex(&original);
    let canonical_key = format!("org/repo/v2/capsules/{}/{pack_id}", &pack_id[..2]);
    let object = staged_object_for_bytes(canonical_key.clone(), &original);
    let mut plan = capsule_push_plan();
    plan.staged_objects = vec![object.clone()];

    put_staged(&store, &object, original).await?;
    store
        .delete(&ObjectPath::from(object.staged_key.clone()))
        .await?;
    store
        .put(
            &ObjectPath::from(object.staged_key.clone()),
            Bytes::from_static(b"bad!"),
        )
        .await?;

    let err = promote_staged_writes(&store, &plan.staged_objects)
        .await
        .expect_err("tampered staged object must not be promoted");
    assert!(
        err.to_string().contains("staged object hash mismatch"),
        "unexpected error: {err}"
    );
    let canonical_err = store
        .get_with_etag(&ObjectPath::from(canonical_key))
        .await
        .expect_err("canonical object must not be written after promotion failure");
    assert!(matches!(canonical_err, StorageError::NotFound { .. }));
    Ok(())
}

#[tokio::test]
async fn read_verified_staged_object_rejects_an_oversized_provider_body() -> Result<()> {
    let store = store();
    let object = staged_object_for_bytes(
        "org/repo/v2/capsules/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .to_owned(),
        b"pack",
    );
    put_staged(&store, &object, Bytes::from_static(b"oversized")).await?;

    let error = read_verified_staged_object(&store, &object)
        .await
        .expect_err("staged reads must stop at their declared size");
    assert!(matches!(error, AuthServerError::CorruptObject { .. }));
    assert!(error.to_string().contains("bounded read"));
    Ok(())
}

#[tokio::test]
async fn promote_staged_objects_does_not_overwrite_existing_canonical_content() -> Result<()> {
    let store = store();
    let original = Bytes::from_static(b"pack");
    let pack_id = blake3_hex(&original);
    let canonical_key = format!("org/repo/v2/capsules/{}/{pack_id}", &pack_id[..2]);
    let canonical_path = ObjectPath::from(canonical_key.clone());
    let object = staged_object_for_bytes(canonical_key, &original);
    let mut plan = capsule_push_plan();
    plan.staged_objects = vec![object.clone()];

    let existing = Bytes::from_static(b"different-pack");
    store.put(&canonical_path, existing.clone()).await?;
    put_staged(&store, &object, original).await?;

    let err = promote_staged_writes(&store, &plan.staged_objects)
        .await
        .expect_err("promotion must not overwrite immutable canonical content");
    assert!(
        matches!(err, AuthServerError::CasConflict { .. }),
        "expected CasConflict, got {err:?}"
    );
    let (got, _etag) = store.get_with_etag(&canonical_path).await?;
    assert_eq!(got, existing);
    Ok(())
}

#[test]
fn prepared_view_scope_requires_normalized_source_repo() {
    let scope = PreparedViewScope {
        repo_prefix: "org/repo/acl-views/v2/aaaaaaaa/1-deadbeef".to_owned(),
        global_prefix: "org/repo/acl-views/v2/aaaaaaaa/1-deadbeef/.crab".to_owned(),
        source_repo: "org/repo/".to_owned(),
        scope_hash: hash('a'),
    };

    let err = validate_prepared_view_scope(&scope, "org/repo")
        .expect_err("source repo with trailing slash should be rejected");

    assert!(err.to_string().contains("source_repo is not normalized"));
}

#[test]
fn prepared_view_scope_requires_view_global_prefix() {
    let scope = PreparedViewScope {
        repo_prefix: "org/repo/acl-views/v2/aaaaaaaa/1-deadbeef".to_owned(),
        global_prefix: "org/repo/.crab".to_owned(),
        source_repo: "org/repo".to_owned(),
        scope_hash: hash('a'),
    };

    let err = validate_prepared_view_scope(&scope, "org/repo")
        .expect_err("view global prefix must be scoped to the prepared view");

    assert!(err.to_string().contains("global_prefix"));
}

#[test]
fn ref_update_requires_valid_full_branch_ref() {
    let valid = PushRefUpdate {
        ref_name: "refs/heads/feature".to_owned(),
        old_oid: Some(oid('1')),
        new_oid: oid('2'),
    };

    assert!(validate_ref_update(&valid).is_ok());

    for ref_name in [
        "heads/feature",
        "refs/tags/v1.0",
        "refs/notes/review",
        "refs/pull/1/head",
        "refs/heads/",
        "refs/heads/.hidden",
        "refs/heads/main.lock",
        "refs/heads/main/",
        "refs/heads/main@{1}",
        "refs/heads/main~1",
        "refs/heads/main:other",
        "refs//heads/main",
    ] {
        let update = PushRefUpdate {
            ref_name: ref_name.to_owned(),
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
        };
        assert!(
            validate_ref_update(&update).is_err(),
            "expected {ref_name} to be rejected"
        );
    }
}

#[test]
fn ref_update_rejects_noop_ref_mutation() {
    let update = PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('2')),
        new_oid: oid('2'),
    };

    let err = validate_ref_update(&update).expect_err("no-op ref update must be rejected");
    assert!(
        err.to_string().contains("no-op ref updates"),
        "unexpected error: {err}"
    );
}

#[test]
fn ref_update_rejects_case_insensitive_noop_ref_mutation() {
    let update = PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('a').to_ascii_uppercase()),
        new_oid: oid('a'),
    };

    let err = validate_ref_update(&update).expect_err("no-op ref update must be rejected");
    assert!(
        err.to_string().contains("no-op ref updates"),
        "unexpected error: {err}"
    );
}
