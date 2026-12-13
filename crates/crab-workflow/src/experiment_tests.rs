use std::collections::HashSet;
use std::thread;
use std::time::Duration;

use super::*;
use crate::WorkflowError;

/// Fabricate a deterministic [`StageHash`] whose first byte is the
/// given prefix. Keeps the sharding tests straightforward to read.
fn stage_hash_with_first_byte(first: u8) -> StageHash {
    let mut bytes = [0u8; 32];
    bytes[0] = first;
    // Fill the rest with a recognizable pattern so the full hex is
    // easy to eyeball in failures.
    for (i, slot) in bytes.iter_mut().enumerate().skip(1) {
        *slot = (i as u8).wrapping_add(0x10);
    }
    StageHash(bytes)
}

#[test]
fn new_v7_produces_version_seven() {
    let id = ExperimentId::new_v7();
    assert_eq!(
        id.as_uuid().get_version_num(),
        7,
        "ExperimentId::new_v7 must always produce a UUIDv7"
    );
}

#[test]
fn new_v7_ids_sort_in_chronological_order_as_strings() {
    // UUIDv7's leading 48 bits are a millisecond unix timestamp, so
    // ten IDs generated over a few milliseconds must sort
    // chronologically when compared as their canonical strings.
    // The sleep is 2ms to ensure the timestamp actually advances
    // between consecutive IDs on high-resolution clocks.
    let mut ids = Vec::with_capacity(10);
    for _ in 0..10 {
        ids.push(ExperimentId::new_v7());
        thread::sleep(Duration::from_millis(2));
    }

    let as_strings: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let mut sorted = as_strings.clone();
    sorted.sort();

    assert_eq!(
        as_strings, sorted,
        "UUIDv7 string form must sort chronologically"
    );

    // Duplicate IDs would break the sort-equality check silently
    // (both halves would match); assert distinctness explicitly.
    let distinct: HashSet<&String> = as_strings.iter().collect();
    assert_eq!(distinct.len(), 10, "ten sequential v7 IDs must be distinct");
}

#[test]
fn display_and_from_str_round_trip() {
    let id = ExperimentId::new_v7();
    let s = id.to_string();
    let parsed: ExperimentId = s.parse().expect("canonical form must round-trip");
    assert_eq!(id, parsed);
    assert_eq!(s, parsed.to_string());
}

#[test]
fn from_str_rejects_too_short() {
    let err = "abc".parse::<ExperimentId>().unwrap_err();
    assert!(
        matches!(err, WorkflowError::ExperimentIdInvalid { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn from_str_rejects_non_hex() {
    let err = "01931b9e-4b3c-7b2a-b9f0-zzzzzzzzzzzz"
        .parse::<ExperimentId>()
        .unwrap_err();
    assert!(matches!(err, WorkflowError::ExperimentIdInvalid { .. }));
}

#[test]
fn from_str_rejects_uppercase() {
    // Canonical form is lowercase; uppercase hex round-trips
    // through `Uuid::parse_str` but would cause byte-level drift
    // vs. `to_string()`.
    let id = ExperimentId::new_v7();
    let upper = id.to_string().to_ascii_uppercase();
    let err = upper.parse::<ExperimentId>().unwrap_err();
    assert!(matches!(err, WorkflowError::ExperimentIdInvalid { .. }));
}

#[test]
fn from_str_rejects_non_v7_uuid() {
    // A well-known v4 UUID — version nibble is 4, not 7. FromStr
    // must reject it even though the hex itself is valid.
    let v4 = "f47ac10b-58cc-4372-a567-0e02b2c3d479";
    let err = v4.parse::<ExperimentId>().unwrap_err();
    match err {
        WorkflowError::ExperimentIdInvalid { raw, reason } => {
            assert_eq!(raw, v4);
            assert!(reason.contains("UUIDv7"), "reason was: {reason}");
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn exp_ref_builder_uses_canonical_prefix() {
    // Pin a known v7 UUID (valid version nibble, lowercase hex) so
    // this test locks down the wire format of the ref name.
    let raw = "01931b9e-4b3c-7b2a-b9f0-0123456789ab";
    let id: ExperimentId = raw.parse().expect("v7 uuid must parse");
    assert_eq!(exp_ref(&id), format!("refs/crab/exp/{raw}"));
}

#[test]
fn exp_meta_ref_builder_uses_canonical_prefix() {
    let raw = "01931b9e-4b3c-7b2a-b9f0-0123456789ab";
    let id: ExperimentId = raw.parse().expect("v7 uuid must parse");
    assert_eq!(exp_meta_ref(&id), format!("refs/crab/exp-meta/{raw}"));
}

#[test]
fn stage_ref_builder_uses_canonical_prefix_and_hex() {
    let hash = stage_hash_with_first_byte(0xab);
    let r = stage_ref(&hash);
    assert!(r.starts_with("refs/crab/stages/"), "ref: {r}");
    assert!(r.ends_with(&hash.as_hex()), "ref: {r}");
}

#[test]
fn stage_entry_object_path_shards_on_first_two_hex_chars() {
    // Hash beginning with byte 0xab → hex "ab..." → shard "ab".
    let hash = stage_hash_with_first_byte(0xab);
    let path = stage_entry_object_path(&hash);
    let full_hex = hash.as_hex();

    assert_eq!(
        path,
        format!("workflow/stages/ab/{full_hex}.json"),
        "unexpected object path: {path}"
    );
    assert!(!path.starts_with('/'), "object keys must not be absolute");
}

#[test]
fn exp_meta_object_path_is_repo_scoped_and_relative() {
    let raw = "01931b9e-4b3c-7b2a-b9f0-0123456789ab";
    let id: ExperimentId = raw.parse().expect("v7 uuid must parse");
    let path = exp_meta_object_path(&id);
    assert_eq!(path, format!("workflow/exp/{raw}/meta.json"));
    assert!(!path.starts_with('/'));
}

#[test]
fn exp_stage_refs_object_path_is_repo_scoped_and_relative() {
    let raw = "01931b9e-4b3c-7b2a-b9f0-0123456789ab";
    let id: ExperimentId = raw.parse().expect("v7 uuid must parse");
    let path = exp_stage_refs_object_path(&id);
    assert_eq!(path, format!("workflow/exp/{raw}/stage-refs.json"));
    assert!(!path.starts_with('/'));
}

#[test]
fn serde_round_trips_through_string_form() {
    let id = ExperimentId::new_v7();
    let json = serde_json::to_string(&id).expect("serialize must succeed");

    // The on-wire form is the quoted canonical string, not a
    // JSON-array of 16 bytes. This pins the human-readable
    // contract downstream consumers rely on.
    assert_eq!(json, format!("\"{id}\""));

    let back: ExperimentId = serde_json::from_str(&json).expect("deserialize must succeed");
    assert_eq!(id, back);
}

#[test]
fn serde_rejects_non_v7_json_payload() {
    // Confirm the Deserialize path routes through the same
    // validator — a v4 UUID must fail deserialization loudly
    // rather than sneak through as a valid ExperimentId.
    let v4_json = "\"f47ac10b-58cc-4372-a567-0e02b2c3d479\"";
    let res: std::result::Result<ExperimentId, _> = serde_json::from_str(v4_json);
    assert!(res.is_err(), "v4 UUID must fail deserialization");
}

#[test]
fn ref_prefix_constants_match_builder_output() {
    // The constants and the builders must stay in lock-step; the
    // GC walker uses the constants to match refs the builders
    // produced. Regression-proof it.
    let raw = "01931b9e-4b3c-7b2a-b9f0-0123456789ab";
    let id: ExperimentId = raw.parse().expect("v7 uuid must parse");
    assert!(exp_ref(&id).starts_with(EXP_REF_PREFIX));
    assert!(exp_meta_ref(&id).starts_with(EXP_META_REF_PREFIX));

    let hash = stage_hash_with_first_byte(0x00);
    assert!(stage_ref(&hash).starts_with(STAGE_REF_PREFIX));
}

// ───────────── ExperimentMetadata + CAS helpers ─────────────

fn sample_metadata(id: ExperimentId) -> ExperimentMetadata {
    // Exercise every field — a struct with an always-empty
    // optional map would let reorder bugs hide.
    let mut param_overrides = BTreeMap::new();
    param_overrides.insert("model.lr".to_owned(), "0.001".to_owned());
    param_overrides.insert("data.window".to_owned(), "30".to_owned());

    let mut stages = BTreeMap::new();
    stages.insert("train".to_owned(), "aa".repeat(32));
    stages.insert("evaluate".to_owned(), "bb".repeat(32));

    let mut metrics = BTreeMap::new();
    metrics.insert(
        "metrics/train.json".to_owned(),
        serde_json::json!({ "loss": 0.12, "acc": 0.93 }),
    );

    ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "abcdef0123456789abcdef0123456789abcdef01".to_owned(),
        queue_commit: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
        name: Some("baseline-tune".to_owned()),
        message: Some("tune baseline learning rate".to_owned()),
        status: "success".to_owned(),
        param_overrides,
        stages,
        metrics,
        cli_args: vec!["exp".to_owned(), "run".to_owned(), "--set".to_owned()],
        host_fingerprint: "linux-x86_64-crab-0.8.0".to_owned(),
        started_at: "2026-04-27T14:23:11.083Z".to_owned(),
        ended_at: Some("2026-04-27T14:31:02.441Z".to_owned()),
    }
}

fn pinned_id() -> ExperimentId {
    // Fixed v7 UUID — avoids flaky tests that depend on
    // wall-clock when comparing byte outputs across CI runs.
    "01931b9e-4b3c-7b2a-b9f0-0123456789ab"
        .parse()
        .expect("v7 uuid must parse")
}

#[test]
fn metadata_canonical_json_is_byte_stable() {
    // Two back-to-back serializations of the same logical value
    // must produce identical bytes. This is what
    // `ExperimentMetadata::content_hash` depends on.
    let meta = sample_metadata(pinned_id());
    let a = meta.canonical_json().expect("serialize ok");
    let b = meta.canonical_json().expect("serialize ok");
    assert_eq!(a, b, "canonical JSON must be byte-identical across calls");
}

#[test]
fn metadata_canonical_json_is_order_independent_for_maps() {
    // `BTreeMap` guarantees sorted iteration, but verify that
    // inserting keys in different orders into two separate maps
    // produces byte-identical canonical JSON — the property the
    // GC walker and `exp diff` rely on.
    let id = pinned_id();
    let mut a = sample_metadata(id);
    let mut b = sample_metadata(id);

    // Rebuild maps with opposite insertion order. `BTreeMap`
    // iteration is still sorted, so outputs must match.
    a.param_overrides = BTreeMap::new();
    a.param_overrides.insert("a".to_owned(), "1".to_owned());
    a.param_overrides.insert("z".to_owned(), "26".to_owned());

    b.param_overrides = BTreeMap::new();
    b.param_overrides.insert("z".to_owned(), "26".to_owned());
    b.param_overrides.insert("a".to_owned(), "1".to_owned());

    assert_eq!(
        a.canonical_json().expect("a ok"),
        b.canonical_json().expect("b ok"),
        "BTreeMap insertion order must not affect canonical JSON"
    );
}

#[test]
fn metadata_round_trips_through_canonical_json() {
    let meta = sample_metadata(pinned_id());
    let bytes = meta.canonical_json().expect("serialize ok");
    let back: ExperimentMetadata = serde_json::from_slice(&bytes).expect("deserialize ok");
    assert_eq!(meta, back);
}

#[test]
fn retired_metadata_shape_is_rejected() {
    let mut value = serde_json::to_value(sample_metadata(pinned_id())).expect("serialize ok");
    let object = value.as_object_mut().expect("metadata object");
    object.insert("schema_version".to_owned(), serde_json::json!(2));
    object.remove("status");

    assert!(serde_json::from_value::<ExperimentMetadata>(value).is_err());
}

#[test]
fn metadata_content_hash_is_64_hex_chars() {
    let meta = sample_metadata(pinned_id());
    let hash = meta.content_hash().expect("hash ok");
    assert_eq!(hash.len(), 64, "blake3 hex must be 64 chars");
    assert!(
        hash.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "hash must be lowercase hex: {hash}"
    );
}

#[test]
fn build_exp_ref_cas_targets_commit_ref() {
    let id = pinned_id();
    let oid = "deadbeefcafebabedeadbeefcafebabedeadbeef";
    let etag = Some("etag-123".to_owned());

    let op = build_exp_ref_cas(&id, oid, etag.clone());
    assert_eq!(op.ref_name, format!("refs/crab/exp/{id}"));
    assert_eq!(op.new_sha, oid);
    assert_eq!(op.expected_etag, etag);
}

#[test]
fn build_exp_ref_cas_accepts_none_etag() {
    let id = pinned_id();
    let op = build_exp_ref_cas(&id, "deadbeef", None);
    assert!(
        op.expected_etag.is_none(),
        "None etag must pass through for first-write semantics"
    );
}

#[test]
fn build_exp_meta_ref_cas_targets_meta_ref() {
    let id = pinned_id();
    let hash = "ff".repeat(32);
    let op = build_exp_meta_ref_cas(&id, &hash, None);
    assert_eq!(op.ref_name, format!("refs/crab/exp-meta/{id}"));
    assert_eq!(op.new_sha, hash);
}

/// In-memory mock `ExperimentMetaRead` used to exercise the read
/// helper. Stores refs and objects in plain maps — a minimal
/// parallel to the `SuccessStore` pattern in
/// `pipelined_commit::tests`.
#[derive(Default)]
struct MockMetaStore {
    refs: std::collections::HashMap<String, String>,
    objects: std::collections::HashMap<String, Vec<u8>>,
}

impl ExperimentMetaRead for MockMetaStore {
    async fn read_ref(&self, ref_name: &str) -> Result<Option<String>> {
        Ok(self.refs.get(ref_name).cloned())
    }

    async fn read_object(&self, object_path: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.objects.get(object_path).cloned())
    }
}

#[tokio::test]
async fn read_experiment_metadata_hit_returns_metadata() {
    let id = pinned_id();
    let meta = sample_metadata(id);
    let bytes = meta.canonical_json().expect("serialize ok");
    let hash = meta.content_hash().expect("hash ok");

    let mut store = MockMetaStore::default();
    store.refs.insert(exp_meta_ref(&id), hash);
    store.objects.insert(exp_meta_object_path(&id), bytes);

    let got = read_experiment_metadata(&store, &id)
        .await
        .expect("read ok");
    assert_eq!(got, Some(meta));
}

#[tokio::test]
async fn read_experiment_metadata_rejects_identity_mismatches() {
    let id = pinned_id();
    for wrong_id in [false, true] {
        let mut meta = sample_metadata(id);
        if wrong_id {
            meta.exp_id = ExperimentId::new_v7();
        }
        let hash = if wrong_id {
            meta.content_hash().unwrap()
        } else {
            "00".repeat(32)
        };
        let mut store = MockMetaStore::default();
        store.refs.insert(exp_meta_ref(&id), hash);
        store
            .objects
            .insert(exp_meta_object_path(&id), meta.canonical_json().unwrap());
        let result = read_experiment_metadata(&store, &id).await;
        assert!(
            matches!(result, Err(CrabError::CorruptObject { .. })),
            "wrong_id={wrong_id}: {result:?}"
        );
    }
}

#[tokio::test]
async fn read_experiment_metadata_accepts_noncanonical_json() {
    let id = pinned_id();
    let meta = sample_metadata(id);
    let mut store = MockMetaStore::default();
    store
        .refs
        .insert(exp_meta_ref(&id), meta.content_hash().unwrap());
    store.objects.insert(
        exp_meta_object_path(&id),
        serde_json::to_vec_pretty(&meta).unwrap(),
    );
    assert_eq!(
        read_experiment_metadata(&store, &id).await.unwrap(),
        Some(meta)
    );
}

#[tokio::test]
async fn read_experiment_metadata_missing_ref_returns_none() {
    let id = pinned_id();
    let store = MockMetaStore::default();
    let got = read_experiment_metadata(&store, &id)
        .await
        .expect("read ok");
    assert!(got.is_none(), "missing ref must surface as Ok(None)");
}

#[tokio::test]
async fn read_experiment_metadata_ref_without_object_returns_none() {
    // Ref points somewhere but the blob itself is gone (e.g.
    // concurrent GC raced a reader). The helper logs and
    // returns None so downstream callers can skip this exp.
    let id = pinned_id();
    let mut store = MockMetaStore::default();
    store.refs.insert(exp_meta_ref(&id), "ff".repeat(32));
    // Intentionally no matching object.

    let got = read_experiment_metadata(&store, &id)
        .await
        .expect("read ok");
    assert!(got.is_none(), "missing object must surface as Ok(None)");
}

#[tokio::test]
async fn read_experiment_metadata_rejects_newer_schema() {
    let id = pinned_id();
    // Hand-craft a blob stamped with a schema version this
    // binary doesn't know about.
    let future_blob = serde_json::json!({
        "schema_version": 999u16,
        "exp_id": id,
        "base_commit": "x",
        "queue_commit": null,
        "param_overrides": {},
        "stages": {},
        "metrics": {},
        "cli_args": [],
        "host_fingerprint": "test",
        "started_at": "2026-01-01T00:00:00.000Z",
        "ended_at": null,
    });
    let bytes = serde_json::to_vec(&future_blob).expect("serialize ok");

    let mut store = MockMetaStore::default();
    store.refs.insert(exp_meta_ref(&id), "dummy".to_owned());
    store.objects.insert(exp_meta_object_path(&id), bytes);

    let err = read_experiment_metadata(&store, &id)
        .await
        .expect_err("newer schema must error");
    match err {
        CrabError::WorkflowExperimentMetadataSchemaNewer {
            id: got_id,
            found,
            supported,
        } => {
            assert_eq!(got_id, id.to_string());
            assert_eq!(found, 999);
            assert_eq!(supported, EXPERIMENT_METADATA_MAX_SUPPORTED_SCHEMA);
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[tokio::test]
async fn read_experiment_metadata_preserves_malformed_json_source() {
    let id = pinned_id();
    let mut store = MockMetaStore::default();
    store.refs.insert(exp_meta_ref(&id), "dummy".to_owned());
    store
        .objects
        .insert(exp_meta_object_path(&id), b"not even json".to_vec());

    let err = read_experiment_metadata(&store, &id)
        .await
        .expect_err("malformed blob must error");
    assert!(
        std::error::Error::source(&err)
            .and_then(|source| source.downcast_ref::<serde_json::Error>())
            .is_some(),
        "got: {err}"
    );
}

#[test]
fn metadata_decoding_rejects_unsupported_versions() {
    let id = pinned_id();
    for version in [0, 2, u16::MAX] {
        let mut meta = sample_metadata(id);
        meta.schema_version = version;
        let result = ExperimentMetadata::from_json(&meta.canonical_json().unwrap(), &id);
        assert!(
            matches!(result, Err(CrabError::WorkflowExperimentMetadataSchemaNewer { found, .. }) if found == version)
        );
    }
}

#[test]
fn experiment_wrapper_defaults_to_no_commit_oid() {
    let exp = Experiment::new(sample_metadata(pinned_id()));
    assert!(exp.commit_oid.is_none());
    assert_eq!(exp.id(), &pinned_id());
}
