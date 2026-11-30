use super::{
    super::*,
    fixture::{DAY, Fixture, read_at},
};
use crate::{app::mutation_identity, cells::Address};
use personal::{
    AdministratorRevokeInput, RevokeCredentialAuthorization,
    RevokeCredentialAuthorizationAsAdministrator, RevokeInput,
};

#[tokio::test]
async fn administrator_removal_rechecks_pins_before_replay_while_inactive_owners_can_still_remove()
{
    let f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let mut saved = Vec::new();
    for _ in 0..2 {
        saved.push(
            f.authorize(
                f.candidate(
                    f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() }),
                    RepositoryAccess::Write,
                    Fixture::now() + 7 * DAY,
                )
                .await,
            )
            .await,
        );
    }
    // Bob becomes a real second administrator before Alice's administration is
    // revoked. No private route can rely on the native own-removal exception.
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
    let input = AdministratorRevokeInput {
        actor: f.alice,
        authorization: saved[0].id,
        expected_version: 1,
        expected_operator_version: 1,
        expected_operator_incarnation: 1,
        reason: "Administrator retirement of exact personal approval".into(),
    };
    let envelope = mutation_identity().unwrap();
    let completed = f
        .client
        .command::<RevokeCredentialAuthorizationAsAdministrator>(target, envelope, input.clone())
        .await
        .unwrap();
    assert!(matches!(completed.output,Change::Applied(ref value) if value.revoked));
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
    assert!(matches!(
        f.client
            .command::<RevokeCredentialAuthorizationAsAdministrator>(
                target,
                envelope,
                input.clone()
            )
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(
        matches!(f.write::<RevokeCredentialAuthorization>(RevokeInput { actor:f.alice,
        authorization:saved[1].id,expected_version:1,
        reason:"Inactive owner may remove remaining own authority".into() }).await,
        Change::Applied(ref value) if value.revoked)
    );
    assert!(matches!(
        f.write::<SetAccount>(AccountChange {
            actor: f.bob,
            account: f.alice,
            expected_version: 2,
            active: true,
            administrator: true
        })
        .await,
        Change::Applied(_)
    ));
    let before = read_at::<Get>(&f.client, target, Caller { actor: f.bob })
        .await
        .unwrap();
    // Both transport recovery and a fresh envelope must reject the old operator
    // incarnation. Supplying new pins may recover only the original removal fact.
    for identity in [envelope, mutation_identity().unwrap()] {
        assert!(matches!(
            f.client
                .command::<RevokeCredentialAuthorizationAsAdministrator>(
                    target,
                    identity,
                    input.clone()
                )
                .await,
            Err(Error::AccessDenied)
        ));
    }
    let current = read_at::<GetAccount>(
        &f.client,
        target,
        AccountKey {
            actor: f.bob,
            account: f.alice,
        },
    )
    .await
    .unwrap();
    let mut refreshed = input;
    refreshed.expected_operator_version = current.version;
    refreshed.expected_operator_incarnation = current.incarnation;
    assert_eq!(
        f.write::<RevokeCredentialAuthorizationAsAdministrator>(refreshed)
            .await,
        completed.output
    );
    assert_eq!(
        read_at::<Get>(&f.client, target, Caller { actor: f.bob })
            .await
            .unwrap(),
        before
    );
    f.close().await;
}
