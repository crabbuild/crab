use super::*;
use crate::{
    catalog::membership_changes::{ManagedProjectionDecision, ProvisioningInitiator},
    cells::{
        directory::LookupIdentities,
        organization::{
            membership,
            teams::sync::{Binding, SyncAction, SyncInput},
        },
    },
    repository::settings::{RulesetScope, with_ruleset_lease},
    server::organization_membership,
    tests::http::organizations,
};
use std::collections::BTreeMap;

#[tokio::test(flavor = "multi_thread")]
async fn native_managed_retirement_denies_existing_browser_and_git_before_catalog_finish() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let h = Harness::new_with_store_and_prefix(false, false, store, "managed-retirement").await;
    h.initialize_directory().await;
    let issuer = h.provider.issuer.clone();
    let (organization, owner, bob_actor) = organizations::bootstrap(&h).await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let base = format!("/api/organizations/{organization}");
    let policy = format!("{base}/repository-policy");
    let mut selected = h.json(&policy, &alice).await;
    selected["baseline"] = json!("read");
    h.write(Method::PUT, &policy, &alice, selected)
        .await
        .error_for_status()
        .unwrap();
    let team = Uuid::now_v7();
    h.write(Method::POST, &format!("{base}/teams/commands"), &alice, json!({
        "request_id":team, "command":{"kind":"create","name":"Managed","description":"","visibility":"closed"},
    })).await.error_for_status().unwrap();
    let mut input = SyncInput {
        team,
        binding: Binding {
            group: Uuid::now_v7(),
            generation: Uuid::now_v7(),
            revision: 1,
            name: "Managed".into(),
            enrollment: membership::Enrollment::EnrollMembers,
        },
        members: vec![bob_actor],
        action: SyncAction::Link {
            actor: owner,
            version: 1,
        },
        origin: membership::ProjectionOrigin::Owner {
            issuer: issuer.clone(),
            consent: Box::new(membership::OwnerConsent {
                request_id: Uuid::now_v7(),
                actor: owner,
                identity: crate::cells::directory::IdentityKey {
                    issuer: issuer.clone(),
                    subject: "alice-id".into(),
                },
                member_version: 1,
                membership_epoch: 1,
                account_revision: 0,
            }),
        },
        after: None,
    };
    organization_membership::project(&h.server, organization, input.clone(), || async { Ok(()) })
        .await
        .unwrap();
    let created: Value = h
        .write(
            Method::POST,
            &format!("{base}/repositories/creation"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"name":"managed","description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let repository_owner = created["owner"].as_str().unwrap();
    let repository = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let root = format!("/api/repos/{repository_owner}/managed");
    let acl = format!("{root}/members");
    let current = h.json(&acl, &alice).await;
    super::repositories::repository_write(&h, Method::PUT, &acl, &alice, repository, json!({
        "expected_revision":current["revision"],"members":[{"subject":"bob-id","name":"Bob","access":"read"}],"groups":[],
    })).await.error_for_status().unwrap();
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &bob,
            json!({
                "owner":repository_owner,"repository":"managed","access":"read",
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let refs = async || {
        h.http
            .get(format!("{}{root}/refs", h.origin))
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status()
    };
    let git = async || {
        h.http
            .get(format!(
                "{}/git/{repository_owner}/managed.git/info/refs?service=git-upload-pack",
                h.origin
            ))
            .header("git-protocol", "version=2")
            .basic_auth("crab", token["token"].as_str())
            .send()
            .await
            .unwrap()
            .status()
    };
    let initial = (refs().await, git().await);
    input.binding.revision = 2;
    input.members.clear();
    input.action = SyncAction::Refresh;
    input.origin = membership::ProjectionOrigin::Automatic {
        issuer: issuer.clone(),
    };
    let catalog = h.server.catalog().unwrap();
    let cells = h.server.cells().unwrap();
    let captured_catalog = catalog.clone();
    let source_issuer = issuer.clone();
    // Keep the canonical policy admission while observing the handoff. A
    // background recovery cannot erase the deliberately retained checkpoint.
    let proof = with_ruleset_lease(
        &h.server,
        RulesetScope::Organization(organization),
        &h.server.cancellation,
        |cancel| async move {
            let membership::CheckOutcome::Ready(decision) = app::query_output(
                cells
                    .query::<membership::Check>(Address::Organization(organization), None, input)
                    .await,
            )?
            else {
                panic!("managed retirement missing")
            };
            let identities = app::query_output(
                cells
                    .query::<LookupIdentities>(Address::Directory, None, vec![bob_actor])
                    .await,
            )?;
            let managed = ManagedProjectionDecision {
                initiator: ProvisioningInitiator {
                    issuer: source_issuer,
                    group: decision.input.binding.group,
                    generation: decision.input.binding.generation,
                    projection_revision: decision.input.binding.revision,
                },
                decision: *decision,
                identities: BTreeMap::from([(bob_actor, identities[0].clone().unwrap())]),
            };
            let (document, _) = captured_catalog
                .load()
                .await
                .map_err(app::repository_access_error)?;
            captured_catalog
                .prepare_managed_projection(
                    organization,
                    document.version,
                    managed.clone(),
                    &cancel,
                )
                .await
                .map_err(app::repository_access_error)?;
            let prepared = (refs().await, git().await);
            app::command_output(
                cells
                    .command::<membership::Finalize>(
                        Address::Organization(organization),
                        app::mutation_identity()?,
                        managed.decision,
                    )
                    .await,
            )?;
            let (document, _) = captured_catalog
                .load()
                .await
                .map_err(app::repository_access_error)?;
            let retained_pending = document
                .pending_membership_changes
                .contains_key(&organization);
            // Only after this wait does the provisioning worker report the removal.
            crate::repository::settings::Authority::settled().await;
            let denied = (refs().await, git().await);
            Ok::<_, app::Error>((prepared, denied, retained_pending))
        },
    )
    .await
    .unwrap();
    organization_membership::recover(&h.server, organization)
        .await
        .unwrap();
    let settled = catalog
        .load()
        .await
        .unwrap()
        .0
        .pending_membership_changes
        .is_empty();
    let audit_path = format!("{base}/audit-log?action=organization_membership");
    let audit = h.json(&audit_path, &alice).await;
    let exported: Value = h
        .http
        .get(format!("{}{audit_path}&export=json", h.origin))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    h.close().await;
    assert_eq!(initial, (StatusCode::OK, StatusCode::OK));
    assert_eq!(proof.0, (StatusCode::OK, StatusCode::OK));
    assert_eq!(proof.1, (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND));
    assert!(proof.2 && settled);
    let events = audit["items"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0]["actor"].is_null() && events[0]["actor_profile"].is_null());
    assert_eq!(events[0]["operator"], false);
    assert!(
        events[0]["detail"]
            .as_str()
            .unwrap()
            .contains("Provisioning group")
    );
    assert!(
        events[0]["detail"]
            .as_str()
            .unwrap()
            .contains("1 grants · 1 repositories")
    );
    assert!(!audit.to_string().contains(&issuer));
    assert_eq!(exported, audit["items"]);
}
