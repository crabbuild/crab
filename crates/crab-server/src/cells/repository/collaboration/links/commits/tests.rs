use super::*;
use crate::cells::repository::{CreateIssue, CreateIssueInput, GetIssue};
use crate::{
    auth::ActorAuthority,
    cells::{MutationIdentity, RepositoryCell},
    tests::server as fixtures,
};

fn actor(account: u128) -> RepositoryActor {
    RepositoryActor {
        authority: ActorAuthority::Account {
            account: Uuid::from_u128(account),
        },
        attribution: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
    }
}
fn identity() -> MutationIdentity {
    crate::app::mutation_identity().unwrap()
}
fn request(account: u128) -> Reservation {
    Reservation {
        publication: Publication {
            plan: "a".repeat(64),
            reference: "refs/heads/main".into(),
            before: Some("a".repeat(40)),
            after: "b".repeat(40),
        },
        actor: actor(account),
        issues: BTreeMap::from([(1, "b".repeat(40)), (2, "a".repeat(40))]),
        cross: None,
    }
}
async fn seed(cell: &RepositoryCell) {
    cell.client
        .command::<CreateIssue>(
            &cell.target,
            identity(),
            CreateIssueInput {
                submission_id: *Uuid::now_v7().as_bytes(),
                author: actor(1),
                title: "Close after durable publication".into(),
                body: String::new(),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
}
async fn snapshot(
    cell: &RepositoryCell,
    plan: &str,
) -> (
    Option<String>,
    Vec<(String, String)>,
    Option<ActorAuthority>,
) {
    cell.client
        .query::<Inspect>(&cell.target, None, plan.to_owned())
        .await
        .unwrap()
        .output
}

fn documents<T: serde::de::DeserializeOwned>(
    context: &Transaction<'_>,
    prefix: &str,
) -> Result<Vec<(String, T)>> {
    let mut records = Vec::new();
    let mut after = None;
    loop {
        // Inspect every retained row through the real bounded native API;
        // requesting an oversized page is rejected before any source checks.
        let page = context.documents_after::<T>(prefix, after.as_deref(), 50)?;
        let complete = page.len() < 50;
        after = page.last().map(|(key, _)| key.clone());
        records.extend(page);
        if complete {
            return Ok(records);
        }
    }
}

pub(crate) struct Inspect;
impl Read for Inspect {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 66614;
    type Input = String;
    type Output = (
        Option<String>,
        Vec<(String, String)>,
        Option<ActorAuthority>,
    );
    fn execute(context: &mut Transaction<'_>, plan: String) -> Result<Self::Output> {
        Ok((
            // Option<Value> loses a null tombstone across the RPC JSON boundary.
            // Raw JSON distinguishes permanent reservation from a missing record.
            context.raw_document(&job_key(&plan))?,
            documents::<String>(context, PENDING)?,
            actors::authority(context, &ActorAddress::CommitPublication { plan }).ok(),
        ))
    }
}
#[derive(Deserialize, Serialize)]
pub(crate) enum Fixture {
    ForgetActor { plan: String },
    Expire { plan: String },
    OrphanDue { plan: String },
    CheckSources,
}
pub(crate) struct Edit;
impl Mutation for Edit {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 66615;
    type Input = Fixture;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, input: Fixture) -> Result<MutationResult<()>> {
        match input {
            Fixture::ForgetActor { plan } => {
                actors::collect(context, &ActorAddress::CommitPublication { plan })?
            }
            Fixture::Expire { plan } => {
                let mut job = context
                    .document::<Option<StoredJob>>(&job_key(&plan))?
                    .flatten()
                    .unwrap();
                job.created_at = 0;
                context.put_document(&job_key(&plan), &Some(job))?;
            }
            Fixture::OrphanDue { plan } => {
                context.put_document(&due_key(&plan, 1), &plan)?;
            }
            Fixture::CheckSources => {
                for prefix in [
                    format!("{ROOT}/commit-publications/plans/"),
                    PENDING.to_owned(),
                ] {
                    for (key, raw) in documents::<serde_json::Value>(context, &prefix)? {
                        preparation_actor(context, &key, raw)?;
                    }
                }
            }
        }
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_job_keeps_raw_provenance_and_canonical_owner_across_alias_retry_and_restart() {
    use cellar::sdk::{NodeOutcome, ShutdownMode};
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let started = crate::cells::runtime::test_node(directory.path(), address).await;
    started.client.initialize(repository).await.unwrap();
    let cell = started.client.repository(repository).unwrap();
    seed(&cell).await;
    let mut input = request(1);
    input.cross = Some(CrossClosure {
        organization: Uuid::now_v7(),
        issues: vec![CapturedIssue {
            origin: Destination {
                repository,
                number: 1,
            },
            state_version: 0,
            external_commit: None,
        }],
        description: None,
    });
    assert!(
        cell.client
            .command::<Reserve>(&cell.target, identity(), input.clone())
            .await
            .unwrap()
            .output
    );
    cell.client
        .command::<Edit>(&cell.target, identity(), Fixture::CheckSources)
        .await
        .unwrap();
    let stored = snapshot(&cell, &input.publication.plan).await;
    let raw: serde_json::Value = serde_json::from_str(stored.0.as_ref().unwrap()).unwrap();
    assert_eq!(
        raw["reservation"]["actor"],
        serde_json::to_value(&input.actor.attribution).unwrap()
    );
    assert_eq!(
        raw["reservation"]["issues"],
        serde_json::json!({"1":"b".repeat(40),"2":"a".repeat(40)})
    );
    let mut alias = input.clone();
    alias.actor.attribution = RepositoryAuthor {
        issuer: "https://okta.test".into(),
        subject: "another-subject".into(),
        name: "New display name".into(),
    };
    assert!(
        cell.client
            .command::<Reserve>(&cell.target, identity(), alias)
            .await
            .unwrap()
            .output
    );
    for authority in [
        ActorAuthority::Account {
            account: Uuid::from_u128(2),
        },
        ActorAuthority::Local,
    ] {
        let mut different = input.clone();
        different.actor.authority = authority;
        assert!(
            cell.client
                .command::<Reserve>(&cell.target, identity(), different)
                .await
                .is_err()
        );
    }
    let mut different = input.clone();
    different.publication.after = "c".repeat(40);
    assert!(
        cell.client
            .command::<Reserve>(&cell.target, identity(), different)
            .await
            .is_err()
    );
    assert_eq!(snapshot(&cell, &input.publication.plan).await, stored);
    let NodeOutcome::Stopped(report) = started.node.shutdown(ShutdownMode::Preserve).await.unwrap()
    else {
        panic!("native node did not stop");
    };
    assert!(report.cells_drained && !report.drain_timed_out);
    let restored = crate::cells::runtime::test_node(directory.path(), address).await;
    let cell = restored.client.repository(repository).unwrap();
    let (_, owner) = cell
        .client
        .query::<Cross>(&cell.target, None, input.publication.plan.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(owner, input.actor);
    assert_eq!(snapshot(&cell, &input.publication.plan).await, stored);
    cell.client
        .command::<Resolve>(
            &cell.target,
            identity(),
            Resolution::Committed(input.publication.plan.clone()),
        )
        .await
        .unwrap();
    let issue = cell
        .client
        .query::<GetIssue>(&cell.target, None, 1)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(issue.state, 1);
    let events = cell
        .client
        .query::<activity::ListActivity>(
            &cell.target,
            None,
            activity::Query {
                subject: Some(Subject {
                    kind: SubjectKind::Issue,
                    number: 1,
                }),
                before: None,
                limit: 50,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let closing = events
        .items
        .iter()
        .find(|event| matches!(event.event.action, activity::Action::IssueClosed { .. }))
        .unwrap();
    assert_eq!(closing.authority, input.actor.authority);
    assert_eq!(closing.event.actor, input.actor.attribution);
    let retired = snapshot(&cell, &input.publication.plan).await;
    assert_eq!(retired, (Some("null".into()), vec![], None));
    assert!(
        !cell
            .client
            .command::<Reserve>(&cell.target, identity(), request(2))
            .await
            .unwrap()
            .output
    );
    assert_eq!(snapshot(&cell, &input.publication.plan).await, retired);
    let NodeOutcome::Stopped(report) = restored
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .unwrap()
    else {
        panic!("restored node did not stop");
    };
    assert!(report.cells_drained && !report.drain_timed_out);
}

#[tokio::test(flavor = "multi_thread")]
async fn absent_commit_job_authority_refuses_worker_reads_and_mutation_without_dropping_work() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    seed(&cell).await;
    let input = request(1);
    let plan = input.publication.plan.clone();
    cell.client
        .command::<Reserve>(&cell.target, identity(), input.clone())
        .await
        .unwrap();
    cell.client
        .command::<Edit>(
            &cell.target,
            identity(),
            Fixture::ForgetActor { plan: plan.clone() },
        )
        .await
        .unwrap();
    let stored = snapshot(&cell, &plan).await;
    assert!(
        cell.client
            .query::<Next>(&cell.target, None, ())
            .await
            .is_err()
    );
    assert!(
        cell.client
            .query::<Cross>(&cell.target, None, plan.clone())
            .await
            .is_err()
    );
    assert!(
        cell.client
            .command::<Reserve>(&cell.target, identity(), input)
            .await
            .is_err()
    );
    assert!(
        cell.client
            .command::<Resolve>(
                &cell.target,
                identity(),
                Resolution::Committed(plan.clone())
            )
            .await
            .is_err()
    );
    assert_eq!(snapshot(&cell, &plan).await, stored);
    assert_eq!(
        cell.client
            .query::<GetIssue>(&cell.target, None, 1)
            .await
            .unwrap()
            .output
            .unwrap()
            .state,
        0
    );
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_uncommitted_plan_is_permanently_inert_after_companion_collection() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    seed(&cell).await;
    let input = request(1);
    let plan = input.publication.plan.clone();
    cell.client
        .command::<Reserve>(&cell.target, identity(), input.clone())
        .await
        .unwrap();
    let (due, _) = cell
        .client
        .query::<Next>(&cell.target, None, ())
        .await
        .unwrap()
        .output
        .unwrap();
    cell.client
        .command::<Edit>(
            &cell.target,
            identity(),
            Fixture::Expire { plan: plan.clone() },
        )
        .await
        .unwrap();
    cell.client
        .command::<Resolve>(
            &cell.target,
            identity(),
            Resolution::Uncommitted {
                plan: plan.clone(),
                due,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        snapshot(&cell, &plan).await,
        (Some("null".into()), vec![], None)
    );
    assert!(
        !cell
            .client
            .command::<Reserve>(&cell.target, identity(), input)
            .await
            .unwrap()
            .output
    );
    assert!(
        !cell
            .client
            .command::<Reserve>(&cell.target, identity(), request(2))
            .await
            .unwrap()
            .output
    );
    assert_eq!(
        cell.client
            .query::<GetIssue>(&cell.target, None, 1)
            .await
            .unwrap()
            .output
            .unwrap()
            .state,
        0
    );
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn orphan_commit_due_index_refuses_worker_progress() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let plan = "a".repeat(64);
    cell.client
        .command::<Edit>(
            &cell.target,
            identity(),
            Fixture::OrphanDue { plan: plan.clone() },
        )
        .await
        .unwrap();
    let before = snapshot(&cell, &plan).await;
    assert!(
        cell.client
            .command::<Edit>(&cell.target, identity(), Fixture::CheckSources)
            .await
            .is_err()
    );
    assert!(
        cell.client
            .query::<Next>(&cell.target, None, ())
            .await
            .is_err()
    );
    assert_eq!(snapshot(&cell, &plan).await, before);
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_closure_preserves_local_and_service_scope_without_human_projection() {
    let server = fixtures::fixture().await;
    let repository = server.repositories.values()[0].id;
    let cell = server.cells().unwrap().repository(repository).unwrap();
    let organization = Uuid::now_v7();
    let service = Uuid::now_v7();
    let authorities = [
        ActorAuthority::Local,
        ActorAuthority::Automation {
            organization,
            identity: service,
        },
        ActorAuthority::Integration {
            repository,
            integration: service,
        },
    ];
    for (index, authority) in authorities.into_iter().enumerate() {
        seed(&cell).await;
        let number = index as u64 + 1;
        let mut input = request(1);
        input.publication.plan = blake3::hash(&serde_json::to_vec(&authority).unwrap())
            .to_hex()
            .to_string();
        input.actor.authority = authority;
        input.issues = BTreeMap::from([(number, "b".repeat(40))]);
        cell.client
            .command::<Reserve>(&cell.target, identity(), input.clone())
            .await
            .unwrap();
        let mut collision = input.clone();
        collision.actor.authority = match authority {
            ActorAuthority::Local => ActorAuthority::Account {
                account: Uuid::from_u128(1),
            },
            ActorAuthority::Automation { identity, .. } => ActorAuthority::Automation {
                organization: Uuid::now_v7(),
                identity,
            },
            ActorAuthority::Integration { integration, .. } => ActorAuthority::Integration {
                repository: Uuid::now_v7(),
                integration,
            },
            ActorAuthority::Account { .. } => unreachable!(),
        };
        assert!(
            cell.client
                .command::<Reserve>(&cell.target, identity(), collision)
                .await
                .is_err()
        );
        cell.client
            .command::<Resolve>(
                &cell.target,
                identity(),
                Resolution::Committed(input.publication.plan),
            )
            .await
            .unwrap();
        let events = cell
            .client
            .query::<activity::ListActivity>(
                &cell.target,
                None,
                activity::Query {
                    subject: Some(Subject {
                        kind: SubjectKind::Issue,
                        number,
                    }),
                    before: None,
                    limit: 50,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        let closing = events
            .items
            .iter()
            .find(|event| matches!(event.event.action, activity::Action::IssueClosed { .. }))
            .unwrap();
        assert_eq!(closing.authority, authority);
        assert_eq!(closing.authority.account(), None);
    }
    fixtures::close(&server).await;
}
