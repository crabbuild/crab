use super::*;

use std::sync::Arc;

use bytes::Bytes;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};

use crate::storage::store::{BucketIdentity, Store};

fn resolved(inner: Arc<dyn ObjectStore>, prefix: &str) -> ResolvedStore {
    ResolvedStore {
        store: Store::new(inner),
        bucket: BucketIdentity::local_unset(),
        prefix: prefix.to_owned(),
    }
}

async fn seed(store: &Arc<dyn ObjectStore>, key: &str, body: &[u8]) {
    store
        .put(
            &ObjectPath::from(key.to_owned()),
            PutPayload::from(Bytes::from(body.to_vec())),
        )
        .await
        .expect("seed");
}

// ── path helper ─────────────────────────────────────────────

#[test]
fn gitattributes_path_handles_empty_and_nested_prefixes() {
    assert_eq!(gitattributes_path("").as_ref(), ".gitattributes");
    assert_eq!(
        gitattributes_path("data/v2").as_ref(),
        "data/v2/.gitattributes"
    );
}

// ── 10.3: .gitattributes with filter=lfs → LfsFormat ────────

#[tokio::test]
async fn filter_lfs_line_is_detected_as_lfs_format() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    seed(
        &inner,
        "src/.gitattributes",
        b"*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .await;
    let src = resolved(Arc::clone(&inner), "src");
    let cancel = CancellationToken::new();

    let got = detect_lfs_source(&src, &cancel).await.unwrap();
    assert!(matches!(got, LfsDetection::LfsFormat { .. }));
}

#[tokio::test]
async fn filter_lfs_line_among_others_is_still_detected() {
    // Mixed attributes: a plain binary line plus one LFS line
    // — the LFS line is enough to refuse.
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    seed(
        &inner,
        ".gitattributes",
        b"*.md text\n\
              *.png binary\n\
              *.safetensors filter=lfs diff=lfs merge=lfs -text\n",
    )
    .await;
    let src = resolved(Arc::clone(&inner), "");
    let cancel = CancellationToken::new();

    assert!(matches!(
        detect_lfs_source(&src, &cancel).await.unwrap(),
        LfsDetection::LfsFormat { .. }
    ));
}

// ── 10.3: plain .gitattributes → Plain ──────────────────────

#[tokio::test]
async fn plain_gitattributes_is_classified_plain() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    seed(&inner, "src/.gitattributes", b"*.md text\n*.png binary\n").await;
    let src = resolved(Arc::clone(&inner), "src");
    let cancel = CancellationToken::new();

    assert_eq!(
        detect_lfs_source(&src, &cancel).await.unwrap(),
        LfsDetection::Plain
    );
}

// ── 10.3: no .gitattributes → Plain ─────────────────────────

#[tokio::test]
async fn missing_gitattributes_is_classified_plain() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    // Seed an unrelated object so the store isn't empty.
    seed(&inner, "src/data.bin", b"hello").await;
    let src = resolved(Arc::clone(&inner), "src");
    let cancel = CancellationToken::new();

    assert_eq!(
        detect_lfs_source(&src, &cancel).await.unwrap(),
        LfsDetection::Plain
    );
}

#[tokio::test]
async fn empty_bucket_is_classified_plain() {
    // No prefix, no objects at all — the NotFound path at the
    // bucket root still lands in `Plain`.
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let src = resolved(Arc::clone(&inner), "");
    let cancel = CancellationToken::new();

    assert_eq!(
        detect_lfs_source(&src, &cancel).await.unwrap(),
        LfsDetection::Plain
    );
}

#[tokio::test]
async fn cancellation_short_circuits_before_get() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let src = resolved(Arc::clone(&inner), "");
    let cancel = CancellationToken::new();
    cancel.cancel();

    let err = detect_lfs_source(&src, &cancel).await.unwrap_err();
    assert!(matches!(err, CrabError::Cancelled), "got {err:?}");
}
