use crate::cells::{
    Error, OperationId, Receipt, Result,
    application::{self, Mutation, MutationResult, Read, Transaction},
    repository, runtime,
};
use cellule::sdk::ShutdownMode;
use uuid::Uuid;

pub(in crate::cells) struct Counter;

impl Read for Counter {
    const CLASS: &'static str = repository::CLASS;
    type Input = ();
    type Output = u32;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<u32> {
        Ok(context.document("test/counter")?.unwrap_or_default())
    }
}

impl Mutation for Counter {
    const CLASS: &'static str = repository::CLASS;
    type Input = bool;
    type Output = u32;

    fn execute(context: &mut Transaction<'_>, reject: bool) -> Result<MutationResult<u32>> {
        let next = <Self as Read>::execute(context, ())? + 1;
        context.put_document("test/counter", &next)?;
        // Write first so a rejection also exercises the nested rollback.
        Ok(if reject {
            MutationResult::Rejected(next)
        } else {
            MutationResult::Success(next)
        })
    }
}

#[test]
fn operation_names_have_stable_wire_ids() {
    assert_eq!(<Counter as OperationId<false>>::ID, 0xb236_1cf3);
    assert_eq!(<Counter as OperationId<true>>::ID, 0xb236_1cf3);
}

#[test]
fn repository_operations_have_stable_wire_ids() {
    assert_eq!(
        [
            repository::iceberg_append::Wait::ID,
            repository::iceberg_maintenance::Operations::ID,
            repository::lance::History::ID,
            repository::lance::Unsettled::ID,
            repository::iceberg_append::Change::ID,
        ],
        [
            0x8b02_ee7e,
            0xb8f6_e232,
            0x86b8_213a,
            0x91c9_45d6,
            0xa4d7_fa63
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_named_command_replays_once_and_the_matching_read_sees_its_result() {
    let path = tempfile::tempdir().unwrap();
    let node = runtime::test_node(path.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repo = Uuid::now_v7();
    let identity = crate::app::mutation_identity().unwrap();
    node.client.initialize(repo).await.unwrap();
    let first = node
        .client
        .command::<Counter>(repo, identity, false)
        .await
        .unwrap();
    let replay = node.client.command::<Counter>(repo, identity, false).await;
    let read = node
        .client
        .query::<Counter>(repo, Some(first.receipt), ())
        .await;
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    assert_eq!(replay.unwrap(), first);
    assert_eq!(read.unwrap().output, 1);
}

#[test]
fn cell_bindings_keep_their_durable_names() {
    let mut bindings = runtime::CELL_BINDINGS.to_vec();
    bindings.sort_unstable();
    assert_eq!(application::SCRIPT, "crab-repository");
    assert_eq!(
        bindings,
        [
            ("ACTION_RUNS", "ActionRun"),
            ("AGENT_SESSIONS", "AgentSession"),
            ("BILLING", "Billing"),
            ("CATALOG_PARTITIONS", "CatalogPartition"),
            ("DIRECTORY", "Directory"),
            ("ORGANIZATIONS", "Organization"),
            ("PACKAGE_REGISTRIES", "PackageRegistry"),
            ("PACKAGE_REGISTRY_CATALOG", "PackageRegistryCatalog"),
            ("REPOSITORIES", "Repository"),
            ("TENANTS", "Tenant"),
            ("XET_INDEXES", "XetIndex"),
        ]
    );
}

#[test]
fn ordinary_requests_and_stored_replies_keep_their_wire_bytes() {
    const COMMAND: &[u8] = br#"{"target":{"kind":"repository","id":"00000000-0000-0000-0000-000000000001"},"operation":2989890803,"mutation":{"request_id":"00000000-0000-0000-0000-000000000002","issued_at_ms":1000,"expires_at_ms":2000},"input":true,"minimum":null}"#;
    const REPLY: &[u8] = br#"{"revision":7,"rejected":true,"output":4}"#;
    let command: application::Request = serde_json::from_slice(COMMAND).unwrap();
    assert_eq!(
        command.target,
        crate::cells::Address::Repository(Uuid::from_u128(1))
    );
    assert_eq!(command.operation, <Counter as OperationId<true>>::ID);
    assert_eq!(command.mutation.unwrap().request_id, Uuid::from_u128(2));
    assert_eq!(serde_json::to_vec(&command).unwrap(), COMMAND);
    let reply: application::Reply = serde_json::from_slice(REPLY).unwrap();
    assert!(reply.rejected);
    assert_eq!(serde_json::to_vec(&reply).unwrap(), REPLY);
    assert_eq!(
        [
            application::INITIALIZE,
            application::REPOSITORY_OWNER,
            repository::CreateIssue::ID,
            repository::GetIssue::ID,
            crate::cells::xet_index::Write::ID
        ],
        [0, u32::MAX, 0x9bc4_aef9, 0x97d0_9b97, 0xaab9_97d4]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_work_rolls_back_but_its_receipt_survives_restart() {
    let path = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = public.local_addr().unwrap();
    let repo = Uuid::now_v7();
    let node = runtime::test_node(path.path(), address).await;
    node.client.initialize(repo).await.unwrap();
    let request = crate::app::mutation_identity().unwrap();
    let rejected = node
        .client
        .command::<Counter>(repo, request, true)
        .await
        .unwrap();
    let accepted = node
        .client
        .command::<Counter>(repo, crate::app::mutation_identity().unwrap(), false)
        .await
        .unwrap();
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    assert_eq!((rejected.output, accepted.output), (1, 1));

    let restored = runtime::test_node(path.path(), address).await;
    let client = restored.client;
    let replay = client.command::<Counter>(repo, request, true).await;
    let conflict = client.command::<Counter>(repo, request, false).await;
    let expired = application::MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: request.issued_at_ms - 2000,
        expires_at_ms: request.issued_at_ms - 1000,
    };
    let late = client.command::<Counter>(repo, expired, false).await;
    let future = Receipt {
        revision: accepted.receipt.revision + 1,
        ..accepted.receipt
    };
    let stale = client.query::<Counter>(repo, Some(future), ()).await;
    let current = client
        .query::<Counter>(repo, Some(accepted.receipt), ())
        .await;
    runtime::finish_shutdown(
        restored
            .node
            .shutdown(ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();

    assert_eq!(replay.unwrap(), rejected);
    assert!(matches!(conflict, Err(Error::RequestConflict)));
    assert!(matches!(late, Err(Error::Expired)));
    assert!(matches!(stale, Err(Error::StaleRead)));
    let current = current.unwrap();
    assert_eq!((current.output, current.receipt), (1, accepted.receipt));
}
