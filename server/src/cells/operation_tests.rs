use crate::cells::{
    OperationId, Result,
    application::{Mutation, MutationResult, Read, Transaction},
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
    type Input = ();
    type Output = u32;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<MutationResult<u32>> {
        let next = <Self as Read>::execute(context, ())? + 1;
        context.put_document("test/counter", &next)?;
        Ok(MutationResult::Success(next))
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
        .command::<Counter>(repo, identity, ())
        .await
        .unwrap();
    let replay = node.client.command::<Counter>(repo, identity, ()).await;
    let read = node
        .client
        .query::<Counter>(repo, Some(first.receipt), ())
        .await;
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    assert_eq!(replay.unwrap(), first);
    assert_eq!(read.unwrap().output, 1);
}
