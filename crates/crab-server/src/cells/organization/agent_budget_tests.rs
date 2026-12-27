use super::*;
use crate::{
    app,
    cells::Address,
    tests::http::{Harness, organizations},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_repositories_share_the_organization_and_actor_ceilings() {
    let h = Harness::new(false).await;
    let (id, ..) = organizations::bootstrap(&h).await;
    let client = h.server.cells().unwrap();
    let send = async |bill: Bill| {
        client
            .command::<Bill>(
                Address::Organization(id),
                app::mutation_identity().unwrap(),
                bill,
            )
            .await
            .map(|r| r.output)
    };
    let request = |name: &str| Bill {
        key: Key {
            repository: Uuid::now_v7(),
            session: Uuid::now_v7(),
        },
        policy: AgentOrganizationBudget {
            id,
            version: 1,
            spend_microusd: 100,
            actor_spend_microusd: 80,
        },
        actor: IdentityKey {
            issuer: h.provider.issuer.clone(),
            subject: name.into(),
        },
        epoch: 1,
        decision: 2,
        maximum: 70,
        actual: None,
    };
    let mut first = request("alice");
    let mut second = request("bob");
    let (a, b) = tokio::join!(send(first.clone()), send(second.clone()));
    let (won, lost) = (a.unwrap(), b.unwrap());
    assert_ne!(won, lost);
    if !won {
        std::mem::swap(&mut first, &mut second);
    }
    assert!(send(first.clone()).await.unwrap());
    let mut other = request(&first.actor.subject);
    other.maximum = 11;
    assert!(!send(other.clone()).await.unwrap());
    // Lower the cap while the original debit is pending. Even a rejected
    // reservation must fence hosts with stale or inconsistent configuration.
    second.policy.version = 2;
    second.policy.spend_microusd = 90;
    assert!(!send(second.clone()).await.unwrap());
    other.maximum = 1;
    assert!(matches!(
        send(other.clone()).await,
        Err(Error::AccessDenied)
    ));
    other.policy.version = 2;
    assert!(matches!(
        send(other.clone()).await,
        Err(Error::AccessDenied)
    ));

    first.actual = Some(20);
    let mut forged = first.clone();
    forged.epoch += 1;
    assert!(matches!(send(forged).await, Err(Error::RequestConflict)));
    for _ in 0..2 {
        assert!(send(first.clone()).await.unwrap());
    }
    first.actual = Some(19);
    assert!(matches!(send(first).await, Err(Error::RequestConflict)));
    other.policy = second.policy;
    other.maximum = 61;
    assert!(!send(other.clone()).await.unwrap());
    assert!(send(second.clone()).await.unwrap());
    other.maximum = 1;
    assert!(!send(other.clone()).await.unwrap());
    second.actual = Some(69);
    assert!(send(second.clone()).await.unwrap());
    second.actual = None;
    assert!(matches!(send(second).await, Err(Error::RequestConflict)));
    assert!(send(other).await.unwrap());
    h.close().await;
}
