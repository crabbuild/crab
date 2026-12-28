use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use object_store::ObjectStoreExt;

#[tokio::test]
async fn replay_skips_only_the_verified_winners_read() {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let provider = Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(provider.clone()).with_read_request_observer(Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    let layout = StoreLayout::new(store, "repo".into());
    let rejection = || Err(CatalogError::BadRequest("refused".into()));
    let candidate = save_artifact(&layout, rejection()).await.unwrap();
    let hash = candidate.hash.clone();
    let verified = reads.load(Ordering::Relaxed);
    assert!(matches!(
        load_artifact(&layout, &hash, Some(candidate))
            .await
            .unwrap(),
        Artifact::Rejected(CatalogError::BadRequest(_))
    ));
    assert_eq!(reads.load(Ordering::Relaxed), verified);

    let loser = save_artifact(&layout, Err(CatalogError::Forbidden("different".into())))
        .await
        .unwrap();
    let before = reads.load(Ordering::Relaxed);
    assert!(matches!(
        load_artifact(&layout, &hash, Some(loser)).await.unwrap(),
        Artifact::Rejected(CatalogError::BadRequest(_))
    ));
    assert_eq!(reads.load(Ordering::Relaxed), before + 1);

    provider
        .put(
            &layout.table_replay_path(&hash),
            Bytes::from_static(b"corrupt").into(),
        )
        .await
        .unwrap();
    assert!(save_artifact(&layout, rejection()).await.is_err());
    assert!(load_artifact(&layout, &hash, None).await.is_err());
}

#[test]
fn losing_access_after_publication_never_reports_a_definite_rejection() {
    for denial in [
        CatalogError::Forbidden("archived".into()),
        CatalogError::NotFound("moved".into()),
    ] {
        assert!(matches!(
            checked_result(true, Ok(Outcome::Done), Err(denial)),
            Err(CatalogError::StateUnknown(_))
        ));
    }
    for (publishing, result) in [
        (false, Ok(Outcome::Done)),
        (true, Err(CatalogError::CommitFailed("stale".into()))),
    ] {
        assert!(matches!(
            checked_result(
                publishing,
                result,
                Err(CatalogError::Forbidden("archived".into()))
            ),
            Err(CatalogError::Forbidden(_))
        ));
    }
}
