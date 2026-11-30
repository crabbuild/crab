use super::*;
use crate::{
    catalog::{CatalogDocument, MembershipAuditEvent},
    storage_root::StorageRoot,
};
use object_store::memory::InMemory;
use std::sync::Arc;

fn catalog() -> CatalogStore {
    let store = crab_storage::Store::new(Arc::new(InMemory::new())).with_target_identity([91; 32]);
    CatalogStore::new(StorageRoot::memory(store, "audit-fixture"))
}

fn event(revision: u64, previous: Option<String>) -> AccessAudit {
    MembershipAuditEvent {
        id: Uuid::from_u128(u128::from(revision)),
        outside_grants: None,
        repository_id: Some(Uuid::from_u128(90)),
        actor: MembershipActor {
            issuer: "https://original.example".into(),
            subject: "alice".into(),
        },
        previous_members_digest: "1".repeat(64),
        new_members_digest: "2".repeat(64),
        repository_version: revision,
        occurred_at: 1_700_000_000,
        previous,
        organizations: Vec::new(),
    }
    .into()
}

async fn raw(store: &CatalogStore, event: &AccessAudit) -> Bytes {
    let bytes = Bytes::from(serde_json::to_vec(event).unwrap());
    store
        .root
        .store
        .create_strict(&store.root.path(&event.position().path()), bytes.clone())
        .await
        .unwrap();
    bytes
}

fn advance(store: &CatalogStore, revision: u64, action: Action) -> Advance {
    Advance {
        source: store.audit_source().unwrap(),
        client_binding: "a".repeat(64),
        expected_revision: revision,
        actor: Uuid::from_u128(901),
        reason: "Review original audit identity evidence".into(),
        writers_drained: true,
        action,
    }
}

async fn finish(store: &CatalogStore, mut state: State, token: &CancellationToken) -> State {
    for _ in 0..30 {
        if state.ready() {
            return state;
        }
        let frame = store
            .inspect_audit_preparation(state.query().unwrap(), token)
            .await
            .unwrap();
        let mappings = frame
            .entries
            .iter()
            .filter(|entry| entry.authority.is_none())
            .map(|entry| Mapping {
                position: entry.position,
                event_digest: entry.event_digest.clone(),
                authority: AccountAuthority::Account {
                    account: Uuid::from_u128(700 + u128::from(entry.position.revision % 2)),
                },
            })
            .collect::<Vec<_>>();
        if !mappings.is_empty() {
            let input = Input {
                source: frame.source.clone(),
                client_binding: "a".repeat(64),
                expected_revision: state.revision,
                query: frame.query,
                expected_digest: frame.digest,
                actor: Uuid::from_u128(901),
                reason: "Review exact recorded source".into(),
                writers_drained: true,
                mappings,
            };
            state = store
                .prepare_audit_actors(input.clone(), token)
                .await
                .unwrap();
            assert_eq!(
                store.prepare_audit_actors(input, token).await.unwrap(),
                state
            );
        }
        let input = advance(store, state.revision, Action::Advance);
        state = store
            .advance_audit_preparation(input.clone(), token)
            .await
            .unwrap();
        assert_eq!(
            store.advance_audit_preparation(input, token).await.unwrap(),
            state
        );
    }
    panic!("bounded audit fixture did not complete");
}

#[tokio::test]
async fn retained_unscoped_orphans_preserve_raw_bytes_and_exact_owners_across_checkpoint_replay_and_reopen()
 {
    let store = catalog();
    let token = CancellationToken::new();
    let mut originals = Vec::new();
    let mut previous = None;
    let organization = Uuid::from_u128(88);
    for revision in 1..=(BATCH as u64 + 3) {
        let mut event = event(revision, previous.clone());
        if revision == BATCH as u64 + 3 {
            let AccessAudit::Repository(record) = &mut event else {
                panic!("repository fixture");
            };
            record.organizations.push(super::super::Scope {
                organization,
                action: super::super::Action::Deleted,
                name: Some("deleted-project".into()),
                previous: None,
            });
        }
        let bytes = raw(&store, &event).await;
        let etag = store
            .root
            .store
            .head(&store.root.path(&event.position().path()))
            .await
            .unwrap();
        previous = Some(event.position().path());
        originals.push((event, bytes, etag.e_tag));
    }
    let mut document = CatalogDocument {
        version: BATCH as u64 + 3,
        membership_audit_head: previous,
        ..Default::default()
    };
    document
        .organization_audit_heads
        .insert(organization, originals.last().unwrap().0.position());
    assert!(store.write_document(&document, None).await.unwrap());
    let orphan = event(100, None);
    let bytes = raw(&store, &orphan).await;
    let etag = store
        .root
        .store
        .head(&store.root.path(&orphan.position().path()))
        .await
        .unwrap();
    originals.push((orphan, bytes, etag.e_tag));
    assert!(!store.audits_prepared().await.unwrap());
    assert!(
        store
            .initialize_canonical_audit_preparation(&token)
            .await
            .is_err()
    );
    assert!(!store.audits_prepared().await.unwrap());
    let current = store.audit_preparation_status().await.unwrap().unwrap();
    let started = store
        .advance_audit_preparation(advance(&store, current.revision, Action::Restart), &token)
        .await
        .unwrap();
    let frame = store
        .inspect_audit_preparation(Query::default(), &token)
        .await
        .unwrap();
    assert_eq!(frame.entries.len(), BATCH);
    assert!(frame.entries.iter().all(|entry| entry.authority.is_none()));
    let mapping = Mapping {
        position: frame.entries[0].position,
        event_digest: frame.entries[0].event_digest.clone(),
        authority: AccountAuthority::Account {
            account: Uuid::from_u128(700),
        },
    };
    let input = Input {
        source: frame.source.clone(),
        client_binding: "a".repeat(64),
        expected_revision: started.revision,
        query: frame.query.clone(),
        expected_digest: frame.digest.clone(),
        actor: Uuid::from_u128(901),
        reason: "Pin original account".into(),
        writers_drained: true,
        mappings: vec![mapping],
    };
    let mut wrong_source = input.clone();
    wrong_source.source = "f".repeat(64);
    assert!(matches!(
        store.prepare_audit_actors(wrong_source, &token).await,
        Err(CatalogError::Conflict)
    ));
    let mut wrong_frame = input.clone();
    wrong_frame.expected_digest = "e".repeat(64);
    assert!(matches!(
        store.prepare_audit_actors(wrong_frame, &token).await,
        Err(CatalogError::Conflict)
    ));
    let mut wrong_event = input.clone();
    wrong_event.mappings[0].event_digest = "d".repeat(64);
    assert!(matches!(
        store.prepare_audit_actors(wrong_event, &token).await,
        Err(CatalogError::Conflict)
    ));
    let mut ambiguous = input.clone();
    ambiguous.mappings.push(ambiguous.mappings[0].clone());
    assert!(matches!(
        store.prepare_audit_actors(ambiguous, &token).await,
        Err(CatalogError::Invalid(_))
    ));
    assert!(
        store
            .inspect_audit_preparation(Query::default(), &token)
            .await
            .unwrap()
            .entries
            .iter()
            .all(|entry| entry.authority.is_none())
    );
    let copied = store
        .prepare_audit_actors(input.clone(), &token)
        .await
        .unwrap();
    let reopened = CatalogStore::new(store.root.clone());
    assert_eq!(
        reopened
            .prepare_audit_actors(input.clone(), &token)
            .await
            .unwrap(),
        copied
    );
    let mut retarget = input;
    retarget.expected_revision = copied.revision;
    retarget.mappings[0].authority = AccountAuthority::Account {
        account: Uuid::from_u128(999),
    };
    assert!(matches!(
        reopened.prepare_audit_actors(retarget, &token).await,
        Err(CatalogError::Conflict)
    ));
    let completed = finish(&reopened, copied, &token).await;
    let Phase::Complete { summary, .. } = &completed.phase else {
        panic!("not certified");
    };
    assert_eq!(summary.audits, originals.len() as u64);
    assert_eq!(summary.authorities, summary.audits);
    assert_eq!(summary.heads, 2);
    assert!(reopened.audits_prepared().await.unwrap());
    for (index, (event, bytes, etag)) in originals.iter().enumerate() {
        let (stored, current) = reopened
            .root
            .store
            .get_with_etag_bounded(&reopened.root.path(&event.position().path()), 8192)
            .await
            .unwrap();
        assert_eq!(&stored, bytes);
        assert_eq!(&current.e_tag, etag);
        let expected = if index == 0 {
            700
        } else {
            700 + u128::from(event.position().revision % 2)
        };
        assert_eq!(
            reopened.audit_authority(event, &stored).await.unwrap(),
            AccountAuthority::Account {
                account: Uuid::from_u128(expected)
            }
        );
    }
}

#[tokio::test]
async fn canonical_bootstrap_checks_nonempty_audit_and_restart_closes_before_malformed_source_probe()
 {
    let store = catalog();
    let token = CancellationToken::new();
    let event = event(1, None);
    let bytes = raw(&store, &event).await;
    let account = AccountAuthority::Account {
        account: Uuid::from_u128(705),
    };
    store
        .write_audit_authority(&event, &bytes, account)
        .await
        .unwrap();
    let document = CatalogDocument {
        version: 1,
        membership_audit_head: Some(event.position().path()),
        ..Default::default()
    };
    assert!(store.write_document(&document, None).await.unwrap());
    store
        .initialize_canonical_audit_preparation(&token)
        .await
        .unwrap();
    let complete = store.audit_preparation_status().await.unwrap().unwrap();
    assert!(complete.ready());
    assert!(complete.actor.is_none());
    assert!(complete.client_binding.is_none());
    let malformed = store.root.path(&format!(
        "{}/malformed.json",
        crate::catalog::MEMBERSHIP_AUDIT_RELATIVE_PREFIX
    ));
    store
        .root
        .store
        .create_strict(&malformed, Bytes::from_static(b"{}"))
        .await
        .unwrap();
    let restart = advance(&store, complete.revision, Action::Restart);
    let closed = store
        .advance_audit_preparation(restart.clone(), &token)
        .await
        .unwrap();
    assert!(!store.audits_prepared().await.unwrap());
    assert!(closed.previous_complete.is_some());
    assert_eq!(
        store
            .advance_audit_preparation(restart, &token)
            .await
            .unwrap(),
        closed
    );
    assert!(
        store
            .inspect_audit_preparation(Query::default(), &token)
            .await
            .is_err()
    );
    assert!(
        store
            .advance_audit_preparation(advance(&store, complete.revision, Action::Advance), &token)
            .await
            .is_err()
    );
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        store
            .advance_audit_preparation(
                advance(&store, closed.revision, Action::Advance),
                &cancelled
            )
            .await
            .is_err()
    );
    assert_eq!(
        store.audit_preparation_status().await.unwrap(),
        Some(closed.clone())
    );
    store.root.store.delete(&malformed).await.unwrap();
    let reopened = CatalogStore::new(store.root.clone());
    let ready = finish(&reopened, closed, &token).await;
    assert!(ready.ready());
    assert_eq!(
        reopened.audit_authority(&event, &bytes).await.unwrap(),
        account
    );
    let mut foreign_root = reopened.root.clone();
    foreign_root.store = foreign_root.store.with_target_identity([92; 32]);
    assert!(
        CatalogStore::new(foreign_root)
            .audits_prepared()
            .await
            .is_err()
    );
}

#[tokio::test]
async fn certification_refuses_orphan_companions_wrong_keys_predecessors_and_missing_heads() {
    let token = CancellationToken::new();
    let store = catalog();
    let first = event(1, None);
    let bytes = raw(&store, &first).await;
    store
        .write_audit_authority(
            &first,
            &bytes,
            AccountAuthority::Account {
                account: Uuid::from_u128(706),
            },
        )
        .await
        .unwrap();
    let second = event(2, Some(first.position().path()));
    let second_bytes = raw(&store, &second).await;
    store
        .write_audit_authority(
            &second,
            &second_bytes,
            AccountAuthority::Account {
                account: Uuid::from_u128(707),
            },
        )
        .await
        .unwrap();
    store
        .root
        .store
        .delete(&store.root.path(&first.position().path()))
        .await
        .unwrap();
    assert!(
        store
            .inspect_audit_preparation(Query::default(), &token)
            .await
            .is_err()
    );
    assert!(
        store
            .inspect_audit_preparation(
                Query {
                    after: Some(Cursor {
                        kind: Kind::Authorities,
                        key: None
                    })
                },
                &token
            )
            .await
            .is_err()
    );
    store
        .root
        .store
        .create_strict(&store.root.path(&first.position().path()), bytes.clone())
        .await
        .unwrap();
    let wrong_key = store.root.path(&format!(
        "{}/copied.json",
        crate::catalog::MEMBERSHIP_AUDIT_RELATIVE_PREFIX
    ));
    store
        .root
        .store
        .create_strict(&wrong_key, bytes)
        .await
        .unwrap();
    assert!(
        store
            .inspect_audit_preparation(Query::default(), &token)
            .await
            .is_err()
    );
    store.root.store.delete(&wrong_key).await.unwrap();
    let document = CatalogDocument {
        version: 3,
        membership_audit_head: Some(event(3, None).position().path()),
        ..Default::default()
    };
    assert!(store.write_document(&document, None).await.unwrap());
    assert!(
        store
            .inspect_audit_preparation(
                Query {
                    after: Some(Cursor {
                        kind: Kind::Heads,
                        key: None
                    })
                },
                &token
            )
            .await
            .is_err()
    );
}
