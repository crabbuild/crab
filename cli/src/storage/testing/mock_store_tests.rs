use super::*;
use crate::core::error::CrabError;
use bytes::Bytes;
use crab_storage::map_object_store_error;
use object_store::{PutMode, PutOptions};

#[tokio::test]
async fn put_and_get_round_trip_through_wrapper() {
    let store = MockStore::new();
    let path = Path::from("blobs/hello");

    store
        .put(&path, PutPayload::from_static(b"hi"))
        .await
        .unwrap();
    let body = store.get(&path).await.unwrap().bytes().await.unwrap();
    assert_eq!(body.as_ref(), b"hi");
}

#[tokio::test]
async fn injected_generic_fails_once_then_succeeds() {
    let store = MockStore::new();
    let path = Path::from("blobs/retry");
    store.inject_failure(FailSpec::Generic).await;

    let first = store.put(&path, PutPayload::from_static(b"x")).await;
    assert!(
        matches!(first, Err(object_store::Error::Generic { .. })),
        "first call should fail with injected Generic, got {first:?}"
    );

    // Queue drained; next call proceeds normally.
    store
        .put(&path, PutPayload::from_static(b"x"))
        .await
        .unwrap();
    let body = store.get(&path).await.unwrap().bytes().await.unwrap();
    assert_eq!(body.as_ref(), b"x");
}

#[tokio::test]
async fn injected_precondition_maps_to_cas_conflict() {
    let store = MockStore::new();
    let path = Path::from("refs/heads/main");
    store.inject_failure(FailSpec::Precondition).await;

    let err = store
        .put_opts(
            &path,
            PutPayload::from_static(b"v1"),
            PutOptions::from(PutMode::Create),
        )
        .await
        .expect_err("injected precondition must fail");

    let mapped = CrabError::from(map_object_store_error(err, path.as_ref()));
    assert!(
        matches!(mapped, CrabError::CasConflict { .. }),
        "expected CasConflict, got {mapped:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn latency_only_delays_the_next_call() {
    let store = MockStore::new();
    let path = Path::from("blobs/slow");
    let want = Duration::from_millis(500);
    store.inject_failure(FailSpec::LatencyOnly(want)).await;

    // `tokio::time::Instant` tracks the paused virtual clock so
    // the assertion sees the `sleep` jump even when real time
    // hasn't moved.
    let start = tokio::time::Instant::now();
    store
        .put(&path, PutPayload::from_static(b"z"))
        .await
        .unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed >= want,
        "expected at least {want:?} elapsed, got {elapsed:?}"
    );
}

#[tokio::test]
async fn conditional_create_rejects_duplicate_content() {
    // The wrapper delegates to `InMemory`, so conditional PUT
    // semantics come for free; this check guards against
    // accidentally routing around the backend.
    let store = MockStore::new();
    let path = Path::from("blobs/cas");
    let opts = PutOptions::from(PutMode::Create);

    store
        .put_opts(&path, PutPayload::from_static(b"first"), opts.clone())
        .await
        .unwrap();

    let err = store
        .put_opts(&path, PutPayload::from_static(b"second"), opts)
        .await
        .expect_err("second Create on same path must fail");
    assert!(
        matches!(err, object_store::Error::AlreadyExists { .. }),
        "expected AlreadyExists, got {err:?}"
    );
}

#[tokio::test]
async fn range_get_returns_slice() {
    let store = MockStore::new();
    let path = Path::from("blobs/range");
    store
        .put(&path, PutPayload::from_static(b"0123456789"))
        .await
        .unwrap();

    let slice = store.get_range(&path, 2..7).await.unwrap();
    assert_eq!(slice.as_ref(), b"23456");
}

#[tokio::test]
async fn head_returns_size_for_existing_object() {
    let store = MockStore::new();
    let path = Path::from("blobs/head");
    let body: &[u8] = b"metadata please";
    store
        .put(&path, PutPayload::from_iter([Bytes::copy_from_slice(body)]))
        .await
        .unwrap();

    let meta = store.head(&path).await.unwrap();
    assert_eq!(meta.location, path);
    assert_eq!(meta.size, body.len() as u64);
}

#[tokio::test]
async fn clear_failures_drops_the_queue() {
    let store = MockStore::new();
    store.inject_failure(FailSpec::Generic).await;
    store.inject_failure(FailSpec::NotFound).await;
    store.clear_failures().await;

    let path = Path::from("blobs/cleared");
    store
        .put(&path, PutPayload::from_static(b"ok"))
        .await
        .unwrap();
}
