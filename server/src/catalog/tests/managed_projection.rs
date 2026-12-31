use super::*;
use crate::{
    catalog::membership_changes::{
        ManagedProjectionDecision, MembershipInitiator, Pending, ProvisioningInitiator,
    },
    cells::{
        directory::IdentityKey,
        organization::{
            membership::Enrollment,
            teams::sync::{Binding, SyncAction, SyncInput},
        },
    },
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct Fixture {
    organization: Uuid,
    member: Uuid,
    source: Uuid,
    fork: Uuid,
    decision: ManagedProjectionDecision,
}

async fn seed(catalog: &CatalogStore) -> Fixture {
    let organization = Uuid::now_v7();
    let member = Uuid::now_v7();
    let source = catalog
        .create_repository(
            "managed".into(),
            "source".into(),
            format!("managed/{}", Uuid::now_v7()),
            "main".into(),
            String::new(),
            vec![
                admin(),
                RepositoryMember {
                    subject: "departing".into(),
                    name: "Departing".into(),
                    access: RepositoryAccess::Read,
                },
            ],
        )
        .await
        .unwrap();
    let source = catalog
        .publish_cell(source.id, RepositoryBaseline::Organization, false)
        .await
        .unwrap();
    assert_eq!(source.application, RepositoryApplicationState::CellReady);
    let (mut document, etag) = catalog.load().await.unwrap();
    let root = document
        .repositories
        .iter_mut()
        .find(|record| record.id == source.id)
        .unwrap();
    root.organization = Some(OrganizationAccess {
        id: organization,
        teams: vec![],
    });
    let mut fork = root.clone();
    fork.id = Uuid::now_v7();
    fork.owner = "departing".into();
    fork.name = "personal".into();
    fork.prefix = format!("git-imports/{}", fork.id);
    fork.forked_from = Some(source.id);
    fork.fork_owner = Some(MembershipActor {
        issuer: actor().issuer,
        subject: "departing".into(),
    });
    fork.fork_baseline = RepositoryBaseline::Read;
    fork.members.clear();
    fork.groups.clear();
    let fork_id = fork.id;
    document.repositories.push(fork);
    document.normalize();
    document.version += 1;
    document.validate(&catalog.root).unwrap();
    assert!(catalog.write_document(&document, etag).await.unwrap());
    let input = SyncInput {
        team: Uuid::now_v7(),
        binding: Binding {
            group: Uuid::now_v7(),
            generation: Uuid::now_v7(),
            revision: 2,
            name: "Managed".into(),
            enrollment: Enrollment::EnrollMembers,
        },
        members: vec![],
        action: SyncAction::Refresh,
        origin: crate::cells::organization::membership::ProjectionOrigin::Automatic {
            issuer: actor().issuer,
        },
        after: None,
    };
    let initiator = ProvisioningInitiator {
        issuer: actor().issuer,
        group: input.binding.group,
        generation: input.binding.generation,
        projection_revision: input.binding.revision,
    };
    // This fixture exercises catalog effects of a structurally valid frozen
    // decision. Server tests separately obtain it from the actual native Check.
    let decision = serde_json::from_value(json!({
        "organization": organization, "digest":blake3::hash(&serde_json::to_vec(&input).unwrap()).to_hex().to_string(),
        "input":input, "previous_generation":null, "next":null,
        "people":[{"actor":member,"before":{"actor":member,"role":"member","active":true,"version":1},
            "after":{"actor":member,"role":"member","active":false,"version":2},"desired":false,"source_epoch":null}]
    })).unwrap();
    Fixture {
        organization,
        member,
        source: source.id,
        fork: fork_id,
        decision: ManagedProjectionDecision {
            decision,
            initiator: initiator.clone(),
            identities: BTreeMap::from([(
                member,
                IdentityKey {
                    issuer: initiator.issuer,
                    subject: "departing".into(),
                },
            )]),
        },
    }
}

async fn prepare(catalog: &CatalogStore, f: &Fixture, decision: ManagedProjectionDecision) {
    let revision = catalog.load().await.unwrap().0.version;
    catalog
        .prepare_managed_projection(
            f.organization,
            revision,
            decision,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn managed_departure_retires_forks_and_grants_with_provisioning_audit() {
    let catalog = catalog();
    let f = seed(&catalog).await;
    prepare(&catalog, &f, f.decision.clone()).await;
    let prepared = catalog.load().await.unwrap().0;
    let event = prepared.pending_membership_audit.as_ref().unwrap();
    let audit::AccessAudit::ManagedProjection(event) = event else {
        panic!("provisioning event missing")
    };
    assert_eq!(event.outside_grants.grants, 1);
    assert_eq!(event.retired_forks, vec![f.fork]);
    assert_ne!(event.before, event.after);
    assert_eq!(
        prepared.repository_by_id(f.source).unwrap().members,
        vec![admin()]
    );
    assert!(prepared.repository_by_id(f.fork).is_none());
    let tombstone = prepared.deleted_repository(f.fork).unwrap();
    let wire = serde_json::to_value(tombstone).unwrap();
    assert_eq!(
        wire["actor"],
        serde_json::to_value(&f.decision.initiator).unwrap()
    );
    assert!(wire["actor"].get("subject").is_none());
    catalog.flush_membership_audit().await.unwrap();
    let snapshot = catalog.load().await.unwrap().0;
    let event = catalog
        .organization_audit_entry(
            &snapshot,
            f.organization,
            snapshot.organization_audit_start(f.organization).unwrap(),
        )
        .await
        .unwrap();
    assert!(matches!(
        event.initiator,
        MembershipInitiator::Provisioning(_)
    ));
    assert_eq!(event.retired_forks, 1);
    let pending = Pending::ManagedProjection(Box::new(f.decision));
    catalog
        .finish_membership_change(f.organization, &pending, false)
        .await
        .unwrap();
    let (mut newer, etag) = catalog.load().await.unwrap();
    newer
        .repositories
        .iter_mut()
        .find(|record| record.id == f.source)
        .unwrap()
        .members
        .push(RepositoryMember {
            subject: "departing".into(),
            name: "New outside grant".into(),
            access: RepositoryAccess::Write,
        });
    newer.version += 1;
    newer.validate(&catalog.root).unwrap();
    assert!(catalog.write_document(&newer, etag).await.unwrap());
    let before = catalog.load().await.unwrap();
    assert!(
        !catalog
            .finish_membership_change(f.organization, &pending, false)
            .await
            .unwrap()
    );
    assert_eq!(catalog.load().await.unwrap(), before);
}

#[tokio::test]
async fn fork_only_departure_audits_actual_tombstone_when_acl_digest_is_unchanged() {
    let catalog = catalog();
    let f = seed(&catalog).await;
    let (mut document, etag) = catalog.load().await.unwrap();
    document
        .repositories
        .iter_mut()
        .find(|record| record.id == f.source)
        .unwrap()
        .members = vec![admin()];
    assert!(catalog.write_document(&document, etag).await.unwrap());
    prepare(&catalog, &f, f.decision.clone()).await;
    let (mut document, _) = catalog.load().await.unwrap();
    let Some(audit::AccessAudit::ManagedProjection(event)) = &document.pending_membership_audit
    else {
        panic!("fork-only audit missing")
    };
    assert_eq!(event.before, event.after);
    assert_eq!(event.outside_grants.grants, 0);
    assert_eq!(event.retired_forks, vec![f.fork]);
    document.deleted_repositories.clear();
    assert!(
        document.validate(&catalog.root).is_err(),
        "missing tombstones cannot prove fork-only impact"
    );
}

#[tokio::test]
async fn source_only_and_first_enrollment_preserve_current_direct_grants_and_forks() {
    for enrolling in [false, true] {
        let catalog = catalog();
        let f = seed(&catalog).await;
        let (mut expired, etag) = catalog.load().await.unwrap();
        expired.former_repository_grants.insert(
            f.organization,
            BTreeMap::from([(
                Uuid::now_v7(),
                serde_json::from_value(json!({"removed_version":2,"prune_after":1,
                "grants":{f.source.to_string():{"ownership_epoch":0,"member":admin()}}}))
                .unwrap(),
            )]),
        );
        assert!(catalog.write_document(&expired, etag).await.unwrap());
        let before = catalog.load().await.unwrap().0;
        let mut wire = serde_json::to_value(&f.decision).unwrap();
        wire["identities"] = json!({});
        wire["decision"]["people"][0]["after"]["active"] = json!(true);
        wire["decision"]["people"][0]["after"]["version"] = json!(1);
        if enrolling {
            wire["decision"]["people"][0]["before"] = serde_json::Value::Null;
            wire["decision"]["people"][0]["desired"] = json!(true);
            wire["decision"]["people"][0]["source_epoch"] = json!(1);
            wire["decision"]["input"]["members"] = json!([f.member]);
        }
        let input: SyncInput = serde_json::from_value(wire["decision"]["input"].clone()).unwrap();
        wire["decision"]["digest"] = json!(
            blake3::hash(&serde_json::to_vec(&input).unwrap())
                .to_hex()
                .to_string()
        );
        prepare(&catalog, &f, serde_json::from_value(wire).unwrap()).await;
        let after = catalog.load().await.unwrap().0;
        assert_eq!(after.repositories, before.repositories);
        assert_eq!(after.deleted_repositories, before.deleted_repositories);
        assert_eq!(
            after.former_repository_grants,
            before.former_repository_grants
        );
        assert!(after.pending_membership_audit.is_none());
        assert!(
            after
                .pending_membership_changes
                .contains_key(&f.organization)
        );
    }
}

#[tokio::test]
async fn managed_journal_rejects_wrong_outer_source_binding_and_identity_set_before_writes() {
    let catalog = catalog();
    let f = seed(&catalog).await;
    let before = catalog.load().await.unwrap();
    let mut attempts = vec![(Uuid::now_v7(), f.decision.clone())];
    let mut wrong = f.decision.clone();
    wrong.initiator.generation = Uuid::now_v7();
    attempts.push((f.organization, wrong));
    let mut wrong = f.decision.clone();
    wrong.initiator.group = Uuid::now_v7();
    attempts.push((f.organization, wrong));
    let mut wrong = f.decision.clone();
    wrong.initiator.projection_revision += 1;
    attempts.push((f.organization, wrong));
    let mut wrong = f.decision.clone();
    wrong.identities.clear();
    attempts.push((f.organization, wrong));
    let mut wrong = f.decision.clone();
    wrong.identities.insert(
        Uuid::now_v7(),
        IdentityKey {
            issuer: actor().issuer,
            subject: "other".into(),
        },
    );
    attempts.push((f.organization, wrong));
    for (organization, decision) in attempts {
        assert!(matches!(
            catalog
                .prepare_managed_projection(
                    organization,
                    before.0.version,
                    decision,
                    &CancellationToken::new()
                )
                .await,
            Err(CatalogError::Invalid(_))
        ));
        assert_eq!(catalog.load().await.unwrap(), before);
    }
    let mut corrupt = before.0.clone();
    corrupt.pending_membership_changes.insert(
        Uuid::now_v7(),
        Pending::ManagedProjection(Box::new(f.decision)),
    );
    assert!(corrupt.validate(&catalog.root).is_err());
}

#[tokio::test]
async fn foreign_issuer_and_long_qualified_identity_do_not_remove_same_subject_grants() {
    for identity in [
        IdentityKey {
            issuer: "https://foreign.example".into(),
            subject: "departing".into(),
        },
        IdentityKey {
            issuer: actor().issuer,
            subject: "x".repeat(1024),
        },
    ] {
        let catalog = catalog();
        let f = seed(&catalog).await;
        let before = catalog.load().await.unwrap().0;
        let mut decision = f.decision.clone();
        decision.identities.insert(f.member, identity);
        prepare(&catalog, &f, decision).await;
        let after = catalog.load().await.unwrap().0;
        assert_eq!(after.repositories, before.repositories);
        assert_eq!(after.deleted_repositories, before.deleted_repositories);
        assert!(after.pending_membership_audit.is_none());
    }
}

pub(super) async fn managed_roundtrip(catalog: &CatalogStore) {
    let f = seed(catalog).await;
    prepare(catalog, &f, f.decision.clone()).await;
    catalog
        .finish_membership_change(
            f.organization,
            &Pending::ManagedProjection(Box::new(f.decision)),
            false,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn original_human_audit_and_deletion_actor_wires_roundtrip_unchanged() {
    let catalog = catalog();
    let f = seed(&catalog).await;
    let (document, _) = catalog.load().await.unwrap();
    let head = document.membership_audit_head.as_ref().unwrap();
    let body = catalog
        .root
        .store
        .get_with_etag_bounded(&catalog.root.path(head), audit::MAX_AUDIT_BYTES as u64)
        .await
        .unwrap()
        .0;
    let old: MembershipAuditEvent = serde_json::from_slice(&body).unwrap();
    let decoded: audit::AccessAudit = serde_json::from_slice(&body).unwrap();
    assert_eq!(decoded, audit::AccessAudit::Repository(old));
    assert_eq!(serde_json::to_vec(&decoded).unwrap(), body);
    let operation = Uuid::now_v7();
    let deleted = catalog
        .delete_repository(
            document.version,
            deletion::Delete {
                repository: f.source,
                organization: f.organization,
                operation,
                expected_version: 0,
                actor: actor(),
                now: 1_000,
                capture_lifecycle: false,
            },
        )
        .await
        .unwrap();
    let root = deleted.deleted_repository(f.source).unwrap();
    assert!(root.same_deletion(operation, &actor()));
    for row in deleted.deleted_repositories {
        let body = serde_json::to_vec(&row).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["actor"], serde_json::to_value(actor()).unwrap());
        assert_eq!(
            serde_json::to_vec(
                &serde_json::from_slice::<deletion::DeletedRepository>(&body).unwrap()
            )
            .unwrap(),
            body
        );
    }
    let mut ambiguous = serde_json::to_value(&f.decision.initiator).unwrap();
    ambiguous["subject"] = json!("counterfeit");
    assert!(serde_json::from_value::<MembershipInitiator>(ambiguous).is_err());
}

#[tokio::test]
async fn managed_reenrollment_never_restores_archived_access_or_personal_forks() {
    let catalog = catalog();
    let f = seed(&catalog).await;
    prepare(&catalog, &f, f.decision.clone()).await;
    catalog
        .finish_membership_change(
            f.organization,
            &Pending::ManagedProjection(Box::new(f.decision.clone())),
            false,
        )
        .await
        .unwrap();
    let mut wire = serde_json::to_value(&f.decision).unwrap();
    wire["identities"] = json!({});
    wire["decision"]["people"][0]["before"]["active"] = json!(false);
    wire["decision"]["people"][0]["before"]["version"] = json!(2);
    wire["decision"]["people"][0]["after"]["active"] = json!(true);
    wire["decision"]["people"][0]["after"]["version"] = json!(3);
    wire["decision"]["people"][0]["desired"] = json!(true);
    wire["decision"]["people"][0]["source_epoch"] = json!(3);
    wire["decision"]["input"]["members"] = json!([f.member]);
    wire["decision"]["input"]["binding"]["revision"] = json!(3);
    wire["initiator"]["projection_revision"] = json!(3);
    let input: SyncInput = serde_json::from_value(wire["decision"]["input"].clone()).unwrap();
    wire["decision"]["digest"] = json!(
        blake3::hash(&serde_json::to_vec(&input).unwrap())
            .to_hex()
            .to_string()
    );
    let next: ManagedProjectionDecision = serde_json::from_value(wire).unwrap();
    prepare(&catalog, &f, next.clone()).await;
    catalog
        .finish_membership_change(
            f.organization,
            &Pending::ManagedProjection(Box::new(next)),
            true,
        )
        .await
        .unwrap();
    let document = catalog.load().await.unwrap().0;
    assert_eq!(
        document.repository_by_id(f.source).unwrap().members,
        vec![admin()]
    );
    assert!(document.repository_by_id(f.fork).is_none());
    assert!(document.deleted_repository(f.fork).is_some());
    assert!(document.pending_membership_audit.is_none());
}
