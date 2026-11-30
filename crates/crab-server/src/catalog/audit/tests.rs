use super::*;
use crate::{RepositoryAccess, RepositoryMember, storage_root::StorageRoot};
use bytes::Bytes;
use crab_storage::{StorageError, Store};
use std::sync::Arc;

async fn catalog() -> CatalogStore {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity(rand::random());
    let catalog = CatalogStore::new(StorageRoot::memory(store, "audit-fixture"));
    catalog
        .create_repository(
            "team".into(),
            "project".into(),
            "team/project".into(),
            "main".into(),
            String::new(),
            vec![member("Initial")],
        )
        .await
        .unwrap();
    catalog
}

fn member(name: &str) -> RepositoryMember {
    RepositoryMember {
        account: Uuid::from_u128(1),
        name: name.into(),
        access: RepositoryAccess::Admin,
    }
}

fn actor(account: u128, subject: &str) -> AccountActor {
    AccountActor {
        authority: AccountAuthority::Account {
            account: Uuid::from_u128(account),
        },
        identity: MembershipActor {
            issuer: "https://original.example".into(),
            subject: subject.into(),
        },
    }
}

async fn change(catalog: &CatalogStore, actor: AccountActor, name: &str) -> CapturedAudit {
    let before = catalog.membership("team", "project").await.unwrap();
    catalog
        .replace_access(
            "team",
            "project",
            super::super::AccessUpdate {
                expected_revision: before.revision,
                members: vec![member(name)],
                groups: vec![],
            },
            actor,
            true,
        )
        .await
        .unwrap();
    let (document, _) = catalog.load().await.unwrap();
    let event = catalog
        .root
        .store
        .get_with_etag_bounded(
            &catalog
                .root
                .path(document.membership_audit_head.as_ref().unwrap()),
            512 * 1024,
        )
        .await
        .unwrap()
        .0;
    let raw: AccessAudit = serde_json::from_slice(&event).unwrap();
    catalog
        .audit_record(&document, raw.position())
        .await
        .unwrap()
}

#[tokio::test]
async fn immutable_audit_capture_keeps_accounts_distinct_from_provider_attribution() {
    let catalog = catalog().await;
    let first = change(&catalog, actor(1, "alice"), "First").await;
    let alias = change(&catalog, actor(1, "approved-alias"), "Alias").await;
    let other = change(&catalog, actor(2, "alice"), "Other").await;
    assert_eq!(first.authority, alias.authority);
    assert_ne!(first.event.actor(), alias.event.actor());
    assert_ne!(first.authority, other.authority);
    assert_eq!(first.event.actor(), other.event.actor());
    let mut local_provenance = AccountActor::local();
    local_provenance.authority = actor(3, "ignored").authority;
    let explicit = change(&catalog, local_provenance.clone(), "Explicit account").await;
    assert_eq!(explicit.authority, local_provenance.authority);
    assert_ne!(explicit.authority, AccountAuthority::Local);
}

#[tokio::test]
async fn outbox_restart_finishes_exact_raw_and_authority_pair_before_publishing_head() {
    let catalog = catalog().await;
    let captured = change(&catalog, actor(1, "alice"), "First").await;
    let (mut document, etag) = catalog.load().await.unwrap();
    let position = captured.event.position();
    let raw_path = catalog.root.path(&position.path());
    let original = catalog
        .root
        .store
        .get_with_etag_bounded(&raw_path, 512 * 1024)
        .await
        .unwrap();
    let authority_path = catalog
        .root
        .path(&catalog.audit_authority_path(&catalog.audit_source().unwrap(), position));
    catalog.root.store.delete(&authority_path).await.unwrap();
    document.membership_audit_head = captured.event.previous().map(str::to_owned);
    document.pending_membership_audit = Some(captured.clone());
    assert!(catalog.write_document(&document, etag).await.unwrap());

    let restarted = CatalogStore::new(catalog.root.clone());
    restarted.flush_membership_audit().await.unwrap();
    let complete = restarted.load().await.unwrap();
    assert!(complete.0.pending_membership_audit.is_none());
    assert_eq!(complete.0.membership_audit_head, Some(position.path()));
    assert_eq!(
        restarted.audit_record(&complete.0, position).await.unwrap(),
        captured
    );
    assert_eq!(
        restarted
            .root
            .store
            .get_with_etag_bounded(&raw_path, 512 * 1024)
            .await
            .unwrap(),
        original
    );
    restarted.flush_membership_audit().await.unwrap();
    assert_eq!(restarted.load().await.unwrap(), complete);
}

#[tokio::test]
async fn conflicting_authority_cannot_clear_or_reassign_a_captured_outbox() {
    let catalog = catalog().await;
    let captured = change(&catalog, actor(1, "alice"), "First").await;
    let (mut document, etag) = catalog.load().await.unwrap();
    let position = captured.event.position();
    let original = catalog
        .root
        .store
        .get_with_etag_bounded(&catalog.root.path(&position.path()), 512 * 1024)
        .await
        .unwrap();
    let owner = catalog
        .root
        .path(&catalog.audit_authority_path(&catalog.audit_source().unwrap(), position));
    catalog.root.store.delete(&owner).await.unwrap();
    catalog
        .write_audit_authority(&captured.event, &original.0, actor(2, "alice").authority)
        .await
        .unwrap();
    let retained_owner = catalog
        .root
        .store
        .get_with_etag_bounded(&owner, 8 * 1024)
        .await
        .unwrap();
    document.membership_audit_head = captured.event.previous().map(str::to_owned);
    document.pending_membership_audit = Some(captured);
    assert!(catalog.write_document(&document, etag).await.unwrap());
    let retained_catalog = catalog.load().await.unwrap();
    assert!(catalog.flush_membership_audit().await.is_err());
    assert_eq!(catalog.load().await.unwrap(), retained_catalog);
    assert_eq!(
        catalog
            .root
            .store
            .get_with_etag_bounded(&owner, 8 * 1024)
            .await
            .unwrap(),
        retained_owner
    );
    assert_eq!(
        catalog
            .root
            .store
            .get_with_etag_bounded(&catalog.root.path(&position.path()), 512 * 1024)
            .await
            .unwrap(),
        original
    );
}

#[tokio::test]
async fn retained_audit_without_exact_authority_is_refused_without_lookup_or_adoption() {
    let catalog = catalog().await;
    let captured = change(&catalog, actor(1, "alice"), "First").await;
    let position = captured.event.position();
    let path = catalog
        .root
        .path(&catalog.audit_authority_path(&catalog.audit_source().unwrap(), position));
    catalog.root.store.delete(&path).await.unwrap();
    let document = catalog.load().await.unwrap().0;
    assert!(catalog.audit_record(&document, position).await.is_err());
    assert!(matches!(
        catalog
            .root
            .store
            .get_with_etag_bounded(&path, 8 * 1024)
            .await,
        Err(StorageError::NotFound { .. })
    ));
}

#[tokio::test]
async fn raw_pending_shape_requires_original_binary_drain_before_canonical_serving() {
    let catalog = catalog().await;
    let captured = change(&catalog, actor(1, "alice"), "First").await;
    let mut document = serde_json::to_value(catalog.load().await.unwrap().0).unwrap();
    document["pending_membership_audit"] = serde_json::to_value(captured.event).unwrap();
    assert!(serde_json::from_value::<CatalogDocument>(document).is_err());
}

#[tokio::test]
async fn companion_binds_original_bytes_and_explicit_local_authority() {
    let catalog = catalog().await;
    let captured = change(&catalog, actor(1, "alice"), "First").await;
    let bytes = serde_json::to_vec(&captured.event).unwrap();
    assert!(
        catalog
            .write_audit_authority(&captured.event, &bytes, AccountAuthority::Local)
            .await
            .is_err()
    );
    let mut changed = Bytes::from(bytes).to_vec();
    changed.push(b'\n');
    assert!(
        catalog
            .audit_authority(&captured.event, &changed)
            .await
            .is_err()
    );
    assert_eq!(
        catalog
            .audit_authority(
                &captured.event,
                &serde_json::to_vec(&captured.event).unwrap()
            )
            .await
            .unwrap(),
        captured.authority
    );
}
