use super::{super::*, fixture::Fixture};
use crate::{app::mutation_identity, cells::Address};
use authorizations::{
    AuthorizeSession, CheckSessionAuthorization, Decision, GetAuthorizationResult, Outcome,
    ResultQuery, SessionAuthorization,
};

async fn checked(f: &Fixture, input: &authorizations::AuthorizeSessionInput) -> Decision {
    f.client
        .query::<CheckSessionAuthorization>(
            Address::Tenant(f.tenant),
            None,
            SessionAuthorization {
                actor: input.actor,
                parent: input.candidate.parent.clone(),
                authorization: input.candidate.authorization,
            },
        )
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn member_reapproval_and_tenant_reenable_require_new_authorization_pins() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let old = f.input(f.candidate().await);
    let transport = mutation_identity().unwrap();
    f.client
        .command::<AuthorizeSession>(target, transport, old.clone())
        .await
        .unwrap();
    let pending = f.input(f.candidate().await);
    f.write::<SetAccount>(AccountChange {
        actor: f.alice,
        account: f.bob,
        expected_version: 1,
        active: true,
        administrator: true,
    })
    .await;
    f.write::<SetAccount>(AccountChange {
        actor: f.bob,
        account: f.alice,
        expected_version: 1,
        active: false,
        administrator: false,
    })
    .await;
    assert_eq!(checked(&f, &old).await, Decision::Ineligible);
    let fact = f
        .client
        .query::<GetAuthorizationResult>(
            target,
            None,
            ResultQuery {
                actor: f.alice,
                account: f.alice,
                request: old.candidate.request,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(fact.id, old.candidate.authorization);
    f.write::<SetAccount>(AccountChange {
        actor: f.bob,
        account: f.alice,
        expected_version: 2,
        active: true,
        administrator: true,
    })
    .await;
    assert_eq!(checked(&f, &old).await, Decision::SsoRequired);
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, transport, old.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, mutation_identity().unwrap(), pending)
            .await,
        Err(Error::AccessDenied)
    ));
    let fresh = f.input(f.candidate().await);
    assert_eq!(
        fresh.candidate.member.incarnation,
        old.candidate.member.incarnation + 1
    );
    assert!(matches!(
        f.write::<AuthorizeSession>(fresh.clone()).await,
        Outcome::Applied(_)
    ));
    for enabled in [false, true] {
        let tenant = f
            .client
            .query::<Get>(target, None, Caller { actor: f.bob })
            .await
            .unwrap()
            .output
            .unwrap();
        assert!(matches!(
            f.write::<availability::Set>(availability::ChangeAvailability {
                actor: f.bob,
                expected_revision: tenant.revision,
                enabled,
                reason: "Exercise explicit tenant stop and recovery".into(),
            })
            .await,
            Change::Applied(_)
        ));
        assert_eq!(
            checked(&f, &fresh).await,
            if enabled {
                Decision::SsoRequired
            } else {
                Decision::Ineligible
            }
        );
    }
    let reenabled = f.input(f.candidate().await);
    assert_ne!(
        reenabled.candidate.availability_revision,
        fresh.candidate.availability_revision
    );
    assert!(matches!(
        f.write::<AuthorizeSession>(reenabled.clone()).await,
        Outcome::Applied(_)
    ));
    assert!(matches!(
        checked(&f, &reenabled).await,
        Decision::Authorized { .. }
    ));
    assert_eq!(checked(&f, &fresh).await, Decision::SsoRequired);
    f.close().await;
}
