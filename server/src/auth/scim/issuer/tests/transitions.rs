use super::*;
use crate::{
    app,
    cells::{
        Address,
        directory::{IdentityKey, LookupAccounts},
        organization::{GetMember, MemberKey, membership},
    },
    tests::http::organizations,
};

pub(super) struct Fixture {
    pub(super) h: Harness,
    pub(super) organization: Uuid,
    pub(super) owner: Uuid,
    pub(super) owner_user: Uuid,
    pub(super) outsider: Uuid,
    pub(super) outsider_user: Uuid,
    pub(super) cookie: String,
    pub(super) group: Uuid,
    pub(super) team: Uuid,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        Self::with_harness(Harness::scim().await).await
    }

    pub(super) async fn with_harness(h: Harness) -> Self {
        let owner_user = user(&h, "alice-id").await;
        let outsider_user = user(&h, "outsider-id").await;
        let (organization, owner, _) = organizations::bootstrap(&h).await;
        let cookie = h.login().await;
        let cells = h.server.cells().unwrap();
        let accounts = cells
            .query::<LookupAccounts>(
                Address::Directory,
                None,
                vec![IdentityKey {
                    issuer: h.provider.issuer.clone(),
                    subject: "outsider-id".into(),
                }],
            )
            .await
            .unwrap()
            .output;
        let outsider = accounts[0].unwrap();
        let response = scim(&h, Method::POST, "/Groups", json!({"schemas":[crate::auth::scim::groups::GROUP],"displayName":"Managed outsiders","members":[{"value":outsider_user}]})).await.error_for_status().unwrap();
        let resource: Value = response.json().await.unwrap();
        let group = Uuid::parse_str(resource["id"].as_str().unwrap()).unwrap();
        let team = Uuid::now_v7();
        let path = format!("/api/organizations/{organization}/teams/commands");
        h.write(Method::POST, &path, &cookie, json!({"request_id":team,"command":{"kind":"create","name":"Managed","description":"","visibility":"closed"}})).await.error_for_status().unwrap();
        Self {
            h,
            organization,
            owner,
            owner_user,
            outsider,
            outsider_user,
            cookie,
            group,
            team,
        }
    }

    pub(super) async fn capture(&self) -> OwnerRequest {
        let request = OwnerRequest {
            actor: self.owner,
            team: self.team,
            request_id: Uuid::now_v7(),
            version: 1,
            change: membership::OwnerChange::Link {
                group: self.group,
                enrollment: membership::Enrollment::EnrollMembers,
            },
        };
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::COOKIE, self.cookie.parse().unwrap());
        let auth = self.h.server.auth.as_ref().unwrap();
        let principal = auth.principal(&headers).await;
        let (identity, account_revision) = auth.verified_owner_account(&principal).await.unwrap();
        let stamp = self
            .h
            .server
            .cells()
            .unwrap()
            .query::<membership::CaptureOwnerConsent>(
                Address::Organization(self.organization),
                None,
                request.clone(),
            )
            .await
            .unwrap()
            .output
            .unwrap();
        let consent = OwnerConsent {
            request_id: request.request_id,
            actor: request.actor,
            identity,
            member_version: stamp.member_version,
            membership_epoch: stamp.membership_epoch,
            account_revision,
        };
        Issuer::new(&self.h.server)
            .unwrap()
            .capture_configuration(self.organization, request.clone(), consent)
            .await
            .unwrap();
        request
    }

    pub(super) async fn active(&self) -> bool {
        self.h
            .server
            .cells()
            .unwrap()
            .query::<GetMember>(
                Address::Organization(self.organization),
                None,
                MemberKey {
                    actor: self.owner,
                    member: self.outsider,
                },
            )
            .await
            .unwrap()
            .output
            .is_some_and(|member| member.active)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn owner_offboarding_covers_pending_consent_even_when_owner_is_absent_from_group() {
    for admitted in [false, true] {
        let f = Fixture::new().await;
        let request = f.capture().await;
        if admitted {
            let state = Issuer::new(&f.h.server)
                .unwrap()
                .auth
                .scim_snapshot()
                .await
                .unwrap()
                .0;
            let work = state.groups[&f.group].work.as_ref().unwrap();
            let selected = &work.targets[0];
            let input = work.input(selected).unwrap();
            let captured = input.clone();
            let server = f.h.server.clone();
            let group = f.group;
            let through = work.through;
            let target = selected.target;
            crate::server::organization_membership::project(
                &f.h.server,
                f.organization,
                input,
                move || async move {
                    Issuer::new(&server)
                        .map_err(|_| app::Error::CellUnavailable)?
                        .admit(group, through, target, &captured)
                        .await
                },
            )
            .await
            .unwrap();
        }
        let path = format!("/Users/{}", f.owner_user);
        let disabled = scim(&f.h, Method::PATCH, &path, json!({"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"replace","path":"active","value":false}]})).await;
        assert!(
            disabled.status().is_success()
                || disabled.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
        );
        for _ in 0..4 {
            crate::auth::scim::reconcile_pending(&f.h.server).await;
        }
        let state = Issuer::new(&f.h.server)
            .unwrap()
            .auth
            .scim_snapshot()
            .await
            .unwrap()
            .0;
        let settled = state.users[&f.owner_user].work.is_none()
            && state.users[&f.owner_user].negative.is_none();
        let receipt =
            f.h.server
                .cells()
                .unwrap()
                .query::<membership::OwnerRequestStatus>(
                    Address::Organization(f.organization),
                    None,
                    request,
                )
                .await
                .unwrap()
                .output;
        let active = f.active().await;
        let fenced =
            f.h.server
                .auth
                .as_ref()
                .unwrap()
                .account_state("alice-id")
                .await
                .unwrap()
                .suspended;
        let pending =
            f.h.server
                .catalog()
                .unwrap()
                .load()
                .await
                .unwrap()
                .0
                .pending_membership_changes
                .contains_key(&f.organization);
        f.h.close().await;
        assert!(settled && fenced && !pending);
        assert_eq!(active, admitted);
        assert!(
            matches!(receipt, membership::OwnerRequestState::Saved(value) if match value.as_ref() {
                membership::OwnerOutcome::Admitted { complete, .. } => admitted && *complete,
                membership::OwnerOutcome::NoEffect { reason: membership::NoEffectReason::AccountFenced { .. }, .. } => !admitted,
                _ => false,
            })
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_and_recreating_provider_group_does_not_revive_retired_consent() {
    let f = Fixture::new().await;
    let original = f.capture().await;
    for _ in 0..2 {
        crate::auth::scim::reconcile_pending(&f.h.server).await;
    }
    let enrolled = f.active().await;
    let path = format!("/Groups/{}", f.group);
    let deleted = scim(&f.h, Method::DELETE, &path, Value::Null).await;
    assert!(
        deleted.status().is_success()
            || deleted.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    for _ in 0..2 {
        crate::auth::scim::reconcile_pending(&f.h.server).await;
    }
    let retired = !f.active().await;
    let state = Issuer::new(&f.h.server)
        .unwrap()
        .auth
        .scim_snapshot()
        .await
        .unwrap()
        .0;
    let mut group = state.groups[&f.group].resource.clone();
    group.deleted = false;
    group.revision += 1;
    group.members.insert(f.outsider_user);
    Issuer::new(&f.h.server)
        .unwrap()
        .change_group(|groups| {
            groups.insert(f.group, group.clone());
            Ok(f.group)
        })
        .await
        .unwrap();
    for _ in 0..2 {
        crate::auth::scim::reconcile_pending(&f.h.server).await;
    }
    let revived = f.active().await;
    let current = Issuer::new(&f.h.server)
        .unwrap()
        .auth
        .scim_snapshot()
        .await
        .unwrap()
        .0
        .groups[&f.group]
        .links
        .len();
    let replay =
        f.h.server
            .cells()
            .unwrap()
            .query::<membership::OwnerRequestStatus>(
                Address::Organization(f.organization),
                None,
                original,
            )
            .await
            .unwrap()
            .output;
    f.h.close().await;
    assert!(enrolled && retired && !revived && current == 0);
    assert!(
        matches!(replay, membership::OwnerRequestState::Saved(saved) if matches!(saved.as_ref(), membership::OwnerOutcome::Admitted { complete: true, .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn thousand_person_projection_and_user_retirement_continue_without_another_provider_request()
{
    let f = Fixture::new().await;
    let mut members = vec![f.outsider_user];
    for n in 0..999 {
        members.push(user(&f.h, &format!("managed-{n}")).await);
    }
    let path = format!("/Groups/{}", f.group);
    let selected = scim(&f.h, Method::PUT, &path, json!({"schemas":[crate::auth::scim::groups::GROUP],"displayName":"Managed outsiders","members":members.iter().map(|id| json!({"value":id})).collect::<Vec<_>>()})).await.error_for_status().unwrap();
    let provider_etag = selected.headers()[header::ETAG].clone();
    let request = f.capture().await;
    crate::auth::scim::reconcile_pending(&f.h.server).await;
    let pending = Issuer::new(&f.h.server)
        .unwrap()
        .auth
        .scim_snapshot()
        .await
        .unwrap()
        .0;
    let initial_work = pending.groups[&f.group].work.as_ref().unwrap();
    assert_eq!(initial_work.people.len(), 1000);
    assert!(initial_work.targets[0].after.is_some());
    for _ in 0..4 {
        crate::auth::scim::reconcile_pending(&f.h.server).await;
    }
    let enrolled = f.active().await;
    let receipt =
        f.h.server
            .cells()
            .unwrap()
            .query::<membership::OwnerRequestStatus>(
                Address::Organization(f.organization),
                None,
                request,
            )
            .await
            .unwrap()
            .output;
    let user_path = format!("/Users/{}", f.outsider_user);
    let disabled = scim(&f.h, Method::PATCH, &user_path, json!({"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"replace","path":"active","value":false}]})).await;
    assert_eq!(disabled.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let immediately_fenced =
        f.h.server
            .auth
            .as_ref()
            .unwrap()
            .account_state("outsider-id")
            .await
            .unwrap()
            .suspended;
    let before_restart = Issuer::new(&f.h.server)
        .unwrap()
        .auth
        .scim_snapshot()
        .await
        .unwrap()
        .0;
    assert!(before_restart.users[&f.outsider_user].work.is_some());
    // Each fresh worker reads only the durable source; no SCIM GET/PATCH drives it.
    for _ in 0..8 {
        crate::auth::scim::reconcile_pending(&f.h.server).await;
    }
    let finished = Issuer::new(&f.h.server)
        .unwrap()
        .auth
        .scim_snapshot()
        .await
        .unwrap()
        .0;
    let retired = !f.active().await;
    let unchanged_etag =
        scim(&f.h, Method::GET, &path, Value::Null).await.headers()[header::ETAG].clone();
    let journal_empty =
        !f.h.server
            .catalog()
            .unwrap()
            .load()
            .await
            .unwrap()
            .0
            .pending_membership_changes
            .contains_key(&f.organization);
    f.h.close().await;
    assert!(enrolled && immediately_fenced && retired && journal_empty);
    assert!(
        matches!(receipt, membership::OwnerRequestState::Saved(saved) if matches!(saved.as_ref(), membership::OwnerOutcome::Admitted { complete: true, .. }))
    );
    assert!(finished.users[&f.outsider_user].work.is_none());
    assert_eq!(unchanged_etag, provider_etag);
}

#[tokio::test(flavor = "multi_thread")]
async fn original_consent_and_pending_nonces_are_organization_scoped() {
    let f = Fixture::new().await;
    let resource: Value = scim(
        &f.h,
        Method::POST,
        "/Groups",
        json!({"schemas":[crate::auth::scim::groups::GROUP],"displayName":"Other organization"}),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let group = Uuid::parse_str(resource["id"].as_str().unwrap()).unwrap();
    let request = f.capture().await;
    let issuer = Issuer::new(&f.h.server).unwrap();
    let first = issuer
        .original_consent(f.organization, &request)
        .await
        .unwrap()
        .unwrap();
    let other_organization = Uuid::now_v7();
    let absent = issuer
        .original_consent(other_organization, &request)
        .await
        .unwrap();
    let mut other_request = request.clone();
    other_request.change = membership::OwnerChange::Link {
        group,
        enrollment: membership::Enrollment::EnrollMembers,
    };
    let mut other_consent = first.clone();
    other_consent.member_version += 1;
    issuer
        .capture_configuration(
            other_organization,
            other_request.clone(),
            other_consent.clone(),
        )
        .await
        .unwrap();
    let original = issuer
        .original_consent(f.organization, &request)
        .await
        .unwrap();
    let other = issuer
        .original_consent(other_organization, &other_request)
        .await
        .unwrap();
    f.h.close().await;
    assert!(absent.is_none());
    assert_eq!(original, Some(first));
    assert_eq!(other, Some(other_consent));
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_preparation_retains_uncommitted_consent_for_explicit_no_execution_review() {
    use crate::cells::organization::membership::{OwnerRequestState, OwnerRequestStatus};
    let f = Fixture::new().await;
    let issuer = Issuer::new(&f.h.server).unwrap();
    let (current, etag) = issuer.auth.scim_snapshot().await.unwrap();
    let generation = Uuid::now_v7();
    let users = Bytes::from(serde_json::to_vec(&json!({
        "users":current.users.iter().map(|(id,row)| (*id, row.resource.clone())).collect::<BTreeMap<_,_>>(),
        "pending":null
    })).unwrap());
    let mut group = serde_json::to_value(&current.groups[&f.group].resource).unwrap();
    group["links"] = json!([]);
    let pending = json!({"group":f.group,"edit":[
        {"target":{"organization":f.organization,"team":f.team},"generation":generation},
        {"kind":"link","actor":f.owner,"version":1}
    ]});
    let groups = Bytes::from(
        serde_json::to_vec(&json!({"groups":{f.group.to_string():group},"pending":pending}))
            .unwrap(),
    );
    issuer
        .auth
        .state
        .store
        .update(
            &issuer.auth.scim_path("directory"),
            users.clone(),
            etag.unwrap(),
        )
        .await
        .unwrap();
    issuer
        .auth
        .state
        .store
        .create_strict(&issuer.auth.scim_path("groups"), groups.clone())
        .await
        .unwrap();
    assert!(issuer.users().await.is_err());
    issuer.prepare(preparation::Prepare::Begin).await.unwrap();
    assert!(issuer.users().await.is_err());
    let status = issuer
        .prepare(preparation::Prepare::Continue)
        .await
        .unwrap();
    let status = serde_json::to_value(status).unwrap();
    assert_eq!(status["ready"], false);
    let digest = status["review"][0]["digest"].as_str().unwrap().to_owned();
    let restored = Issuer::new(&f.h.server).unwrap();
    let (snapshot, _) = restored.auth.scim_snapshot().await.unwrap();
    let evidence = snapshot.evidence.as_ref().unwrap();
    let (saved_users, _) = restored
        .auth
        .state
        .store
        .get_with_etag_bounded(
            &Path::from(evidence.users.key.clone()),
            SECTION_BYTES as u64,
        )
        .await
        .unwrap();
    let (saved_groups, _) = restored
        .auth
        .state
        .store
        .get_with_etag_bounded(
            &Path::from(evidence.groups.as_ref().unwrap().key.clone()),
            SECTION_BYTES as u64,
        )
        .await
        .unwrap();
    let ready = restored
        .prepare(preparation::Prepare::Seal {
            group: f.group,
            organization: f.organization,
            team: f.team,
            generation,
            digest,
        })
        .await
        .unwrap();
    let request = OwnerRequest {
        actor: f.owner,
        team: f.team,
        request_id: generation,
        version: 1,
        change: membership::OwnerChange::Link {
            group: f.group,
            enrollment: membership::Enrollment::ExistingMembers,
        },
    };
    let receipt =
        f.h.server
            .cells()
            .unwrap()
            .query::<OwnerRequestStatus>(Address::Organization(f.organization), None, request)
            .await
            .unwrap()
            .output;
    let native =
        f.h.server
            .cells()
            .unwrap()
            .query::<membership::InspectProjection>(
                Address::Organization(f.organization),
                None,
                membership::ProjectionKey {
                    team: f.team,
                    generation,
                },
            )
            .await
            .unwrap()
            .output;
    let ready = serde_json::to_value(ready).unwrap();
    f.h.close().await;
    assert_eq!(saved_users, users);
    assert_eq!(saved_groups, groups);
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["review"][0]["sealed"], true);
    assert!(matches!(receipt, OwnerRequestState::Missing));
    assert!(!native.known && native.current.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_targets_in_other_groups_do_not_starve_a_healthy_target_suffix() {
    let f = Fixture::new().await;
    f.capture().await;
    let issuer = Issuer::new(&f.h.server).unwrap();
    let (mut snapshot, etag) = issuer.auth.scim_snapshot().await.unwrap();
    let group = snapshot.groups.get_mut(&f.group).unwrap();
    let healthy = group.work.as_ref().unwrap().targets[0].clone();
    let mut unavailable = healthy.clone();
    unavailable.target.organization = Uuid::from_u128(1);
    group.work.as_mut().unwrap().targets.push(unavailable);
    group
        .work
        .as_mut()
        .unwrap()
        .targets
        .sort_by_key(|row| row.target);
    let other_id = Uuid::max();
    let mut other = group.clone();
    other.resource.id = other_id;
    for link in &mut other.links {
        link.organization = Uuid::max();
        let intent = link.intent.as_mut().unwrap();
        intent.binding.group = other_id;
        let membership::OwnerChange::Link { group, .. } = &mut intent.request.change else {
            panic!("link required")
        };
        *group = other_id;
    }
    let mut higher = healthy.clone();
    higher.target.organization = Uuid::max();
    higher.binding.group = other_id;
    other.work.as_mut().unwrap().targets = vec![higher];
    snapshot.groups.insert(other_id, other);
    snapshot.scheduler = Scheduler::default();
    assert!(
        issuer
            .auth
            .save_scim_snapshot(&mut snapshot, etag)
            .await
            .unwrap()
    );
    for _ in 0..4 {
        crate::auth::scim::reconcile_pending(&f.h.server).await;
    }
    let state = issuer.auth.scim_snapshot().await.unwrap().0;
    let original = state.groups[&f.group].work.as_ref().unwrap();
    let healthy_finished = original
        .targets
        .iter()
        .find(|row| row.target == healthy.target)
        .unwrap()
        .outcome
        .is_some();
    let unavailable_pending = original
        .targets
        .iter()
        .any(|row| row.target.organization == Uuid::from_u128(1) && row.outcome.is_none());
    let other_pending = state.groups[&other_id].work.as_ref().unwrap().targets[0]
        .outcome
        .is_none();
    let enrolled = f.active().await;
    f.h.close().await;
    assert!(healthy_finished && enrolled);
    assert!(unavailable_pending && other_pending);
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_group_before_owner_admission_never_enrolls_its_captured_roster() {
    let f = Fixture::new().await;
    let request = f.capture().await;
    let deleted = scim(
        &f.h,
        Method::DELETE,
        &format!("/Groups/{}", f.group),
        Value::Null,
    )
    .await;
    assert!(
        deleted.status().is_success()
            || deleted.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    for _ in 0..4 {
        crate::auth::scim::reconcile_pending(&f.h.server).await;
    }
    let snapshot = Issuer::new(&f.h.server)
        .unwrap()
        .auth
        .scim_snapshot()
        .await
        .unwrap()
        .0;
    let group = &snapshot.groups[&f.group];
    let complete = group.resource.deleted
        && group.work.is_none()
        && group.demand.is_none()
        && group.links.is_empty();
    let cells = f.h.server.cells().unwrap();
    let receipt = cells
        .query::<membership::OwnerRequestStatus>(
            Address::Organization(f.organization),
            None,
            request.clone(),
        )
        .await
        .unwrap()
        .output;
    let projection = cells
        .query::<membership::InspectProjection>(
            Address::Organization(f.organization),
            None,
            membership::ProjectionKey {
                team: f.team,
                generation: request.request_id,
            },
        )
        .await
        .unwrap()
        .output;
    let enrolled = f.active().await;
    let pending =
        f.h.server
            .catalog()
            .unwrap()
            .load()
            .await
            .unwrap()
            .0
            .pending_membership_changes
            .contains_key(&f.organization);
    f.h.close().await;
    assert!(complete && !enrolled && !pending && !projection.known && projection.current.is_none());
    assert!(
        matches!(receipt, membership::OwnerRequestState::Saved(value) if matches!(value.as_ref(), membership::OwnerOutcome::NoEffect { reason:membership::NoEffectReason::SourceSuperseded { .. }, .. }))
    );
}
