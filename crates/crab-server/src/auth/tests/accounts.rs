use crate::auth::{
    AuthError,
    accounts::{Managed, ManagedProof},
};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
async fn managed_proof_never_acknowledges_a_different_lifecycle_revision() {
    let auth = super::shared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    let id = Uuid::now_v7();
    let active = Managed {
        id,
        version: 1,
        active: true,
    };
    let first = auth.apply_managed("managed", active).await.unwrap();
    let retired = Managed {
        id,
        version: 2,
        active: false,
    };
    let proof = auth.apply_managed("managed", retired).await.unwrap();
    let ManagedProof::Exact {
        account_revision: retired_revision,
        ..
    } = proof
    else {
        panic!("expected exact retirement");
    };
    let ManagedProof::Exact {
        account_revision: active_revision,
        ..
    } = first
    else {
        panic!("expected exact activation");
    };
    assert!(retired_revision > active_revision);
    assert_eq!(auth.apply_managed("managed", retired).await.unwrap(), proof);
    assert_eq!(
        auth.apply_managed("managed", active).await.unwrap(),
        ManagedProof::InactiveCoverage {
            id,
            requested_version: 1,
            applied_version: 2,
            account_revision: retired_revision,
        }
    );
    assert!(matches!(
        auth.apply_managed(
            "managed",
            Managed {
                active: true,
                ..retired
            }
        )
        .await,
        Err(AuthError::AccountChanged)
    ));
    super::drain_account_audit(&auth).await;
    auth.apply_managed(
        "managed",
        Managed {
            version: 3,
            active: true,
            ..retired
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        auth.apply_managed("managed", retired).await,
        Err(AuthError::AccountChanged)
    ));
    auth.apply_managed(
        "managed",
        Managed {
            version: 4,
            active: false,
            ..retired
        },
    )
    .await
    .unwrap();
    assert!(auth.account_state("managed").await.unwrap().suspended);
}

#[tokio::test]
async fn exact_managed_application_preserves_an_independent_operator_hold() {
    let auth = super::shared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    let held = auth
        .set_account_suspended([1; 32], "managed", 0, true)
        .await
        .unwrap();
    super::drain_account_audit(&auth).await;
    let proof = auth
        .apply_managed(
            "managed",
            Managed {
                id: Uuid::now_v7(),
                version: 1,
                active: true,
            },
        )
        .await
        .unwrap();
    let current = auth.account_state("managed").await.unwrap();
    assert!(current.suspended);
    let ManagedProof::Exact {
        account_revision, ..
    } = proof
    else {
        panic!("expected exact application");
    };
    assert!(account_revision > held.revision);
    assert_eq!(account_revision, current.revision);
}
