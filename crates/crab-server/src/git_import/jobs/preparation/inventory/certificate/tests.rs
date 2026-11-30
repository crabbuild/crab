use super::*;
use crate::git_import::identity_preparation::{Origin, inspect, legacy_path, tests};
use std::sync::Arc;

const SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn input(revision: u64) -> Advance {
    Advance {
        expected_source: SOURCE.into(),
        expected_revision: revision,
        actor: Uuid::from_bytes([2; 16]),
        reason: "Certify the drained import source".into(),
        writers_drained: true,
    }
}

async fn fixture(count: u8, prepared: bool) -> StorageRoot {
    let root = StorageRoot::memory(
        crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
        "certificate-root",
    );
    let origin = Origin::Organization {
        organization: Uuid::from_bytes([8; 16]),
    };
    let jobs: Vec<_> = (1..=count).map(|id| Uuid::from_bytes([id; 16])).collect();
    for job in &jobs {
        let mut body = tests::legacy();
        body["status"]["id"] = serde_json::json!(job);
        root.store
            .create_strict_with_etag(
                &legacy_path(&root, &origin, *job),
                Bytes::from(serde_json::to_vec(&body).unwrap()),
            )
            .await
            .unwrap();
    }
    if prepared {
        for chunk in jobs.chunks(8) {
            inspect(
                &root,
                super::super::super::Query {
                    origin: origin.clone(),
                    jobs: chunk.to_vec(),
                },
                SOURCE,
                None,
            )
            .await
            .unwrap()
            .prepare(
                &root,
                input(0).actor,
                "Prepare drained source jobs".into(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        }
    }
    root
}

#[tokio::test]
async fn two_complete_passes_are_required_and_lost_replies_do_not_skip_pages() {
    let root = fixture(19, true).await;
    let cancel = CancellationToken::new();
    let mut current = advance(&root, SOURCE, input(0), &cancel).await.unwrap();
    assert!(matches!(current.phase, Phase::Capturing { ref pass, .. } if pass.entries == 8));
    let repeated = advance(&root, SOURCE, input(0), &cancel).await.unwrap();
    assert_eq!(repeated, current);
    for revision in 1..6 {
        assert!(!current.complete());
        assert_eq!(status(&root).await.unwrap(), Some(current));
        current = advance(&root, SOURCE, input(revision), &cancel)
            .await
            .unwrap();
    }
    assert!(current.complete());
    assert_eq!(current.inventory_count, 19);
    assert_eq!(current.revision, 6);
    let replay = advance(&root, SOURCE, input(5), &cancel).await.unwrap();
    assert_eq!(replay, current);
}

#[tokio::test]
async fn unprepared_sources_do_not_create_a_partial_certificate() {
    let root = fixture(1, false).await;
    assert!(matches!(
        advance(&root, SOURCE, input(0), &CancellationToken::new()).await,
        Err(Error::Invalid(_))
    ));
    assert!(status(&root).await.unwrap().is_none());
}

#[tokio::test]
async fn a_late_source_key_keeps_the_previous_checkpoint_incomplete() {
    let root = fixture(19, true).await;
    let cancel = CancellationToken::new();
    let first = advance(&root, SOURCE, input(0), &cancel).await.unwrap();
    let origin = Origin::Organization {
        organization: Uuid::from_bytes([8; 16]),
    };
    let job = Uuid::from_bytes([20; 16]);
    let mut body = tests::legacy();
    body["status"]["id"] = serde_json::json!(job);
    root.store
        .create_strict_with_etag(
            &legacy_path(&root, &origin, job),
            Bytes::from(serde_json::to_vec(&body).unwrap()),
        )
        .await
        .unwrap();
    assert!(matches!(
        advance(&root, SOURCE, input(1), &cancel).await,
        Err(Error::Conflict)
    ));
    assert_eq!(status(&root).await.unwrap(), Some(first));
}

#[tokio::test]
async fn cancellation_and_missing_drain_confirmation_do_not_advance_inventory() {
    let root = fixture(0, true).await;
    let cancel = CancellationToken::new();
    let mut request = input(0);
    request.writers_drained = false;
    assert!(matches!(
        advance(&root, SOURCE, request, &cancel).await,
        Err(Error::Invalid(_))
    ));
    cancel.cancel();
    assert!(matches!(
        advance(&root, SOURCE, input(0), &cancel).await,
        Err(Error::Cancelled)
    ));
    assert!(status(&root).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_identical_steps_recover_one_durable_checkpoint() {
    let root = fixture(1, true).await;
    let cancel = CancellationToken::new();
    let (first, second) = tokio::join!(
        advance(&root, SOURCE, input(0), &cancel),
        advance(&root, SOURCE, input(0), &cancel),
    );
    let first = first.unwrap();
    assert_eq!(second.unwrap(), first);
    assert_eq!(first.revision, 1);
    assert!(!first.complete());
    let complete = advance(&root, SOURCE, input(1), &cancel).await.unwrap();
    assert!(complete.complete());
    for changed in [
        Advance {
            actor: Uuid::now_v7(),
            ..input(1)
        },
        Advance {
            reason: "A different operation".into(),
            ..input(1)
        },
        Advance {
            expected_source: "b".repeat(64),
            ..input(1)
        },
    ] {
        assert!(matches!(
            advance(&root, SOURCE, changed, &cancel).await,
            Err(Error::Conflict)
        ));
    }
    assert_eq!(status(&root).await.unwrap(), Some(complete));
}

#[tokio::test]
async fn admission_requires_full_certification_for_retained_sources_and_fails_closed_on_corruption()
{
    let empty = fixture(0, false).await;
    let cancel = CancellationToken::new();
    assert!(admitted(&empty, SOURCE, &cancel).await.unwrap());
    assert!(status(&empty).await.unwrap().is_none());
    let root = fixture(1, true).await;
    assert!(!admitted(&root, SOURCE, &cancel).await.unwrap());
    advance(&root, SOURCE, input(0), &cancel).await.unwrap();
    assert!(!admitted(&root, SOURCE, &cancel).await.unwrap());
    advance(&root, SOURCE, input(1), &cancel).await.unwrap();
    assert!(admitted(&root, SOURCE, &cancel).await.unwrap());
    assert!(!admitted(&root, &"b".repeat(64), &cancel).await.unwrap());
    root.store
        .put_overwrite(&root.path(KEY), Bytes::from_static(b"{}"))
        .await
        .unwrap();
    assert!(admitted(&root, SOURCE, &cancel).await.is_err());
}

#[test]
fn verification_refuses_a_same_count_inventory_with_a_different_binding() {
    let mut entry = Entry::parse(&format!("{}/{}.json", "a".repeat(64), tests::JOB)).unwrap();
    entry.source_digest = Some("a".repeat(64));
    entry.preparation = Coverage::Prepared {
        frame: "c".repeat(64),
        destination: Uuid::from_bytes([7; 16]),
    };
    let mut captured = Summary::new(SOURCE);
    captured.absorb(std::slice::from_ref(&entry)).unwrap();
    let mut certificate = Certificate {
        schema_version: 1,
        source: SOURCE.into(),
        actor: input(0).actor,
        reason: input(0).reason,
        occurred_at_ms: 1,
        revision: 1,
        inventory_count: 1,
        phase: Phase::Verifying {
            after: None,
            pass: Summary::new(SOURCE),
            captured,
        },
    };
    entry.source_digest = Some("b".repeat(64));
    assert!(matches!(
        certificate.advance(Page {
            scanned: 1,
            entries: vec![entry],
            next: None
        }),
        Err(Error::Conflict)
    ));
}
