use super::*;

fn attributes(etag: &str) -> ObjectAttributes {
    ObjectAttributes::new(
        ObjectId::empty_blob(gix_hash::Kind::Sha1),
        etag.to_owned(),
        0,
        0,
        PutAttributes::default(),
    )
}

fn checkpoint_repository(store: Store) -> Repository {
    let config = serde_json::from_value(serde_json::json!({
        "name": "repository",
        "provider": "local",
        "bucket": "memory",
        "prefix": "checkpoint-test",
    }))
    .unwrap();
    Repository::new(config, store).unwrap()
}

#[tokio::test]
async fn checkpoint_successors_do_not_read_the_confirmed_predecessor_body() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_byte_observer(Arc::new(move |bytes| {
            observed.fetch_add(bytes as usize, Ordering::Relaxed);
        }));
    let repository = checkpoint_repository(store.clone());
    let mut manifest = Manifest::empty_complete();
    let mut last = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    manifest.mark_checkpoint(last);
    let first = prepare_checkpoint("refs/heads/main", last, &manifest)
        .unwrap()
        .unwrap();
    assert!(publish_checkpoint(&repository, &first).await.unwrap());
    reads.store(0, Ordering::Relaxed);

    for index in 1..=3 {
        last = ObjectId::from_hex(format!("{index:040x}").as_bytes()).unwrap();
        manifest.mark_checkpoint(last);
        let next = prepare_checkpoint("refs/heads/main", last, &manifest)
            .unwrap()
            .unwrap();
        assert!(publish_checkpoint(&repository, &next).await.unwrap());
    }

    let read_bytes = reads.load(Ordering::Relaxed);
    let path = checkpoint_slot_path(&repository.layout, &first.slot).unwrap();
    let (bytes, _) = store
        .get_with_etag_bounded(&path, MAX_MANIFEST_BYTES)
        .await
        .unwrap();
    let stored = parse_checkpoint(&bytes).unwrap();
    assert_eq!((read_bytes, stored.commit), (0, last.to_string()));
}

#[tokio::test]
async fn checkpoint_version_conflicts_revalidate_before_replacing_corrupt_state() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let repository = checkpoint_repository(store.clone());
    let mut manifest = Manifest::empty_complete();
    let first = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    manifest.mark_checkpoint(first);
    let prepared = prepare_checkpoint("refs/heads/main", first, &manifest)
        .unwrap()
        .unwrap();
    assert!(publish_checkpoint(&repository, &prepared).await.unwrap());
    let path = checkpoint_slot_path(&repository.layout, &prepared.slot).unwrap();
    let corrupt = Bytes::from_static(b"corrupt checkpoint");
    store.put_overwrite(&path, corrupt.clone()).await.unwrap();

    manifest.mark_checkpoint(ObjectId::empty_blob(gix_hash::Kind::Sha1));
    let next = prepare_checkpoint("refs/heads/main", manifest.checkpoint.unwrap(), &manifest)
        .unwrap()
        .unwrap();
    let result = publish_checkpoint(&repository, &next).await;
    let (remaining, _) = store
        .get_with_etag_bounded(&path, MAX_MANIFEST_BYTES)
        .await
        .unwrap();
    assert!(matches!(result, Err(crate::Error::Attributes { .. })) && remaining == corrupt);
}

#[test]
fn newest_delta_change_wins_without_retaining_history() {
    let mut selected = BTreeMap::new();
    retain_newest_changes(
        &mut selected,
        BTreeMap::from([
            ("same".to_owned(), Some(attributes("new"))),
            ("deleted".to_owned(), None),
        ]),
    );
    retain_newest_changes(
        &mut selected,
        BTreeMap::from([
            ("same".to_owned(), Some(attributes("old"))),
            ("deleted".to_owned(), Some(attributes("old"))),
            ("older".to_owned(), Some(attributes("old"))),
        ]),
    );

    assert_eq!(
        selected["same"].as_ref().map(|value| value.etag.as_str()),
        Some("new")
    );
    assert!(selected["deleted"].is_none());
    assert_eq!(
        selected["older"].as_ref().map(|value| value.etag.as_str()),
        Some("old")
    );
}

#[test]
fn version_two_delta_without_checkpoint_marker_remains_compatible() {
    let delta: Delta = serde_json::from_str(r#"{"version":2,"changes":{}}"#).unwrap();

    assert!(!delta.checkpoint);
}

#[test]
fn manifest_memory_estimate_tracks_replacement_and_removal() {
    let mut manifest = Manifest::default();
    manifest.update("object".to_owned(), Some(attributes("first")));
    manifest.update("object".to_owned(), Some(attributes("replacement")));
    let rebuilt = Manifest::from_objects(
        manifest
            .objects
            .iter()
            .map(|(path, attributes)| (path.to_string(), attributes.as_ref().clone()))
            .collect(),
        false,
    );
    assert_eq!(manifest.estimated_bytes(), rebuilt.estimated_bytes());

    manifest.update("object".to_owned(), None);
    assert_eq!(manifest.estimated_bytes(), 0);
}

#[test]
fn shared_entry_accounting_preserves_the_wire_size_limit() {
    let mut manifest = Manifest::empty_complete();
    manifest.update("object".to_owned(), Some(attributes("value")));
    let entry_headers = 4 * std::mem::size_of::<usize>();
    assert_eq!(
        manifest.estimated_bytes(),
        manifest.estimated_wire_bytes + entry_headers
    );
    // The retained in-memory representation must not narrow the existing
    // encoded checkpoint limit or escape retention-pool accounting.
    manifest.estimated_wire_bytes = MAX_CHECKPOINT_DECODED_BYTES as usize - 1;
    assert!(manifest.estimated_bytes() > MAX_CHECKPOINT_DECODED_BYTES as usize);
    assert!(checkpoint_eligible(&manifest));
    manifest.estimated_wire_bytes = MAX_CHECKPOINT_DECODED_BYTES as usize + 1;
    assert!(!checkpoint_eligible(&manifest));
}

#[test]
fn shared_checkpoint_objects_preserve_the_original_ordered_json_bytes() {
    #[derive(Serialize)]
    struct OriginalPayload<'a> {
        version: u32,
        commit: String,
        complete: bool,
        objects: &'a BTreeMap<String, ObjectAttributes>,
    }
    let mut objects = BTreeMap::new();
    for path in ["z/last", "unicode/é", "escaped/\"back\\slash", "a/first"] {
        let mut value = attributes(path);
        value.metadata = BTreeMap::from([("name".to_owned(), "quotes \" and \\".to_owned())]);
        value.tags = BTreeMap::from([("tag".to_owned(), "value".to_owned())]);
        objects.insert(path.to_owned(), value);
    }
    let commit = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let expected = serde_json::to_vec(&OriginalPayload {
        version: VERSION,
        commit: commit.to_string(),
        complete: true,
        objects: &objects,
    })
    .unwrap();
    let manifest = Manifest::from_objects(objects, true);
    let checkpoint = prepare_checkpoint("refs/heads/main", commit, &manifest)
        .unwrap()
        .unwrap();
    let mut actual = Vec::new();
    GzDecoder::new(checkpoint.bytes.as_ref())
        .read_to_end(&mut actual)
        .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn checkpoint_limits_actual_json_bytes_including_escaped_keys() {
    let commit = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let mut manifest = Manifest::empty_complete();
    manifest.update(
        format!("escaped/{}", "\"\\".repeat(64)),
        Some(attributes("value")),
    );
    let payload = serde_json::to_vec(&CheckpointPayload {
        version: VERSION,
        commit: commit.to_string(),
        complete: true,
        objects: CheckpointObjects(&manifest.objects),
    })
    .unwrap();
    let actual_bytes = payload.len() as u64;
    let estimate = manifest.estimated_wire_bytes as u64;
    assert!(estimate < actual_bytes);
    let maximum = (actual_bytes + estimate) / 2;
    assert!(
        prepare_checkpoint_with_decoded_limit("refs/heads/main", commit, &manifest, maximum,)
            .unwrap()
            .is_none(),
        "JSON escaping must not permit an unreadable oversized checkpoint"
    );
    let exact =
        prepare_checkpoint_with_decoded_limit("refs/heads/main", commit, &manifest, actual_bytes)
            .unwrap()
            .unwrap();
    let mut decoded = Vec::new();
    GzDecoder::new(exact.bytes.as_ref())
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, payload);
}

#[test]
fn oversized_manifest_skips_checkpoint_before_serialization() {
    let manifest = Manifest {
        objects: Default::default(),
        estimated_wire_bytes: MAX_CHECKPOINT_DECODED_BYTES as usize + 1,
        complete: false,
        ..Manifest::default()
    };

    assert!(
        prepare_checkpoint(
            "refs/heads/main",
            ObjectId::empty_tree(gix_hash::Kind::Sha1),
            &manifest,
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn complete_listing_pages_objects_and_prefixes_without_git_traversal() {
    let mut manifest = Manifest::empty_complete();
    for path in [
        "prefix/a-1",
        "prefix/a/item",
        "prefix/a0",
        "prefix/b/item",
        "prefix/c",
        "prefix/.git/hidden",
    ] {
        manifest.update(path.to_owned(), Some(attributes(path)));
    }

    let first = manifest
        .complete_listing("prefix/", None, Some(b'/'), 2)
        .unwrap();
    assert_eq!(
        first,
        ManifestListingPage {
            items: vec![
                ManifestListingItem::Object {
                    path: "prefix/a-1".to_owned(),
                    attributes: ListingAttributes {
                        etag: "prefix/a-1".to_owned(),
                        size: 0,
                        modified_seconds: 0,
                    },
                },
                ManifestListingItem::CommonPrefix("prefix/a/".to_owned()),
            ],
            has_more: true,
        }
    );
    let second = manifest
        .complete_listing("prefix/", Some("prefix/a/"), Some(b'/'), 2)
        .unwrap();
    assert_eq!(
        second.items,
        vec![
            ManifestListingItem::Object {
                path: "prefix/a0".to_owned(),
                attributes: ListingAttributes {
                    etag: "prefix/a0".to_owned(),
                    size: 0,
                    modified_seconds: 0,
                },
            },
            ManifestListingItem::CommonPrefix("prefix/b/".to_owned()),
        ]
    );
    assert!(second.has_more);
}

#[test]
fn incomplete_manifest_cannot_replace_git_tree_listing() {
    let mut manifest = Manifest::default();
    manifest.update("known".to_owned(), Some(attributes("known")));

    assert!(manifest.complete_listing("", None, None, 1000).is_none());
}

#[test]
fn checkpoint_round_trips_a_large_namespace() {
    let mut manifest = Manifest::empty_complete();
    for index in 0..4096 {
        let path = format!("namespace/object-{index:08}");
        manifest.update(path.clone(), Some(attributes(&path)));
    }
    let commit = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let payload = CheckpointPayload {
        version: VERSION,
        commit: commit.to_string(),
        complete: true,
        objects: CheckpointObjects(&manifest.objects),
    };
    let expected = serde_json::to_vec(&payload).unwrap();
    let checkpoint = prepare_checkpoint("refs/heads/main", commit, &manifest)
        .unwrap()
        .unwrap();
    let mut actual = Vec::new();
    GzDecoder::new(checkpoint.bytes.as_ref())
        .read_to_end(&mut actual)
        .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn checkpoint_persists_complete_namespace_proof() {
    let commit = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let complete = prepare_checkpoint("refs/heads/main", commit, &Manifest::empty_complete())
        .unwrap()
        .unwrap();
    assert!(complete.bytes.starts_with(GZIP_MAGIC));
    let stored = parse_checkpoint(&complete.bytes).unwrap();

    assert_eq!(stored.version, VERSION);
    assert_eq!(stored.commit, commit.to_string());
    assert!(stored.complete);

    let legacy = parse_checkpoint(
        format!(r#"{{"version":1,"commit":"{commit}","objects":{{}}}}"#).as_bytes(),
    )
    .unwrap();
    assert!(!legacy.complete);
}
