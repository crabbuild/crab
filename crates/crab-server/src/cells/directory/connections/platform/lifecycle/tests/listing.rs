use super::*;
use crate::cells::directory::connections::platform;

#[tokio::test(flavor = "multi_thread")]
async fn runtime_choices_bound_disabled_record_scans_and_continue_to_exact_active_snapshot() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let (actor, _, client) = initialize(&runtime.client).await;
    let mut final_snapshot = None;
    for ordinal in 1..=51 {
        let connection = Uuid::from_u128(10_000 + ordinal);
        runtime
            .client
            .command::<platform::SetDraft>(
                Address::Directory,
                mutation_identity().unwrap(),
                platform::Change {
                    actor,
                    connection,
                    expected_version: 0,
                    name: format!("Platform {ordinal}"),
                    client: client.clone(),
                    reason: "Create bounded choice fixture".into(),
                },
            )
            .await
            .unwrap();
        let input = tested(actor, connection, client.clone(), 0, 1);
        let state = applied(
            runtime
                .client
                .command::<RecordTest>(
                    Address::Directory,
                    mutation_identity().unwrap(),
                    input.clone(),
                )
                .await
                .unwrap()
                .output,
        );
        if ordinal == 51 {
            runtime
                .client
                .command::<Activate>(
                    Address::Directory,
                    mutation_identity().unwrap(),
                    activation(actor, connection, state.version, input.test),
                )
                .await
                .unwrap();
            final_snapshot = runtime
                .client
                .query::<GetRuntime>(Address::Directory, None, connection)
                .await
                .unwrap()
                .output;
        }
    }
    let first = runtime
        .client
        .query::<ListRuntime>(Address::Directory, None, RuntimeQuery { after: None })
        .await
        .unwrap()
        .output;
    assert!(first.items.is_empty());
    assert_eq!(first.next, Some(Uuid::from_u128(10_050)));
    let last = runtime
        .client
        .query::<ListRuntime>(Address::Directory, None, RuntimeQuery { after: first.next })
        .await
        .unwrap()
        .output;
    assert_eq!(
        last.items,
        vec![RuntimeChoice {
            name: "Platform 51".into(),
            snapshot: final_snapshot.unwrap()
        }]
    );
    assert!(last.next.is_none());
    runtime.shutdown().await.unwrap();
}
