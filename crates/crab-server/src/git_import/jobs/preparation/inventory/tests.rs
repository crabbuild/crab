use super::*;
use crate::git_import::identity_preparation::{Origin, legacy_path, tests};
use bytes::Bytes;
use futures_util::stream;
use std::sync::Arc;

const SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn fixture() -> (StorageRoot, Vec<object_store::ObjectMeta>) {
    let root = StorageRoot::memory(
        crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
        "authority-root",
    );
    let origin = Origin::Organization {
        organization: Uuid::from_bytes([8; 16]),
    };
    for id in 1..=19 {
        let job = Uuid::from_bytes([id; 16]);
        let mut value = tests::legacy();
        value["status"]["id"] = serde_json::json!(job);
        root.store
            .create_strict_with_etag(
                &legacy_path(&root, &origin, job),
                Bytes::from(serde_json::to_vec(&value).unwrap()),
            )
            .await
            .unwrap();
    }
    let entries = root
        .store
        .list_prefix(&root.path(".crab/http-server/v1/git-imports"))
        .await
        .unwrap();
    (root, entries)
}

#[tokio::test]
async fn complete_pages_are_independent_of_provider_listing_order() {
    let (root, mut metadata) = fixture().await;
    metadata.sort_by(|a, b| b.location.cmp(&a.location));
    let prefix = root.path(".crab/http-server/v1/git-imports");
    let cancel = CancellationToken::new();
    let mut after = None;
    let mut jobs = Vec::new();
    loop {
        let result = page(
            Box::pin(stream::iter(metadata.clone().into_iter().map(Ok))),
            &prefix,
            Query { after },
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(result.scanned, 19);
        assert!(result.entries.len() <= PAGE_SIZE);
        jobs.extend(result.entries.into_iter().map(|entry| entry.job));
        after = result.next;
        if after.is_none() {
            break;
        }
    }
    let expected: Vec<_> = (1..=19).map(|id| Uuid::from_bytes([id; 16])).collect();
    assert_eq!(jobs, expected);
    let live = scan(&root, SOURCE, Query::default(), &cancel)
        .await
        .unwrap();
    assert_eq!(live.entries[0].job, expected[0]);
}

#[tokio::test]
async fn a_late_listing_error_refuses_an_otherwise_full_page() {
    let (root, metadata) = fixture().await;
    let mut results: Vec<_> = metadata.into_iter().map(Ok).collect();
    results.push(Err(crab_storage::StorageError::NotFound {
        path: "listing interrupted".into(),
    }));
    let result = page(
        Box::pin(stream::iter(results)),
        &root.path(".crab/http-server/v1/git-imports"),
        Query::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(result, Err(Error::Storage(_))));
}

#[tokio::test]
async fn cancelled_inventory_does_not_return_a_partial_or_empty_success() {
    let (root, _) = fixture().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        scan(&root, SOURCE, Query::default(), &cancel).await,
        Err(Error::Cancelled)
    ));
}

#[test]
fn opaque_scopes_are_reported_without_guessing_an_account() {
    let hash = "a".repeat(64);
    let entry = Entry::parse(&format!("{hash}/{}.json", tests::JOB)).unwrap();
    assert!(matches!(entry.scope, Scope::AccountHash { hash: actual } if actual == hash));
    for key in [
        "../outside.json".into(),
        format!("organizations/{}/{}.json", Uuid::nil(), tests::JOB),
        format!("{hash}/{}.json", Uuid::nil()),
        format!("{hash}/extra/{}.json", tests::JOB),
        format!("{hash}/{}.json", tests::JOB.simple()),
    ] {
        assert!(Entry::parse(&key).is_err(), "{key}");
    }
}

async fn prepared() -> (StorageRoot, super::super::Jobs, String, Uuid) {
    let (root, _) = fixture().await;
    let organization = Uuid::from_bytes([8; 16]);
    let job = Uuid::from_bytes([1; 16]);
    let frame = super::super::inspect(
        &root,
        super::super::Query {
            origin: Origin::Organization { organization },
            jobs: vec![job],
        },
        SOURCE,
        None,
    )
    .await
    .unwrap();
    let digest = frame.digest.clone();
    let destination = frame.entries[0].destination;
    frame
        .prepare(
            &root,
            Uuid::from_bytes([2; 16]),
            "Preserve import coverage".into(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let jobs = super::super::Jobs::for_organization(&root, organization);
    (root, jobs, digest, destination)
}

#[tokio::test]
async fn coverage_accepts_a_completed_copy_after_its_worker_advances() {
    let (root, jobs, digest, destination) = prepared().await;
    let job = Uuid::from_bytes([1; 16]);
    let (mut document, etag) = jobs.document(job).await.unwrap().unwrap();
    document.status.message = "Worker advanced after preparation".into();
    root.store
        .update(
            &jobs.path(job),
            Bytes::from(serde_json::to_vec(&document).unwrap()),
            etag,
        )
        .await
        .unwrap();
    let result = scan(&root, SOURCE, Query::default(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&result.entries[0].preparation, Coverage::Prepared { frame, destination: actual } if frame == &digest && *actual == destination)
    );
}

#[tokio::test]
async fn coverage_refuses_a_source_changed_after_preparation() {
    let (root, _, digest, _) = prepared().await;
    let origin = Origin::Organization {
        organization: Uuid::from_bytes([8; 16]),
    };
    let job = Uuid::from_bytes([1; 16]);
    let mut value = tests::legacy();
    value["status"]["id"] = serde_json::json!(job);
    value["description"] = "Changed after preparation".into();
    root.store
        .put_overwrite(
            &legacy_path(&root, &origin, job),
            Bytes::from(serde_json::to_vec(&value).unwrap()),
        )
        .await
        .unwrap();
    let result = scan(&root, SOURCE, Query::default(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&result.entries[0].preparation, Coverage::SourceChanged { frame } if frame == &digest)
    );
}

#[tokio::test]
async fn coverage_refuses_a_different_configured_registration() {
    let (root, _, digest, _) = prepared().await;
    let other = "b".repeat(64);
    let result = scan(&root, &other, Query::default(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&result.entries[0].preparation, Coverage::SourceMismatch { frame } if frame == &digest)
    );
}

#[tokio::test]
async fn coverage_refuses_a_completed_receipt_with_a_missing_target() {
    let (root, jobs, digest, _) = prepared().await;
    root.store
        .delete(&jobs.path(Uuid::from_bytes([1; 16])))
        .await
        .unwrap();
    let result = scan(&root, SOURCE, Query::default(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&result.entries[0].preparation, Coverage::TargetMissing { frame } if frame == &digest)
    );
}

#[tokio::test]
async fn an_interrupted_competing_frame_cannot_hide_a_completed_copy() {
    let (root, _, digest, _) = prepared().await;
    let frame = super::super::inspect(
        &root,
        super::super::Query {
            origin: Origin::Organization {
                organization: Uuid::from_bytes([8; 16]),
            },
            jobs: vec![Uuid::from_bytes([1; 16]), Uuid::from_bytes([2; 16])],
        },
        SOURCE,
        None,
    )
    .await
    .unwrap();
    let pending_digest = frame.digest.clone();
    let intent = super::super::Intent {
        receipt: super::super::Receipt {
            schema_version: 1,
            digest: frame.digest,
            source: SOURCE.into(),
            query: frame.query,
            actor: Uuid::from_bytes([2; 16]),
            reason: "Interrupted competing preparation".into(),
            occurred_at_ms: 1,
            entries: frame.entries,
            complete: false,
        },
        target: frame.target.unwrap(),
        targets: frame.targets,
    };
    root.store
        .create_strict_with_etag(
            &super::super::receipt_path(&root, &pending_digest).unwrap(),
            Bytes::from(serde_json::to_vec(&intent).unwrap()),
        )
        .await
        .unwrap();
    let result = scan(&root, SOURCE, Query::default(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&result.entries[0].preparation, Coverage::Prepared { frame, .. } if frame == &digest)
    );
    assert!(
        matches!(&result.entries[1].preparation, Coverage::Pending { frame } if frame == &pending_digest)
    );
}

#[tokio::test]
async fn competing_completed_account_copies_cannot_choose_an_inventory_winner() {
    let (root, _) = fixture().await;
    let origin = Origin::Account {
        identity: super::super::IdentityKey {
            issuer: "https://legacy.example".into(),
            subject: "alice-id".into(),
        },
    };
    let (query, _, _) = tests::seed(&root, origin).await;
    for id in [1, 2] {
        super::super::inspect(
            &root,
            query.clone(),
            SOURCE,
            Some(Uuid::from_bytes([id; 16])),
        )
        .await
        .unwrap()
        .prepare(
            &root,
            Uuid::from_bytes([2; 16]),
            "Conflicting retained authority".into(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    }
    assert!(matches!(
        scan(&root, SOURCE, Query::default(), &CancellationToken::new()).await,
        Err(Error::Conflict)
    ));
}
