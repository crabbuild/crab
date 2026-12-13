use bytes::Bytes;
use crab_coordination::read_retention::load_read_retention_root;
use object_store::memory::InMemory;

use super::*;

#[tokio::test]
async fn issuer_retention_transitions_only_the_confirmed_view_claim() {
    let source_repo = "org/repo";
    let store = Store::new(Arc::new(InMemory::new())).with_target_identity([1; 32]);
    let source = StoreLayout::new(store.clone(), source_repo.to_owned());
    crab_write::capsule_protocol::initialize(&source, &"a".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let captured = capture_source_view(&source).await.unwrap();
    let digest = captured.state_digest();
    let request = |operation| ViewRetentionRequest {
        repo_url: "crab://bucket/org/repo".into(),
        provider: "aws".into(),
        scope_hash: "a".repeat(64),
        source_generation: captured.root().root().generation(),
        source_digest: digest.clone(),
        reader: "c".repeat(64),
        target: "01".repeat(32),
        operation,
    };
    let acquire = request(Operation::Acquire);
    let prefix = view_prefix(
        source_repo,
        &acquire.scope_hash,
        acquire.source_generation,
        &acquire.source_digest,
    );
    let layout = view_store_layout(&store, &prefix);
    let claim =
        layout.read_retention_claim_path(&owner_for_target(&store, &acquire.reader).unwrap());
    crab_write::capsule_protocol::initialize(&layout, &"d".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    assert!(
        retain_with_store(request(Operation::Acquire), source_repo, &store)
            .await
            .is_err()
    );
    let ready = serde_json::json!({"schema_version": 1, "source_digest": acquire.source_digest});
    store
        .create_strict(
            &layout.repo_path("v2/view-ready.json"),
            Bytes::from(ready.to_string()),
        )
        .await
        .unwrap();

    let mut stale = request(Operation::Acquire);
    stale.source_generation += 1;
    assert!(matches!(
        retain_with_store(stale, source_repo, &store).await,
        Err(AuthServerError::CasConflict { .. })
    ));

    let ViewRetentionResponse::Acquired {
        repo_prefix,
        remaining_ms,
        revision,
        ..
    } = retain_with_store(acquire, source_repo, &store)
        .await
        .unwrap()
    else {
        panic!("expected acquired claim")
    };
    assert_eq!(repo_prefix, prefix);
    assert!((1..=150_000).contains(&remaining_ms));
    let mut wrong_view = request(Operation::Renew {
        revision: revision.clone(),
    });
    wrong_view.source_generation += 1;
    assert!(
        retain_with_store(wrong_view, source_repo, &store)
            .await
            .is_err()
    );
    let changed_store = store.clone().with_target_identity([2; 32]);
    assert!(matches!(
        retain_with_store(request(Operation::Acquire), source_repo, &changed_store).await,
        Err(AuthServerError::AuthFailed { .. })
    ));
    let wrong_target = request(Operation::Renew {
        revision: revision.clone(),
    });
    assert!(
        retain_with_store(wrong_target, source_repo, &changed_store)
            .await
            .is_err()
    );
    let ViewRetentionResponse::Renewed {
        revision: renewed, ..
    } = retain_with_store(
        request(Operation::Renew {
            revision: revision.clone(),
        }),
        source_repo,
        &store,
    )
    .await
    .unwrap()
    else {
        panic!("expected renewed claim")
    };
    assert!(
        retain_with_store(
            request(Operation::Release { revision }),
            source_repo,
            &store
        )
        .await
        .is_err()
    );
    assert!(
        load_read_retention_root(store.inner(), &claim)
            .await
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        retain_with_store(
            request(Operation::Release { revision: renewed }),
            source_repo,
            &store
        )
        .await
        .unwrap(),
        ViewRetentionResponse::Released
    ));
    assert!(
        load_read_retention_root(store.inner(), &claim)
            .await
            .unwrap()
            .is_none()
    );
}
