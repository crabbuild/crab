use super::{
    super::*,
    fixture::{DAY, Fixture, read_at},
};
use crate::{
    app::mutation_identity,
    cells::{Address, directory::GetDirectoryRevision},
};
use personal::{
    AuthorizeCredential, AuthorizeInput, CheckCredentialAuthorization, ExactCheck,
    GetCredentialAuthorizationResult, Outcome, ResultQuery, RevokeCredentialAuthorization,
    RevokeInput,
};

fn token() -> PersonalCredential {
    PersonalCredential::PersonalToken { id: Uuid::now_v7() }
}
fn input(candidate: CredentialCandidate) -> AuthorizeInput {
    AuthorizeInput {
        actor: candidate.credential.account,
        candidate,
        reason: "Approve the exact captured credential intent".into(),
    }
}
async fn exact(
    f: &Fixture,
    capture: CredentialCapture,
    authorization: Uuid,
) -> Option<personal::Reference> {
    read_at::<CheckCredentialAuthorization>(
        &f.client,
        Address::Tenant(f.tenant),
        ExactCheck {
            actor: f.alice,
            credential: capture,
            authorization,
        },
    )
    .await
}
async fn revoke(f: &Fixture, summary: &personal::Summary) {
    assert!(matches!(
        f.write::<RevokeCredentialAuthorization>(RevokeInput {
            actor: f.alice,
            authorization: summary.id,
            expected_version: summary.revocation_revision,
            reason: "Retire only the selected credential approval".into()
        })
        .await,
        Change::Applied(_)
    ));
}

#[tokio::test]
async fn exact_domain_recovery_converges_under_old_or_renewed_transport_without_reissuing_authority()
 {
    let f = Fixture::new().await;
    let capture = f.capture(token());
    let candidate = f
        .candidate(
            capture.clone(),
            RepositoryAccess::Write,
            Fixture::now() + 7 * DAY,
        )
        .await;
    let input = input(candidate);
    let target = Address::Tenant(f.tenant);
    let directory = read_at::<GetDirectoryRevision>(&f.client, Address::Directory, ()).await;
    let envelope = mutation_identity().unwrap();
    let committed = f
        .client
        .command::<AuthorizeCredential>(target, envelope, input.clone())
        .await
        .unwrap();
    let Outcome::Applied(summary) = &committed.output else {
        panic!("Credential approval did not issue")
    };
    assert!(
        read_at::<ValidateCredentialCandidate>(
            &f.client,
            target,
            CandidateCheck {
                actor: f.alice,
                candidate: input.candidate.clone()
            }
        )
        .await
    );
    let revision = read_at::<Get>(&f.client, target, Caller { actor: f.alice })
        .await
        .unwrap()
        .revision;
    assert_eq!(
        f.client
            .command::<AuthorizeCredential>(target, envelope, input.clone())
            .await
            .unwrap(),
        committed
    );
    assert_eq!(
        f.write::<AuthorizeCredential>(input.clone()).await,
        committed.output
    );
    assert_eq!(
        read_at::<Get>(&f.client, target, Caller { actor: f.alice })
            .await
            .unwrap()
            .revision,
        revision
    );
    assert_eq!(
        read_at::<GetDirectoryRevision>(&f.client, Address::Directory, ()).await,
        directory
    );
    let mut conflict = input.clone();
    conflict.reason = "A different semantic command under the same chosen request".into();
    assert!(matches!(
        f.client
            .command::<AuthorizeCredential>(target, mutation_identity().unwrap(), conflict)
            .await,
        Err(Error::RequestConflict)
    ));
    let selected = f.selected(capture).await.unwrap();
    assert_eq!(selected.authorization, summary.id);
    assert_eq!(selected.expires_at, input.candidate.expires_at);
    assert_eq!(selected.repository_ceiling, Some(RepositoryAccess::Write));
    let value = serde_json::to_value(
        read_at::<GetCredentialAuthorizationResult>(
            &f.client,
            target,
            ResultQuery {
                actor: f.alice,
                account: f.alice,
                request: summary.request,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    for name in [
        "parent",
        "binding",
        "runtime",
        "identity",
        "authority",
        "proof",
    ] {
        assert!(value.get(name).is_none());
    }
    f.close().await;
}

#[tokio::test]
async fn revoking_current_approval_fences_a_captured_successor_but_allows_new_explicit_approval() {
    let f = Fixture::new().await;
    let capture = f.capture(token());
    let first = f
        .authorize(
            f.candidate(
                capture.clone(),
                RepositoryAccess::Admin,
                Fixture::now() + 7 * DAY,
            )
            .await,
        )
        .await;
    let pending = input(
        f.candidate(
            capture.clone(),
            RepositoryAccess::Read,
            Fixture::now() + 7 * DAY,
        )
        .await,
    );
    let envelope = mutation_identity().unwrap();
    revoke(&f, &first).await;
    assert!(
        !read_at::<ValidateCredentialCandidate>(
            &f.client,
            Address::Tenant(f.tenant),
            CandidateCheck {
                actor: f.alice,
                candidate: pending.candidate.clone()
            }
        )
        .await
    );
    for transport in [envelope, mutation_identity().unwrap()] {
        assert!(matches!(
            f.client
                .command::<AuthorizeCredential>(
                    Address::Tenant(f.tenant),
                    transport,
                    pending.clone()
                )
                .await,
            Err(Error::AccessDenied)
        ));
    }
    assert!(f.selected(capture.clone()).await.is_none());
    assert!(
        read_at::<GetCredentialAuthorizationResult>(
            &f.client,
            Address::Tenant(f.tenant),
            ResultQuery {
                actor: f.alice,
                account: f.alice,
                request: pending.candidate.request
            }
        )
        .await
        .is_none()
    );
    let fresh = f
        .authorize(
            f.candidate(
                capture.clone(),
                RepositoryAccess::Read,
                Fixture::now() + 7 * DAY,
            )
            .await,
        )
        .await;
    assert_eq!(fresh.revision, first.revision + 2);
    assert_eq!(f.selected(capture).await.unwrap().authorization, fresh.id);
    f.close().await;
}

#[tokio::test]
async fn revoking_superseded_approval_preserves_current_authority_and_its_pending_successor() {
    let f = Fixture::new().await;
    let capture = f.capture(token());
    let first = f
        .authorize(
            f.candidate(
                capture.clone(),
                RepositoryAccess::Admin,
                Fixture::now() + 7 * DAY,
            )
            .await,
        )
        .await;
    let second = f
        .authorize(
            f.candidate(
                capture.clone(),
                RepositoryAccess::Write,
                Fixture::now() + 7 * DAY,
            )
            .await,
        )
        .await;
    let pending = f
        .candidate(
            capture.clone(),
            RepositoryAccess::Read,
            Fixture::now() + 7 * DAY,
        )
        .await;
    revoke(&f, &first).await;
    assert_eq!(
        f.selected(capture.clone()).await.unwrap().authorization,
        second.id
    );
    let third = f.authorize(pending).await;
    assert_eq!(third.revision, second.revision + 1);
    assert!(exact(&f, capture.clone(), second.id).await.is_none());
    assert_eq!(
        exact(&f, capture, third.id).await.unwrap().authorization,
        third.id
    );
    f.close().await;
}

#[tokio::test]
async fn replacement_record_and_family_keys_do_not_adopt_another_issuance_or_chosen_request() {
    let f = Fixture::new().await;
    let id = Uuid::now_v7();
    let capture = f.capture(PersonalCredential::PersonalToken { id });
    let first = f
        .authorize(
            f.candidate(
                capture.clone(),
                RepositoryAccess::Admin,
                Fixture::now() + 7 * DAY,
            )
            .await,
        )
        .await;
    let mut replacement = capture.clone();
    replacement.authority = [82; 32];
    assert!(f.selected(replacement.clone()).await.is_none());
    assert!(exact(&f, replacement.clone(), first.id).await.is_none());
    let second = f
        .authorize(
            f.candidate(
                replacement.clone(),
                RepositoryAccess::Read,
                Fixture::now() + 7 * DAY,
            )
            .await,
        )
        .await;
    assert!(f.selected(capture.clone()).await.is_none());
    assert_eq!(
        f.selected(replacement.clone()).await.unwrap().authorization,
        second.id
    );
    let mut s3 = f.capture(PersonalCredential::S3Key { id });
    s3.authority = [83; 32];
    assert!(f.selected(s3.clone()).await.is_none());
    let mut chosen = f
        .candidate(s3.clone(), RepositoryAccess::Read, Fixture::now() + 7 * DAY)
        .await;
    chosen.request = first.request;
    assert!(matches!(
        f.client
            .command::<AuthorizeCredential>(
                Address::Tenant(f.tenant),
                mutation_identity().unwrap(),
                input(chosen)
            )
            .await,
        Err(Error::AccessDenied)
    ));
    let s3_grant = f
        .authorize(
            f.candidate(s3.clone(), RepositoryAccess::Read, Fixture::now() + 7 * DAY)
                .await,
        )
        .await;
    assert_eq!(
        f.selected(replacement).await.unwrap().authorization,
        second.id
    );
    assert_eq!(f.selected(s3).await.unwrap().authorization, s3_grant.id);
    f.close().await;
}

#[tokio::test]
async fn known_self_result_survives_removal_but_other_accounts_cannot_inspect_or_replay() {
    let f = Fixture::new().await;
    let capture = f.capture(token());
    let original = input(
        f.candidate(
            capture.clone(),
            RepositoryAccess::Read,
            Fixture::now() + 7 * DAY,
        )
        .await,
    );
    let Outcome::Applied(summary) = f.write::<AuthorizeCredential>(original.clone()).await else {
        panic!("Credential approval did not issue")
    };
    let target = Address::Tenant(f.tenant);
    assert!(matches!(
        f.client
            .query::<GetCredentialAuthorizationResult>(
                target,
                None,
                ResultQuery {
                    actor: f.bob,
                    account: f.alice,
                    request: summary.request
                }
            )
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        f.write::<SetAccount>(AccountChange {
            actor: f.alice,
            account: f.bob,
            expected_version: 1,
            active: true,
            administrator: true
        })
        .await,
        Change::Applied(_)
    ));
    assert!(matches!(
        f.write::<SetAccount>(AccountChange {
            actor: f.bob,
            account: f.alice,
            expected_version: 1,
            active: false,
            administrator: false
        })
        .await,
        Change::Applied(_)
    ));
    let historical = read_at::<GetCredentialAuthorizationResult>(
        &f.client,
        target,
        ResultQuery {
            actor: f.alice,
            account: f.alice,
            request: summary.request,
        },
    )
    .await
    .unwrap();
    assert_eq!(historical.id, summary.id);
    assert!(f.selected(capture).await.is_none());
    assert!(matches!(
        f.client
            .command::<AuthorizeCredential>(target, mutation_identity().unwrap(), original)
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        f.write::<RevokeCredentialAuthorization>(RevokeInput {
            actor: f.alice,
            authorization: summary.id,
            expected_version: 1,
            reason: "Self removal never needs an active Tenant grant".into()
        })
        .await,
        Change::Applied(_)
    ));
    let page = read_at::<personal::ListCredentialAuthorizations>(
        &f.client,
        target,
        personal::ListQuery {
            actor: f.alice,
            account: f.alice,
            after: None,
        },
    )
    .await;
    assert_eq!(page.items.len(), 1);
    assert!(page.items[0].revoked);
    f.close().await;
}
