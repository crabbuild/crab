use super::{super::*, fixture::Fixture};
use crate::cells::Address;
use authorizations::{
    AuthorizeSession, CheckSessionAuthorization, Decision, GetSessionAuthorization, Outcome,
    SessionAuthorization, SessionKey,
};

#[tokio::test(flavor = "multi_thread")]
async fn initial_lookup_selects_current_proof_while_late_checks_cannot_adopt_its_successor() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let key = SessionKey {
        actor: f.alice,
        parent: f.parent.clone(),
    };
    assert!(
        f.client
            .query::<GetSessionAuthorization>(target, None, key.clone())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let first = f.input(f.candidate().await);
    let Outcome::Applied(summary) = f.write::<AuthorizeSession>(first).await else {
        panic!("First proof did not issue")
    };
    let admitted = f
        .client
        .query::<GetSessionAuthorization>(target, None, key.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(admitted.request_id, summary.request);
    assert_eq!(admitted.revocation_revision, summary.revocation_revision);
    let admitted = admitted.authorization;
    assert_eq!(admitted.authorization, summary.id);
    assert_eq!(admitted.revision, summary.revision);
    assert_eq!(admitted.expires_at, summary.expires_at);
    assert_eq!(admitted.binding, f.binding);
    let mut other_parent = key.clone();
    other_parent.parent.key = [101; 32];
    other_parent.parent.digest = [102; 32];
    assert!(
        f.client
            .query::<GetSessionAuthorization>(target, None, other_parent)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let mut wrong_parent = key.clone();
    wrong_parent.parent.digest = [103; 32];
    assert!(
        f.client
            .query::<GetSessionAuthorization>(target, None, wrong_parent)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let second = f.input(f.candidate().await);
    f.write::<AuthorizeSession>(second.clone()).await;
    let current = f
        .client
        .query::<GetSessionAuthorization>(target, None, key.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(current.request_id, second.candidate.request);
    let revocation_revision = current.revocation_revision;
    let current = current.authorization;
    assert_eq!(current.authorization, second.candidate.authorization);
    assert_eq!(current.revision, admitted.revision + 1);
    assert_eq!(
        f.client
            .query::<CheckSessionAuthorization>(
                target,
                None,
                SessionAuthorization {
                    actor: f.alice,
                    parent: f.parent.clone(),
                    authorization: admitted.authorization,
                }
            )
            .await
            .unwrap()
            .output,
        Decision::SsoRequired
    );
    let late = f
        .client
        .query::<CheckSessionAuthorization>(
            target,
            None,
            SessionAuthorization {
                actor: f.alice,
                parent: f.parent.clone(),
                authorization: current.authorization,
            },
        )
        .await
        .unwrap()
        .output;
    assert!(
        matches!(late, Decision::Authorized { authorization, revision, .. }
        if authorization == current.authorization && revision == current.revision)
    );
    f.write::<authorizations::RevokeAuthorization>(authorizations::RevokeAuthorizationInput {
        actor: f.alice,
        authorization: current.authorization,
        expected_version: revocation_revision,
        reason: "Remove the selected session proof".into(),
    })
    .await;
    assert!(
        f.client
            .query::<GetSessionAuthorization>(target, None, key)
            .await
            .unwrap()
            .output
            .is_none()
    );
    f.close().await;
}
