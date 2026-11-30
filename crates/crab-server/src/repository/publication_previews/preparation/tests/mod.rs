use super::*;
use object_store::{ObjectStoreExt, memory::InMemory};
use std::sync::Arc;

struct Fixture {
    store: Store,
    layout: StoreLayout<Store>,
    repository: Uuid,
    cancel: CancellationToken,
}

impl Fixture {
    fn new() -> Self {
        let target = *blake3::hash(Uuid::now_v7().as_bytes()).as_bytes();
        let repository = Uuid::now_v7();
        let store = Store::new(Arc::new(InMemory::new())).with_target_identity(target);
        let layout = StoreLayout::new(store.clone(), format!("publication-tests/{repository}"));
        Self {
            store,
            layout,
            repository,
            cancel: CancellationToken::new(),
        }
    }

    fn request(&self, expected_revision: u64, action: Action) -> Certify {
        Certify {
            source: source(&self.store, &self.layout, self.repository).unwrap(),
            expected_revision,
            action,
            operator: Operator {
                authority: ActorAuthority::Local,
                reason: "Certify the drained publication fixture".into(),
            },
            writers_drained: true,
        }
    }

    async fn advance(&self, request: Certify) -> Result<Certificate> {
        certify(
            &self.store,
            &self.layout,
            self.repository,
            request,
            &self.cancel,
        )
        .await
    }

    async fn complete(&self) -> Certificate {
        let first = self
            .advance(self.request(0, Action::Advance))
            .await
            .unwrap();
        self.advance(self.request(first.revision, Action::Advance))
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn empty_namespace_requires_both_complete_passes_before_readiness() {
    let f = Fixture::new();
    assert!(
        status(&f.store, &f.layout, f.repository)
            .await
            .unwrap()
            .is_none()
    );
    let page = inspect(&f.store, &f.layout, f.repository, None, &f.cancel)
        .await
        .unwrap();
    assert!(page.entries.is_empty() && page.next.is_none());
    assert!(
        status(&f.store, &f.layout, f.repository)
            .await
            .unwrap()
            .is_none()
    );
    let first = f.advance(f.request(0, Action::Advance)).await.unwrap();
    assert!(matches!(first.phase, Phase::Verifying { records: 0, .. }));
    assert!(
        require_ready(&f.store, &f.layout, f.repository)
            .await
            .is_err()
    );
    let complete = f
        .advance(f.request(first.revision, Action::Advance))
        .await
        .unwrap();
    assert!(matches!(complete.phase, Phase::Complete { records: 0, .. }));
    assert_eq!(
        require_ready(&f.store, &f.layout, f.repository)
            .await
            .unwrap(),
        page.source
    );
}

#[tokio::test]
async fn checkpoint_retry_returns_only_the_exact_latest_intent_without_rewriting_it() {
    let f = Fixture::new();
    let input = f.request(0, Action::Advance);
    let first = f.advance(input.clone()).await.unwrap();
    let persisted = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
    assert_eq!(f.advance(input.clone()).await.unwrap(), first);
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        persisted
    );
    let mut other_action = input.clone();
    other_action.action = Action::Restart;
    let mut other_operator = input.clone();
    other_operator.operator.authority = ActorAuthority::Account {
        account: Uuid::now_v7(),
    };
    let mut other_reason = input.clone();
    other_reason.operator.reason = "A different reviewed operation".into();
    for changed in [other_action, other_operator, other_reason] {
        assert!(matches!(f.advance(changed).await, Err(Error::Changed)));
    }
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        persisted
    );
    let complete = f
        .advance(f.request(first.revision, Action::Advance))
        .await
        .unwrap();
    assert!(matches!(complete.phase, Phase::Complete { .. }));
    assert!(matches!(f.advance(input).await, Err(Error::Changed)));
}

#[tokio::test]
async fn certificates_cannot_cross_transport_repository_or_prefix_sources() {
    let f = Fixture::new();
    let mut mismatched = f.request(0, Action::Advance);
    mismatched.source = [9; 32];
    assert!(matches!(f.advance(mismatched).await, Err(Error::Changed)));
    assert!(
        status(&f.store, &f.layout, f.repository)
            .await
            .unwrap()
            .is_none()
    );
    f.complete().await;
    let original = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
    let other_transport = f.store.clone().with_target_identity([8; 32]);
    assert!(matches!(
        status(&other_transport, &f.layout, f.repository).await,
        Err(Error::Changed)
    ));
    assert!(matches!(
        status(&f.store, &f.layout, Uuid::now_v7()).await,
        Err(Error::Changed)
    ));
    let other_layout = StoreLayout::new(f.store.clone(), "another/repository".into());
    f.store
        .create_strict(&path(&other_layout), original.0.clone())
        .await
        .unwrap();
    assert!(matches!(
        status(&f.store, &other_layout, f.repository).await,
        Err(Error::Changed)
    ));
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        original
    );
}

#[tokio::test]
async fn restart_closes_readiness_before_a_failing_inventory_probe() {
    let f = Fixture::new();
    let complete = f.complete().await;
    let restart = f.request(complete.revision, Action::Restart);
    let closed = f.advance(restart.clone()).await.unwrap();
    assert_eq!(f.advance(restart).await.unwrap(), closed);
    assert!(matches!(
        closed.phase,
        Phase::Capturing {
            after: None,
            records: 0,
            ..
        }
    ));
    assert!(
        require_ready(&f.store, &f.layout, f.repository)
            .await
            .is_err()
    );
    let checkpoint = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
    let malformed_path = f.layout.capsule_plan_intent_path(&"a".repeat(64));
    let malformed = Bytes::from_static(b"{invalid");
    f.store
        .create_strict(&malformed_path, malformed.clone())
        .await
        .unwrap();
    assert!(
        f.advance(f.request(closed.revision, Action::Advance))
            .await
            .is_err()
    );
    assert!(
        require_ready(&f.store, &f.layout, f.repository)
            .await
            .is_err()
    );
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        checkpoint
    );
    assert_eq!(
        f.store.get_with_etag(&malformed_path).await.unwrap().0,
        malformed
    );
}

#[tokio::test]
async fn malformed_certificates_refuse_readiness_without_repairing_source_bytes() {
    let f = Fixture::new();
    let complete = f.complete().await;
    let mut invalid = Vec::new();
    let mut value = complete.clone();
    value.format = 1;
    invalid.push(value);
    let mut value = complete.clone();
    value.revision = 0;
    invalid.push(value);
    let mut value = complete.clone();
    value.revision = MAX_REVISION + 1;
    invalid.push(value);
    let mut value = complete.clone();
    value.intent = [0; 32];
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Complete {
        digest: [9; 32],
        records: 0,
    };
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Capturing {
        after: Some("invalid cursor".into()),
        digest: [9; 32],
        records: BATCH as u64,
    };
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Verifying {
        after: Some("a".repeat(64)),
        digest: [9; 32],
        records: BATCH as u64,
        captured: [9; 32],
        captured_records: BATCH as u64,
    };
    invalid.push(value);
    for value in invalid {
        let bytes = Bytes::from(serde_json::to_vec(&value).unwrap());
        f.store
            .inner()
            .put(&path(&f.layout), bytes.into())
            .await
            .unwrap();
        let original = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
        assert!(status(&f.store, &f.layout, f.repository).await.is_err());
        assert!(
            require_ready(&f.store, &f.layout, f.repository)
                .await
                .is_err()
        );
        assert_eq!(
            f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
            original
        );
    }
    let mut missing_intent = serde_json::to_value(complete).unwrap();
    missing_intent.as_object_mut().unwrap().remove("intent");
    f.store
        .inner()
        .put(
            &path(&f.layout),
            Bytes::from(serde_json::to_vec(&missing_intent).unwrap()).into(),
        )
        .await
        .unwrap();
    let original = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
    assert!(status(&f.store, &f.layout, f.repository).await.is_err());
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        original
    );
}

mod outcomes;

#[test]
fn certificate_count_extremes_fail_closed_without_integer_overflow() {
    let f = Fixture::new();
    let source = source(&f.store, &f.layout, f.repository).unwrap();
    let phases = [
        Phase::Capturing {
            after: Some("a".repeat(64)),
            digest: [1; 32],
            records: u64::MAX - 7,
        },
        Phase::Verifying {
            after: Some("a".repeat(64)),
            digest: [1; 32],
            records: u64::MAX - 7,
            captured: [1; 32],
            captured_records: u64::MAX,
        },
        Phase::Complete {
            digest: [1; 32],
            records: u64::MAX,
        },
    ];
    for phase in phases {
        let certificate = Certificate {
            format: 2,
            source,
            revision: MAX_REVISION,
            intent: [0; 32],
            operator: f.request(0, Action::Advance).operator,
            phase,
        };
        assert!(validate(&certificate, source).is_err());
    }
}

#[tokio::test]
async fn superseded_checkpoints_preserve_exact_bytes_and_prior_operator_attribution() {
    let f = Fixture::new();
    let complete = f.complete().await;
    let original = f.store.get_with_etag(&path(&f.layout)).await.unwrap().0;
    let mut restart = f.request(complete.revision, Action::Restart);
    restart.operator = Operator {
        authority: ActorAuthority::Account {
            account: Uuid::now_v7(),
        },
        reason: "Resume preparation under a replacement operator".into(),
    };
    let new_operator = restart.operator.clone();
    let next = f.advance(restart.clone()).await.unwrap();
    let archived_path = checkpoint_path(&f.layout, complete.revision);
    let archived = f.store.get_with_etag(&archived_path).await.unwrap();
    assert_eq!(archived.0, original);
    let previous: Certificate = serde_json::from_slice(&archived.0).unwrap();
    assert_eq!(previous, complete);
    assert_eq!(next.operator, new_operator);
    assert_eq!(f.advance(restart).await.unwrap(), next);
    assert_eq!(
        f.store.get_with_etag(&archived_path).await.unwrap(),
        archived
    );
}

#[tokio::test]
async fn conflicting_checkpoint_archive_prevents_discarding_current_acknowledged_state() {
    let f = Fixture::new();
    let complete = f.complete().await;
    let original = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
    let archive = checkpoint_path(&f.layout, complete.revision);
    f.store
        .create_strict(&archive, Bytes::from_static(b"conflicting evidence"))
        .await
        .unwrap();
    assert!(matches!(
        f.advance(f.request(complete.revision, Action::Restart))
            .await,
        Err(Error::Storage(StorageError::StateConflict { .. }))
    ));
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        original
    );
    assert_eq!(
        f.store.get_with_etag(&archive).await.unwrap().0,
        Bytes::from_static(b"conflicting evidence")
    );
}

#[tokio::test]
async fn unpublished_initialization_resumes_only_its_own_incomplete_checkpoint() {
    let f = Fixture::new();
    let mut first = f.request(0, Action::Advance);
    first.operator.reason = INITIALIZER_REASON.into();
    let captured = f.advance(first).await.unwrap();
    let captured_bytes = f.store.get_with_etag(&path(&f.layout)).await.unwrap().0;
    initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
        .await
        .unwrap();
    let complete = status(&f.store, &f.layout, f.repository)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(complete.phase, Phase::Complete { records: 0, .. }));
    assert_eq!(complete.revision, captured.revision + 1);
    assert_eq!(
        f.store
            .get_with_etag(&checkpoint_path(&f.layout, captured.revision))
            .await
            .unwrap()
            .0,
        captured_bytes
    );
    let before = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
    initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
        .await
        .unwrap();
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        before
    );

    let manual = Fixture::new();
    manual
        .advance(manual.request(0, Action::Advance))
        .await
        .unwrap();
    let before = manual
        .store
        .get_with_etag(&path(&manual.layout))
        .await
        .unwrap();
    assert!(matches!(
        initialize_unpublished(
            &manual.store,
            &manual.layout,
            manual.repository,
            &manual.cancel
        )
        .await,
        Err(Error::Changed)
    ));
    assert_eq!(
        manual
            .store
            .get_with_etag(&path(&manual.layout))
            .await
            .unwrap(),
        before
    );
    let revision = status(&manual.store, &manual.layout, manual.repository)
        .await
        .unwrap()
        .unwrap()
        .revision;
    manual
        .advance(manual.request(revision, Action::Advance))
        .await
        .unwrap();
    let before = manual
        .store
        .get_with_etag(&path(&manual.layout))
        .await
        .unwrap();
    initialize_unpublished(
        &manual.store,
        &manual.layout,
        manual.repository,
        &manual.cancel,
    )
    .await
    .unwrap();
    assert_eq!(
        manual
            .store
            .get_with_etag(&path(&manual.layout))
            .await
            .unwrap(),
        before
    );
}

#[tokio::test]
async fn unpublished_initialization_cancellation_never_synthesizes_readiness() {
    let f = Fixture::new();
    f.cancel.cancel();
    assert!(
        initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
            .await
            .is_err()
    );
    assert!(
        status(&f.store, &f.layout, f.repository)
            .await
            .unwrap()
            .is_none()
    );
}
