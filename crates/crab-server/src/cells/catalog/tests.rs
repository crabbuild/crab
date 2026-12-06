use super::*;
use crate::cells::{Address, CellClient, MutationIdentity, runtime, unix_now_ms};

fn identity() -> MutationIdentity {
    let now = unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    }
}

async fn apply(client: &CellClient, change: Change) -> Outcome {
    let target = Address::Catalog(change.partition().unwrap());
    client
        .command::<Apply>(target, identity(), change)
        .await
        .unwrap()
        .output
}

async fn query(client: &CellClient, query: Query) -> Observation {
    let target = Address::Catalog(query.partition().unwrap());
    client
        .query::<Get>(target, None, query)
        .await
        .unwrap()
        .output
}

fn record(id: Uuid, name: &str) -> Box<CatalogRecord> {
    Box::new(
        serde_json::from_value(serde_json::json!({
            "id": id,
            "owner": "Team",
            "name": name,
            "prefix": format!("repositories/{id}"),
            "placement_generation": 1,
            "application": "empty_cell_pending",
            "description": "",
            "members": [],
            "protected_branches": [],
        }))
        .unwrap(),
    )
}

#[test]
fn normalized_names_and_partition_addresses_have_one_encoding() {
    let upper = RouteName::new("Team", "My.Repo").unwrap();
    let lower = RouteName::new("team", "my.repo").unwrap();
    assert_eq!(upper, lower);
    let target = Address::Catalog(upper.partition().unwrap());
    assert_eq!(Address::parse(&target.path()).unwrap(), target);
    assert!(Address::parse("/catalog/routes-4096").is_err());
    assert!(Address::parse("/catalog/routes-12").is_err());
    assert!(RouteName::new("API", "project").is_err());
    assert!(RouteName::new("team", "a/b").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn competing_route_reservations_and_stale_settlement_preserve_the_winner() {
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let name = RouteName::new("Team", "Project").unwrap();
    let partition = name.partition().unwrap();
    assert_eq!(
        query(&node.client, Query::Route(name.clone())).await,
        Observation::Route(RouteSlot::default())
    );
    node.client
        .initialize(Address::Catalog(partition))
        .await
        .unwrap();

    let reserve = |expected_generation| Change::Reserve {
        name: name.clone(),
        repository: Uuid::now_v7(),
        operation: Uuid::now_v7(),
        expected_generation,
    };
    let (first, second) = tokio::join!(
        apply(&node.client, reserve(0)),
        apply(&node.client, reserve(0))
    );
    let binding = match (first, second) {
        (Outcome::Reserved(binding), Outcome::Conflict)
        | (Outcome::Conflict, Outcome::Reserved(binding)) => binding,
        other => panic!("unexpected reservation results: {other:?}"),
    };
    let settle = |binding, commit| Change::Settle {
        name: name.clone(),
        binding,
        commit,
    };
    assert_eq!(
        apply(&node.client, settle(binding, false)).await,
        Outcome::Settled
    );
    let Outcome::Reserved(winner) = apply(&node.client, reserve(binding.generation)).await else {
        panic!("the aborted slot did not admit a new reservation");
    };
    assert_eq!(
        apply(&node.client, settle(binding, true)).await,
        Outcome::Conflict
    );
    assert_eq!(
        apply(&node.client, settle(winner, true)).await,
        Outcome::Settled
    );
    assert_eq!(
        query(&node.client, Query::Route(name)).await,
        Observation::Route(RouteSlot {
            generation: winner.generation,
            active: Some(winner),
            pending: None,
        })
    );
    runtime::finish_shutdown(
        node.node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn route_binding_and_metadata_revision_survive_a_native_restart() {
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = public.local_addr().unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let id = Uuid::now_v7();
    let name = RouteName::new("team", "project").unwrap();
    let routes = name.partition().unwrap();
    let metadata = Partition::metadata(id);
    node.client
        .initialize(Address::Catalog(metadata))
        .await
        .unwrap();
    let intent = NameIntent {
        operation: Uuid::now_v7(),
        record: *record(id, "project"),
        expected_revision: 0,
        expected_generation: 0,
    };
    assert_eq!(
        apply(&node.client, Change::PublishName(Box::new(intent.clone()))).await,
        Outcome::NameDecision(NameDecision::Pending)
    );
    assert!(matches!(
        node.client
            .query::<Get>(Address::Catalog(routes), None, Query::Repository(id))
            .await,
        Err(Error::Invalid(_))
    ));
    runtime::finish_shutdown(
        node.node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();

    let restored = runtime::test_node(local.path(), address).await;
    let recovered = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if let Observation::Resolved(Some(entry)) =
                query(&restored.client, Query::Resolve(name.clone())).await
            {
                if query(&restored.client, Query::Route(name.clone())).await
                    == Observation::Route(RouteSlot {
                        generation: 1,
                        pending: None,
                        active: Some(entry.route),
                    })
                {
                    break entry;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the durable metadata alarm should publish and settle the route");
    assert_eq!(recovered.revision, 1);
    assert_eq!(recovered.record, intent.record);
    assert_eq!(
        apply(&restored.client, Change::PublishName(Box::new(intent))).await,
        Outcome::NameDecision(NameDecision::Committed(1))
    );
    let mut changed = record(id, "project");
    changed.description = "a concurrent edit".into();
    assert_eq!(
        apply(
            &restored.client,
            Change::Save {
                record: changed,
                expected_revision: 0
            }
        )
        .await,
        Outcome::Conflict
    );
    let mut renamed = recovered.record;
    renamed.name = "renamed".into();
    let new_name = RouteName::new(&renamed.owner, &renamed.name).unwrap();
    let rename = NameIntent {
        operation: Uuid::now_v7(),
        record: renamed,
        expected_revision: 1,
        expected_generation: 0,
    };
    assert_eq!(
        apply(
            &restored.client,
            Change::PublishName(Box::new(rename.clone()))
        )
        .await,
        Outcome::NameDecision(NameDecision::Pending)
    );
    let renamed = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if let Observation::Resolved(Some(entry)) =
                query(&restored.client, Query::Resolve(new_name.clone())).await
            {
                break entry;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("renamed repository did not become discoverable");
    assert_eq!(renamed.record, rename.record);
    assert_eq!(
        query(&restored.client, Query::Resolve(name)).await,
        Observation::Resolved(Some(renamed))
    );
    runtime::finish_shutdown(
        restored
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}
