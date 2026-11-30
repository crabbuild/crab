use super::*;
use crate::cells::runtime;
use cellar::sdk::{NodeOutcome, ShutdownMode};
use serde_json::json;

pub(crate) struct Seed;
#[derive(Deserialize, Serialize)]
pub(crate) struct SeedInput {
    pub kind: Kind,
    pub rows: Vec<(u64, Value)>,
}
impl Mutation for Seed {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 997;
    type Input = SeedInput;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, input: SeedInput) -> Result<MutationResult<()>> {
        for (pull, value) in input.rows {
            context.put_document(&format!("{}{:016x}", input.kind.prefix(), pull), &value)?;
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct Raw;
impl Read for Raw {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 997;
    type Input = Query;
    type Output = Vec<Value>;
    fn execute(context: &mut Transaction<'_>, query: Query) -> Result<Vec<Value>> {
        let after = query
            .after
            .map(|pull| format!("{}{:016x}", query.kind.prefix(), pull));
        Ok(context
            .documents_after::<Value>(query.kind.prefix(), after.as_deref(), BATCH)?
            .into_iter()
            .map(|(_, value)| value)
            .collect())
    }
}

// Independent retained JSON shapes: constructing today's Job and removing its
// new fields would hide unrelated changes to the source format.
pub(crate) fn legacy(
    kind: Kind,
    repository: Uuid,
    pull: u64,
    issuer: &str,
    subject: &str,
) -> Value {
    let actor = json!({"issuer":issuer,"subject":subject,"name":"Retained author"});
    if kind.is_cleanup() {
        return json!({"pull":pull,"merge":Uuid::now_v7(),"plan":{
            "source":repository,"ownership_epoch":0,"setting_generation":1,
            "ref_transaction":"retained-ref-transaction","actor":actor,
        }});
    }
    let job = json!({
        "pull":pull,"id":Uuid::now_v7(),"actor":actor,
        "base_ref":"refs/heads/main","head_ref":format!("refs/heads/change-{pull}"),
        "head_repository":null,"head_oid":"b".repeat(40),"initial_base_oid":"a".repeat(40),
        "initial_version":1,"generation":0,"queue_method_revision":0,"comparison_revision":null,
        "method":"merge_commit","message":"Retained publication message","when_ready":false,"queue":null,
    });
    if kind == Kind::StoppedMerge {
        json!({"job":job,"stopped":"canceled","first":false,"order_revision":0})
    } else {
        job
    }
}

fn input(page: &Page, source: &str, account: Uuid) -> Input {
    Input {
        query: page.query.clone(),
        expected: page.digest.clone(),
        source: source.into(),
        actor: Uuid::from_u128(2),
        reason: "Prepare retained worker account authority".into(),
        mappings: page
            .entries
            .iter()
            .filter_map(|entry| match &entry.authority {
                Authority::Unbound { identity } => Some(Mapping {
                    pull: entry.pull,
                    identity: identity.clone(),
                    authority: crate::auth::AccountAuthority::Account { account },
                }),
                _ => None,
            })
            .collect(),
    }
}

async fn stop(node: cellar::sdk::Node) {
    let NodeOutcome::Stopped(report) = node.shutdown(ShutdownMode::Preserve).await.unwrap() else {
        panic!("Cellar did not stop");
    };
    assert!(
        report.cells_drained
            && report.ingress_drained
            && report.application_work_drained
            && !report.drain_timed_out
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_worker_preparation_preserves_every_record_family_and_resumes_after_restart() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let repository = Uuid::now_v7();
    started.client.initialize(repository).await.unwrap();
    let kinds = [
        Kind::ActiveMerge,
        Kind::StoppedMerge,
        Kind::PreparedCleanup,
        Kind::PendingCleanup,
    ];
    let mut original = Vec::new();
    for kind in kinds {
        let rows = (1..=9)
            .map(|pull| {
                (
                    pull,
                    legacy(kind, repository, pull, "https://initial.test", "writer"),
                )
            })
            .collect::<Vec<_>>();
        started
            .client
            .command::<Seed>(
                repository,
                crate::app::mutation_identity().unwrap(),
                SeedInput {
                    kind,
                    rows: rows.clone(),
                },
            )
            .await
            .unwrap();
        original.push((kind, rows));
    }
    started
        .client
        .command::<search::index::tests::IndexFixture>(
            repository,
            crate::app::mutation_identity().unwrap(),
            search::index::tests::IndexFixtureInput::Format17,
        )
        .await
        .unwrap();
    let first = started
        .client
        .query::<Inspect>(
            repository,
            None,
            Query {
                kind: Kind::ActiveMerge,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(first.entries.len(), BATCH);
    assert_eq!(first.next, Some(8));
    let account = Uuid::now_v7();
    let source = "a".repeat(64);
    let Outcome::Applied(first) = started
        .client
        .command::<Prepare>(
            repository,
            crate::app::mutation_identity().unwrap(),
            input(&first, &source, account),
        )
        .await
        .unwrap()
        .output
    else {
        panic!("frame not applied");
    };
    assert_eq!(first.progress.as_ref().unwrap().copied, 8);
    stop(started.node).await;

    let restored = runtime::test_node(local.path(), address).await;
    for (kind, rows) in original {
        let mut after = None;
        loop {
            let page = restored
                .client
                .query::<Inspect>(repository, None, Query { kind, after })
                .await
                .unwrap()
                .output;
            let Outcome::Applied(prepared) = restored
                .client
                .command::<Prepare>(
                    repository,
                    crate::app::mutation_identity().unwrap(),
                    input(&page, &source, account),
                )
                .await
                .unwrap()
                .output
            else {
                panic!("frame not applied");
            };
            assert!(
                prepared
                    .entries
                    .iter()
                    .all(|entry| entry.authority == Authority::Account { account })
            );
            if let Some(next) = prepared.next {
                after = Some(next);
            } else {
                break;
            }
        }
        let mut actual = restored
            .client
            .query::<Raw>(repository, None, Query { kind, after: None })
            .await
            .unwrap()
            .output;
        actual.extend(
            restored
                .client
                .query::<Raw>(
                    repository,
                    None,
                    Query {
                        kind,
                        after: Some(8),
                    },
                )
                .await
                .unwrap()
                .output,
        );
        let expected = rows
            .into_iter()
            .map(|(_, mut value)| {
                match kind {
                    Kind::ActiveMerge => value["account"] = json!(account),
                    Kind::StoppedMerge => value["job"]["account"] = json!(account),
                    Kind::PreparedCleanup | Kind::PendingCleanup => {
                        value["plan"]["authority"] = json!({"kind":"account","account":account})
                    }
                }
                value
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }
    let page = restored
        .client
        .query::<Inspect>(
            repository,
            None,
            Query {
                kind: Kind::ActiveMerge,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    let progress = page.progress.unwrap();
    assert_eq!((progress.copied, progress.version), (36, 8));
    let events = restored
        .client
        .query::<Audit>(repository, None, None)
        .await
        .unwrap()
        .output;
    assert_eq!(events.events.len(), 8);
    assert!(events.next.is_none());
    stop(restored.node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_preparation_refuses_stale_cross_repository_and_partial_mappings_atomically() {
    let server = crate::tests::server::fixture().await;
    let cells = server.cells().unwrap();
    let first = server.repositories.values()[0].id;
    let second = Uuid::now_v7();
    cells.initialize(second).await.unwrap();
    let raw = legacy(
        Kind::ActiveMerge,
        first,
        1,
        "https://initial.test",
        "writer",
    );
    let other = legacy(Kind::ActiveMerge, first, 2, "https://initial.test", "other");
    let rows = vec![(1, raw), (2, other)];
    for repository in [first, second] {
        cells
            .command::<Seed>(
                repository,
                crate::app::mutation_identity().unwrap(),
                SeedInput {
                    kind: Kind::ActiveMerge,
                    rows: rows.clone(),
                },
            )
            .await
            .unwrap();
    }
    let query = Query {
        kind: Kind::ActiveMerge,
        after: None,
    };
    let page = cells
        .query::<Inspect>(first, None, query.clone())
        .await
        .unwrap()
        .output;
    let account = Uuid::now_v7();
    let source = "a".repeat(64);
    assert!(matches!(
        cells
            .command::<Prepare>(
                second,
                crate::app::mutation_identity().unwrap(),
                input(&page, &source, account)
            )
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    ));
    let mut stale = input(&page, &source, account);
    stale.expected = "0".repeat(64);
    assert!(matches!(
        cells
            .command::<Prepare>(first, crate::app::mutation_identity().unwrap(), stale)
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    ));
    let mut invalid = input(&page, &source, account);
    invalid.mappings[1].identity.subject = "wrong-record".into();
    assert!(matches!(
        cells
            .command::<Prepare>(first, crate::app::mutation_identity().unwrap(), invalid)
            .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        cells
            .query::<Raw>(first, None, query.clone())
            .await
            .unwrap()
            .output,
        rows.iter()
            .map(|(_, value)| value.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        cells
            .query::<Audit>(first, None, None)
            .await
            .unwrap()
            .output
            .events
            .is_empty()
    );
    let Outcome::Applied(current) = cells
        .command::<Prepare>(
            first,
            crate::app::mutation_identity().unwrap(),
            input(&page, &source, account),
        )
        .await
        .unwrap()
        .output
    else {
        panic!("frame not applied");
    };
    assert!(matches!(
        cells
            .command::<Prepare>(
                first,
                crate::app::mutation_identity().unwrap(),
                input(&current, &"b".repeat(64), account)
            )
            .await
            .unwrap()
            .output,
        Outcome::SourceConflict
    ));
    let before = current.progress.as_ref().unwrap().version;
    let Outcome::Applied(replayed) = cells
        .command::<Prepare>(
            first,
            crate::app::mutation_identity().unwrap(),
            input(&current, &source, account),
        )
        .await
        .unwrap()
        .output
    else {
        panic!("frame not applied");
    };
    assert_eq!(replayed.progress.as_ref().unwrap().version, before);
    assert_eq!(
        cells
            .query::<Audit>(first, None, None)
            .await
            .unwrap()
            .output
            .events
            .len(),
        1
    );
    crate::tests::server::close(&server).await;
}
