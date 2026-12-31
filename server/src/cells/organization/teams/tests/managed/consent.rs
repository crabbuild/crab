use super::*;
use crate::cells::organization::membership::{
    self, OwnerChange, OwnerRequest, OwnerRequestState, ProjectionOrigin,
};

fn request(input: &sync::SyncInput) -> OwnerRequest {
    let ProjectionOrigin::Owner { consent, .. } = &input.origin else {
        panic!("Owner fixture required");
    };
    let sync::SyncAction::Link { actor, version } = input.action else {
        panic!("link fixture required");
    };
    OwnerRequest {
        actor,
        team: input.team,
        request_id: consent.request_id,
        version,
        change: OwnerChange::Link {
            group: input.binding.group,
            enrollment: input.binding.enrollment,
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn permanent_owner_receipt_is_historical_and_cannot_cross_request_families() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let team = create(&f, f.owner, "Consent", Visibility::Closed).await;
    let person = Uuid::now_v7();
    let input = link(&f, team, Enrollment::EnrollMembers, vec![person]);
    let original = request(&input);
    let missing =
        read::<membership::OwnerRequestStatus>(&client, f.organization, original.clone()).await;
    sync_all(&f, input.clone()).await;
    let first =
        read::<membership::OwnerRequestStatus>(&client, f.organization, original.clone()).await;
    sync_all(&f, refresh(&input, 2, Vec::new())).await;
    let replay =
        read::<membership::OwnerRequestStatus>(&client, f.organization, original.clone()).await;
    let mut changed = original.clone();
    changed.actor = f.bob;
    let wrong_actor =
        read::<membership::OwnerRequestStatus>(&client, f.organization, changed).await;
    let mut changed = original.clone();
    changed.version += 1;
    let wrong_body = read::<membership::OwnerRequestStatus>(&client, f.organization, changed).await;
    let cancellation = write::<Cancel>(
        &client,
        f.organization,
        Request {
            actor: f.owner,
            request_id: original.request_id,
            command: Command::Delete {
                team,
                version: 1,
                hierarchy_version: None,
            },
        },
    )
    .await;
    let state = member_state(&f, person).await;
    fixtures::close(&f.server).await;
    assert_eq!(missing, OwnerRequestState::Missing);
    assert!(matches!(&first, OwnerRequestState::Saved(_)));
    assert_eq!(first, replay);
    assert_eq!(wrong_actor, OwnerRequestState::SubmissionConflict);
    assert_eq!(wrong_body, OwnerRequestState::SubmissionConflict);
    assert_eq!(cancellation, Outcome::SubmissionConflict);
    assert!(state.is_some_and(|member| !member.active));
}

#[tokio::test(flavor = "multi_thread")]
async fn captured_owner_incarnation_is_checked_before_any_native_enrollment() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let team = create(&f, f.owner, "Original Owner", Visibility::Closed).await;
    let person = Uuid::now_v7();
    let mut input = link(&f, team, Enrollment::EnrollMembers, vec![person]);
    let original = request(&input);
    let captured =
        read::<membership::CaptureOwnerConsent>(&client, f.organization, original.clone())
            .await
            .unwrap();
    let ProjectionOrigin::Owner { consent, .. } = &mut input.origin else {
        unreachable!();
    };
    consent.member_version = captured.member_version + 1;
    let outcome = write::<sync::SyncGroup>(&client, f.organization, input).await;
    let receipt = read::<membership::OwnerRequestStatus>(&client, f.organization, original).await;
    let state = member_state(&f, person).await;
    fixtures::close(&f.server).await;
    assert_eq!(outcome.outcome, sync::SyncOutcome::Stale);
    assert_eq!(receipt, OwnerRequestState::Missing);
    assert!(state.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_team_request_can_close_without_fabricating_positive_consent() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let team = create(&f, f.owner, "Before", Visibility::Closed).await;
    let outsider = Uuid::now_v7();
    let original = link(&f, team, Enrollment::EnrollMembers, vec![outsider]);
    let request = request(&original);
    let edited = write::<Change>(
        &client,
        f.organization,
        Request {
            actor: f.owner,
            request_id: Uuid::now_v7(),
            command: Command::Edit {
                team,
                version: 1,
                name: "After".into(),
                description: String::new(),
                visibility: Visibility::Closed,
            },
        },
    )
    .await;
    let terminal = write::<membership::FinishOwnerNoEffect>(
        &client,
        f.organization,
        membership::NoEffect::Uncaptured {
            request: request.clone(),
        },
    )
    .await;
    let late = write::<sync::SyncGroup>(&client, f.organization, original).await;
    let receipt = read::<membership::OwnerRequestStatus>(&client, f.organization, request).await;
    let enrolled = member_state(&f, outsider).await;
    fixtures::close(&f.server).await;
    assert_eq!(edited, Outcome::Applied { id: team });
    assert_eq!(terminal, receipt);
    assert!(
        matches!(receipt, membership::OwnerRequestState::Saved(value) if matches!(value.as_ref(), membership::OwnerOutcome::NoConsent { authority: membership::NoConsentAuthority::TeamChanged { version: Some(2) } }))
    );
    assert_eq!(late.outcome, sync::SyncOutcome::Stale);
    assert!(enrolled.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn unadmitted_request_cannot_borrow_a_later_owner_incarnation() {
    use crate::cells::organization::{ChangeMember, MemberChange};
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let team = create(&f, f.owner, "Original consent", Visibility::Closed).await;
    let outsider = Uuid::now_v7();
    let mut input = link(&f, team, Enrollment::EnrollMembers, vec![outsider]);
    let request = request(&input);
    let promoted = write::<ChangeMember>(
        &client,
        f.organization,
        MemberChange {
            request_id: Uuid::now_v7(),
            actor: f.owner,
            member: f.bob,
            version: 1,
            role: Some(OrganizationRole::Owner),
        },
    )
    .await;
    assert!(matches!(promoted, ChangeOutcome::Applied(_)));
    let demoted = write::<ChangeMember>(
        &client,
        f.organization,
        MemberChange {
            request_id: Uuid::now_v7(),
            actor: f.owner,
            member: f.owner,
            version: 1,
            role: Some(OrganizationRole::Member),
        },
    )
    .await;
    assert!(matches!(demoted, ChangeOutcome::Applied(_)));
    let unavailable =
        read::<membership::CaptureOwnerConsent>(&client, f.organization, request.clone()).await;
    let terminal = write::<membership::FinishOwnerNoEffect>(
        &client,
        f.organization,
        membership::NoEffect::Uncaptured {
            request: request.clone(),
        },
    )
    .await;
    let promoted_again = write::<ChangeMember>(
        &client,
        f.organization,
        MemberChange {
            request_id: Uuid::now_v7(),
            actor: f.bob,
            member: f.owner,
            version: 2,
            role: Some(OrganizationRole::Owner),
        },
    )
    .await;
    assert!(matches!(promoted_again, ChangeOutcome::Applied(_)));
    let fresh = read::<membership::CaptureOwnerConsent>(&client, f.organization, request.clone())
        .await
        .unwrap();
    let ProjectionOrigin::Owner { consent, .. } = &mut input.origin else {
        panic!("owner required")
    };
    consent.member_version = fresh.member_version;
    consent.membership_epoch = fresh.membership_epoch;
    let late = write::<sync::SyncGroup>(&client, f.organization, input).await;
    let replay = read::<membership::OwnerRequestStatus>(&client, f.organization, request).await;
    let enrolled = member_state(&f, outsider).await;
    fixtures::close(&f.server).await;
    assert!(unavailable.is_none());
    assert_eq!(fresh.member_version, 3);
    assert_eq!(terminal, replay);
    assert!(
        matches!(terminal, OwnerRequestState::Saved(value) if matches!(value.as_ref(), membership::OwnerOutcome::NoConsent { authority: membership::NoConsentAuthority::OwnerUnavailable { member_version: 2 } }))
    );
    assert_eq!(late.outcome, sync::SyncOutcome::Stale);
    assert!(enrolled.is_none());
}
