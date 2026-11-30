use super::*;
use crate::cells::planning::Target;

async fn history(cell: &RepositoryCell, project: Uuid, after: Option<u64>) -> History {
    cell.client
        .query::<GetHistory>(
            &cell.target,
            None,
            HistoryQuery {
                project,
                before: None,
                after,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn same_item_conflicts_preserve_the_winner_and_deletion_fences_stale_creates() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let project = Uuid::now_v7();
    command(&cell, created(project)).await;
    let draft = Item {
        subject: None,
        title: "Original".into(),
        body: String::new(),
        ..entry(1)
    };
    command(
        &cell,
        Command::Item {
            project,
            version: 0,
            item: draft.clone(),
        },
    )
    .await;
    let requests = ["Alice", "Bob"].map(|name| Request {
        request_id: Uuid::now_v7(),
        actor: RepositoryActor {
            authority: crate::auth::ActorAuthority::Account {
                account: Uuid::from_u128(if name == "Alice" { 1 } else { 2 }),
            },
            attribution: RepositoryAuthor {
                subject: name.into(),
                name: name.into(),
                ..actor().attribution
            },
        },
        can_write: true,
        can_triage: false,
        issue_type: None,
        cancel: false,
        command: Command::Item {
            project,
            version: 1,
            item: Item {
                title: format!("{name}'s edit"),
                ..draft.clone()
            },
        },
    });
    let outputs = futures_util::future::join_all(requests.iter().map(|request| {
        cell.client
            .command::<Change>(&cell.target, identity(), request.clone())
    }))
    .await
    .into_iter()
    .map(|result| result.unwrap().output)
    .collect::<Vec<_>>();
    assert_eq!(
        outputs
            .iter()
            .filter(|output| matches!(output, Outcome::Applied { .. }))
            .count(),
        1
    );
    let lost = outputs
        .iter()
        .position(|output| matches!(output, Outcome::ItemConflict { version: 2, .. }))
        .unwrap();
    assert_eq!(
        cell.client
            .command::<Change>(&cell.target, identity(), requests[lost].clone())
            .await
            .unwrap()
            .output,
        outputs[lost]
    );
    let winner = page(&cell, project).await.items.remove(0);
    assert_eq!(winner.version, 2);
    assert_ne!(
        winner.item.title,
        if lost == 0 {
            "Alice's edit"
        } else {
            "Bob's edit"
        }
    );
    let events = history(&cell, project, Some(0)).await;
    assert_eq!(events.items.len(), 3);
    let event = &events.items[2];
    assert!(matches!(event.event.target, Target::Item { id, .. } if id == draft.id));
    assert!(event.actor.attribution.name == if lost == 0 { "Bob" } else { "Alice" });
    assert_eq!(
        event
            .event
            .changes
            .iter()
            .find(|change| change.field == "/title")
            .unwrap()
            .before,
        Some(serde_json::json!("Original"))
    );
    assert_eq!(
        event
            .event
            .changes
            .iter()
            .find(|change| change.field == "/title")
            .unwrap()
            .after,
        Some(serde_json::json!(winner.item.title))
    );
    command(
        &cell,
        Command::Remove {
            project,
            version: 2,
            item: draft.id,
        },
    )
    .await;
    for version in [0, 1, 2, 3] {
        assert!(matches!(
            command(
                &cell,
                Command::Item {
                    project,
                    version,
                    item: draft.clone()
                }
            )
            .await,
            Outcome::ItemConflict { version: 3, .. }
        ));
    }
    assert!(page(&cell, project).await.items.is_empty());
    assert_eq!(history(&cell, project, Some(0)).await.items.len(), 4);
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn history_cursors_page_forward_and_backward_through_committed_revisions() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let project = Uuid::now_v7();
    command(&cell, created(project)).await;
    for i in 0..12 {
        command(
            &cell,
            Command::Item {
                project,
                version: 0,
                item: Item {
                    subject: None,
                    title: format!("Work {i}"),
                    body: String::new(),
                    ..entry(1)
                },
            },
        )
        .await;
    }
    let first = history(&cell, project, Some(0)).await;
    assert_eq!(
        first
            .items
            .iter()
            .map(|item| item.event.version)
            .collect::<Vec<_>>(),
        (1..=10).collect::<Vec<_>>()
    );
    assert_eq!(first.next, Some(10));
    let next = history(&cell, project, first.next).await;
    assert_eq!(
        next.items
            .iter()
            .map(|item| item.event.version)
            .collect::<Vec<_>>(),
        vec![11, 12, 13]
    );
    let newest = history(&cell, project, None).await;
    assert_eq!(newest.items.first().unwrap().event.version, 13);
    assert_eq!(newest.next, Some(4));
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn item_revision_preparation_resumes_after_native_restart() {
    use crate::cells::repository::collaboration::lifecycle::{
        LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
    };
    use cellar::sdk::{NodeOutcome, ShutdownMode};
    use integration::{Historical, HistoricalState};
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let started = crate::cells::runtime::test_node(directory.path(), address).await;
    started.client.initialize(repository).await.unwrap();
    let cell = started.client.repository(repository).unwrap();
    let project = Uuid::now_v7();
    command(&cell, created(project)).await;
    for i in 0..65 {
        command(
            &cell,
            Command::Item {
                project,
                version: 0,
                item: Item {
                    subject: None,
                    title: format!("Existing {i}"),
                    body: String::new(),
                    ..entry(1)
                },
            },
        )
        .await;
    }
    cell.client
        .command::<Historical>(&cell.target, identity(), HistoricalState::NoItemRevisions)
        .await
        .unwrap();
    let migrating = cell
        .client
        .command::<preparation::Prepare>(
            &cell.target,
            identity(),
            PrepareLifecycleInput { version: 0 },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        migrating,
        PrepareLifecycleOutcome::Applied(LifecycleStatus::Migrating {
            version: 1,
            copied: 64
        })
    );
    assert!(
        cell.client
            .query::<GetProject>(&cell.target, None, project)
            .await
            .is_err()
    );
    let NodeOutcome::Stopped(report) = started.node.shutdown(ShutdownMode::Preserve).await.unwrap()
    else {
        panic!("native node did not stop");
    };
    assert!(report.cells_drained && !report.drain_timed_out);
    let restored = crate::cells::runtime::test_node(directory.path(), address).await;
    let cell = restored.client.repository(repository).unwrap();
    assert_eq!(
        cell.client
            .query::<preparation::GetState>(&cell.target, None, ())
            .await
            .unwrap()
            .output,
        LifecycleStatus::Migrating {
            version: 1,
            copied: 64
        }
    );
    cell.client
        .command::<preparation::Prepare>(
            &cell.target,
            identity(),
            PrepareLifecycleInput { version: 1 },
        )
        .await
        .unwrap();
    let saved = page(&cell, project).await;
    assert_eq!((saved.total, saved.project.version), (65, 66));
    assert!(saved.items.iter().all(|row| row.version == 1));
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

pub(crate) struct RetainedState;
impl Read for RetainedState {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 66613;
    type Input = (Uuid, Uuid);
    type Output = (Option<serde_json::Value>, Vec<String>);

    fn execute(
        context: &mut Transaction<'_>,
        (request, project): Self::Input,
    ) -> Result<Self::Output> {
        let receipt = context.document(&format!("projects/v1/submissions/{request}"))?;
        let rows = context.query(
            "SELECT data FROM planning_history WHERE project=? ORDER BY version",
            &[id(project)],
        )?;
        let events = rows
            .rows
            .iter()
            .map(|row| result_text(row, 0))
            .collect::<Result<_>>()?;
        Ok((receipt, events))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn project_account_receipt_and_history_survive_alias_replay_and_native_restart() {
    use cellar::sdk::{NodeOutcome, ShutdownMode};
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let repository = Uuid::now_v7();
    let started = crate::cells::runtime::test_node(directory.path(), address).await;
    started.client.initialize(repository).await.unwrap();
    let cell = started.client.repository(repository).unwrap();
    let project = Uuid::now_v7();
    let request = Request {
        request_id: Uuid::now_v7(),
        actor: actor(),
        can_write: true,
        can_triage: false,
        issue_type: None,
        command: created(project),
        cancel: false,
    };
    let applied = cell
        .client
        .command::<Change>(&cell.target, identity(), request.clone())
        .await
        .unwrap()
        .output;
    assert!(matches!(applied, Outcome::Applied { version: 1, .. }));
    let stored = cell
        .client
        .query::<RetainedState>(&cell.target, None, (request.request_id, project))
        .await
        .unwrap()
        .output;
    // The retained account-v2 contract serializes AccountAuthority, never the
    // RepositoryActor wrapper or its qualified historical attribution.
    let expected_digest = blake3::Hash::from_bytes(blake3::derive_key(
        "crab repository project account command v2",
        &serde_json::to_vec(&(authority(), &request.command)).unwrap(),
    ))
    .to_hex()
    .to_string();
    assert_eq!(
        stored.0,
        Some(serde_json::json!({"digest":expected_digest,"outcome":applied}))
    );
    let raw: crate::cells::planning::Event = serde_json::from_str(&stored.1[0]).unwrap();
    let crate::cells::planning::Actor::Repository { author } = raw.actor else {
        panic!("repository history lost its recorded author");
    };
    assert_eq!(author, request.actor.attribution);
    let NodeOutcome::Stopped(report) = started.node.shutdown(ShutdownMode::Preserve).await.unwrap()
    else {
        panic!("native node did not stop");
    };
    assert!(report.cells_drained && !report.drain_timed_out);
    let restored = crate::cells::runtime::test_node(directory.path(), address).await;
    let cell = restored.client.repository(repository).unwrap();
    let mut alias = request.clone();
    alias.actor.attribution = RepositoryAuthor {
        issuer: "https://another-provider.test".into(),
        subject: "different-subject".into(),
        name: "Updated display name".into(),
    };
    assert_eq!(
        cell.client
            .command::<Change>(&cell.target, identity(), alias.clone())
            .await
            .unwrap()
            .output,
        applied
    );
    for other in [
        crate::auth::ActorAuthority::Account {
            account: Uuid::from_u128(2),
        },
        crate::auth::ActorAuthority::Local,
    ] {
        let mut collision = request.clone();
        collision.actor.authority = other;
        assert_eq!(
            cell.client
                .command::<Change>(&cell.target, identity(), collision)
                .await
                .unwrap()
                .output,
            Outcome::RequestConflict
        );
    }
    let after = cell
        .client
        .query::<RetainedState>(&cell.target, None, (request.request_id, project))
        .await
        .unwrap()
        .output;
    assert_eq!(after, stored);
    let events = history(&cell, project, Some(0)).await;
    assert_eq!(events.items.len(), 1);
    assert_eq!(events.items[0].actor, request.actor);
    assert_eq!(
        serde_json::to_string(&events.items[0].event).unwrap(),
        stored.1[0]
    );
    // Fresh work under an alias gets its recorded attribution and the same
    // account UUID; a different account can contribute without becoming Alice.
    alias.request_id = Uuid::now_v7();
    alias.command = Command::Edit {
        project,
        version: 1,
        definition: page(&cell, project).await.project.definition,
        archived: false,
    };
    cell.client
        .command::<Change>(&cell.target, identity(), alias.clone())
        .await
        .unwrap();
    let mut distinct = alias.clone();
    distinct.request_id = Uuid::now_v7();
    distinct.actor.authority = crate::auth::ActorAuthority::Account {
        account: Uuid::from_u128(2),
    };
    if let Command::Edit { version, .. } = &mut distinct.command {
        *version = 2;
    }
    cell.client
        .command::<Change>(&cell.target, identity(), distinct.clone())
        .await
        .unwrap();
    let events = history(&cell, project, Some(0)).await;
    assert_eq!(
        events
            .items
            .iter()
            .map(|event| event.actor.authority)
            .collect::<Vec<_>>(),
        vec![
            request.actor.authority,
            alias.actor.authority,
            distinct.actor.authority
        ]
    );
    assert_eq!(
        events.items[1].actor.attribution,
        events.items[2].actor.attribution
    );
    let NodeOutcome::Stopped(report) = restored
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .unwrap()
    else {
        panic!("restored native node did not stop");
    };
    assert!(report.cells_drained && !report.drain_timed_out);
}

#[tokio::test(flavor = "multi_thread")]
async fn organization_issue_reservations_require_the_same_human_owner_or_explicit_local_authority()
{
    use super::super::organization_issue as source;
    use crate::auth::ActorAuthority;
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let organization = Uuid::now_v7();
    let project = Uuid::now_v7();
    for authority in [
        ActorAuthority::Account {
            account: Uuid::from_u128(2),
        },
        ActorAuthority::Automation {
            organization,
            identity: Uuid::now_v7(),
        },
        ActorAuthority::Integration {
            repository: server.repositories.values()[0].id,
            integration: Uuid::now_v7(),
        },
    ] {
        let request_id = Uuid::now_v7();
        let request = source::Request {
            organization,
            project,
            request_id,
            actor_id: Uuid::from_u128(1),
            actor: RepositoryActor {
                authority,
                attribution: actor().attribution,
            },
            title: "Reject an unrelated reservation owner".into(),
            body: String::new(),
            type_id: None,
            ownership_epoch: 0,
            issue_type: None,
            can_write: true,
            cancel: false,
        };
        assert!(
            cell.client
                .command::<source::Publish>(&cell.target, identity(), request)
                .await
                .is_err()
        );
        assert_eq!(
            cell.client
                .query::<source::GetCreatedIssue>(&cell.target, None, (organization, request_id))
                .await
                .unwrap()
                .output,
            None
        );
    }
    let request_id = Uuid::now_v7();
    let local = RepositoryActor {
        authority: ActorAuthority::Local,
        attribution: actor().attribution,
    };
    let output = cell
        .client
        .command::<source::Publish>(
            &cell.target,
            identity(),
            source::Request {
                organization,
                project,
                request_id,
                actor_id: Uuid::now_v7(),
                actor: local.clone(),
                title: "Explicit local planning".into(),
                body: String::new(),
                type_id: None,
                ownership_epoch: 0,
                issue_type: None,
                can_write: true,
                cancel: false,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(output, source::Outcome::Created { number: 1 });
    let issue = cell
        .client
        .query::<crate::cells::repository::GetIssue>(&cell.target, None, 1)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(issue.author, local);
    fixtures::close(&server).await;
}
