use std::{future::ready, sync::Arc};

use crab_storage::Store;
use uuid::Uuid;

use super::*;
use crate::storage_root::StorageRoot;

#[tokio::test]
async fn replicas_share_quota_and_deduplicated_retries_keep_their_charge() {
    let root = StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "hub-quota",
    );
    let repository = Uuid::now_v7();
    let first = Staging::for_repository(&root, repository);
    let second = Staging::for_repository(&root, repository);
    let other = Staging::for_repository(&root, Uuid::now_v7());
    let cancel = CancellationToken::new();
    let bytes = Bytes::from_static(b"data");
    let one = vec![(first.path("xorbs", "one"), bytes.clone())];
    let two = vec![(second.path("xorbs", "two"), bytes.clone())];
    let (left, right) = tokio::join!(
        first.put_with_limit(one.clone(), &cancel, 4, 2, ready(Ok(()))),
        second.put_with_limit(two.clone(), &cancel, 4, 2, ready(Ok(()))),
    );
    let (winner, rejected) = if left.is_ok() {
        (one, right.unwrap_err())
    } else {
        assert!(right.unwrap());
        (two, left.unwrap_err())
    };
    assert_eq!(rejected.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        !second
            .put_with_limit(winner, &cancel, 4, 2, ready(Ok(())))
            .await
            .unwrap()
    );
    let (usage, _) = second.usage().await.unwrap().unwrap();
    assert_eq!(
        usage,
        Usage {
            bytes: 4,
            objects: 1,
            reconcile_after: None
        }
    );
    assert!(
        other
            .put_with_limit(
                vec![(other.path("xorbs", "one"), bytes)],
                &cancel,
                4,
                2,
                ready(Ok(())),
            )
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn existing_objects_and_empty_indexes_count_against_the_quota() {
    let root = StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "hub-quota",
    );
    let staging = Staging::for_repository(&root, Uuid::now_v7());
    let cancel = CancellationToken::new();
    staging
        .store
        .put(
            &staging.path("xorbs", "existing"),
            Bytes::from_static(b"data"),
        )
        .await
        .unwrap();
    let files = vec![
        (staging.path("files", "a/shard"), Bytes::new()),
        (staging.path("files", "b/shard"), Bytes::new()),
    ];
    let error = staging
        .put_with_limit(files.clone(), &cancel, 4, 2, ready(Ok(())))
        .await
        .unwrap_err();
    assert_eq!(error.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(staging.usage().await.unwrap().is_none());
    assert!(
        staging
            .put_with_limit(files, &cancel, 4, 3, ready(Ok(())))
            .await
            .unwrap()
    );
    let (usage, _) = staging.usage().await.unwrap().unwrap();
    assert_eq!(
        usage,
        Usage {
            bytes: 4,
            objects: 3,
            reconcile_after: None
        }
    );
}
