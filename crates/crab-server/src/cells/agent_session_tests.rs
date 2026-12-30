use super::{identity, lose_responses, stop};
use crate::cells::{
    Address, Error,
    agents::{Ask, FirstTurn, Inspect, Key, Start, Status},
    directory::IdentityKey,
    repository::agents::{Admission, Admit},
    runtime, unix_now_ms,
};
use std::{
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};
use uuid::Uuid;

fn ask(repository: Uuid) -> Ask {
    Ask {
        repository,
        actor: IdentityKey {
            issuer: "urn:crab:test".into(),
            subject: "alice".into(),
        },
        owner_epoch: 1,
        request_id: Uuid::now_v7(),
        session_minutes: None,
        login: [7; 32],
        issue: None,
        selection: None,
        branch: "refs/heads/main".into(),
        expected_head: "a".repeat(40),
        develop: false,
        execute: false,
        profile_digest: "b".repeat(64),
        prompt: "Where is this branch published?".into(),
    }
}

#[test]
fn addresses_require_two_canonical_nonzero_ids() {
    let key = Key {
        repository: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    let address = Address::AgentSession(key);
    assert_eq!(Address::parse(&address.path()).unwrap(), address);
    for invalid in [
        format!("{}:{}", Uuid::nil(), key.session),
        format!("{}:{}", key.repository, Uuid::nil()),
        format!("{}:{}", key.repository.simple(), key.session),
        key.session.to_string(),
        format!("{}/extra", key.name()),
    ] {
        assert!(Address::parse(&format!("/agent-sessions/{invalid}")).is_err());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repository_delivers_one_private_session_for_concurrent_submissions() {
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = public.local_addr().unwrap();
    let node = runtime::test_node(local.path(), addr).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let input = ask(repository);
    let submit = || {
        node.client
            .command::<Admit>(repository, identity(), input.clone())
    };
    let (first, other) = tokio::join!(submit(), submit());
    let Admission::Accepted(key) = first.unwrap().output else {
        panic!("empty queue refused a turn")
    };
    assert_eq!(other.unwrap().output, Admission::Accepted(key));
    let address = Address::AgentSession(key);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let result = node
                .client
                .query::<Inspect>(address, None, (key, input.actor.clone(), 1))
                .await;
            if let Ok(read) = result {
                assert_eq!(read.output, Status::Queued);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let mut changed = input.clone();
    changed.prompt.push('?');
    assert!(matches!(
        node.client
            .command::<Admit>(repository, identity(), changed)
            .await,
        Err(Error::RequestConflict)
    ));
    let mut bob = input.clone();
    bob.actor.subject = "bob".into();
    for (actor, epoch) in [(bob.actor.clone(), 1), (input.actor.clone(), 2)] {
        assert!(matches!(
            node.client
                .query::<Inspect>(address, None, (key, actor, epoch))
                .await,
            Err(Error::AccessDenied)
        ));
    }
    for next in [bob, ask(repository), ask(repository)] {
        let result = node
            .client
            .command::<Admit>(repository, identity(), next)
            .await
            .unwrap();
        assert!(matches!(result.output,Admission::Accepted(other) if other != key));
    }
    assert_eq!(
        node.client
            .command::<Admit>(repository, identity(), ask(repository))
            .await
            .unwrap()
            .output,
        Admission::Full
    );
    stop(node.node).await;

    let restored = runtime::test_node(local.path(), addr).await;
    let replay = restored
        .client
        .command::<Admit>(repository, identity(), input.clone())
        .await
        .unwrap();
    assert_eq!(replay.output, Admission::Accepted(key));
    assert_eq!(
        restored
            .client
            .query::<Inspect>(address, None, (key, input.actor, 1))
            .await
            .unwrap()
            .output,
        Status::Queued
    );
    stop(restored.node).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_start_reply_survives_restart_and_a_new_transport_identity() {
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = public.local_addr().unwrap();
    let node = runtime::test_node_with_application(
        local.path(),
        addr,
        lose_responses(Arc::new(AtomicUsize::new(3))),
    )
    .await;
    let key = Key {
        repository: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    let address = Address::AgentSession(key);
    let mut turn = FirstTurn {
        key,
        ask: ask(key.repository),
        created_ms: unix_now_ms().unwrap(),
    };
    let result = node
        .client
        .command::<Start>(address, identity(), turn.clone())
        .await;
    assert!(matches!(result, Err(Error::Pending { .. })));
    stop(node.node).await;

    let restored = runtime::test_node(local.path(), addr).await;
    let client = &restored.client;
    assert_eq!(
        client
            .query::<Inspect>(address, None, (key, turn.ask.actor.clone(), 1))
            .await
            .unwrap()
            .output,
        Status::Queued
    );
    let saved = client
        .command::<Start>(address, identity(), turn.clone())
        .await
        .unwrap();
    assert_eq!(saved.output, key);
    assert_eq!(saved.receipt.revision, 1);
    turn.created_ms += 1;
    assert!(matches!(
        client
            .command::<Start>(address, identity(), turn.clone())
            .await,
        Err(Error::RequestConflict)
    ));
    let other = Address::AgentSession(Key {
        session: Uuid::now_v7(),
        ..key
    });
    assert!(matches!(
        client.command::<Start>(other, identity(), turn).await,
        Err(Error::Invalid(_))
    ));
    assert!(client.initialize(other).await.is_err());
    stop(restored.node).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_keeps_the_start_receipt_without_reopening_a_turn() {
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let key = Key {
        repository: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    let address = Address::AgentSession(key);
    let mut turn = FirstTurn {
        key,
        ask: ask(key.repository),
        created_ms: unix_now_ms().unwrap() - crate::cells::agents::QUEUE_MS,
    };
    let start = |input| node.client.command::<Start>(address, identity(), input);
    assert!(matches!(start(turn.clone()).await, Err(Error::Expired)));
    turn.created_ms = unix_now_ms().unwrap() - crate::cells::agents::QUEUE_MS + 5_000;
    start(turn.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            let read = node
                .client
                .query::<Inspect>(address, None, (key, turn.ask.actor.clone(), 1))
                .await
                .unwrap();
            if read.receipt.revision == 2 {
                assert_eq!(read.output, Status::Expired);
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let replay = start(turn.clone()).await.unwrap();
    assert_eq!(replay.receipt.revision, 2);
    turn.ask.prompt.push('?');
    assert!(matches!(start(turn).await, Err(Error::RequestConflict)));
    stop(node.node).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_and_tool_receipt_survive_restart_and_fence_other_attempts() {
    use crate::cells::agents::{Change, History, Part, Record, Update, Usage};
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = public.local_addr().unwrap();
    let node = runtime::test_node(local.path(), addr).await;
    let key = Key {
        repository: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    let address = Address::AgentSession(key);
    let mut ask = ask(key.repository);
    ask.execute = true;
    let actor = ask.actor.clone();
    let turn = FirstTurn {
        key,
        ask,
        created_ms: unix_now_ms().unwrap(),
    };
    node.client
        .command::<Start>(address, identity(), turn)
        .await
        .unwrap();
    let attempt = Uuid::now_v7();
    let apply = |attempt, revision, change| {
        node.client.command::<Update>(
            address,
            identity(),
            Update {
                key,
                actor: actor.clone(),
                epoch: 1,
                attempt,
                revision,
                change,
            },
        )
    };
    assert_eq!(
        apply(attempt, 1, Change::Claim).await.unwrap().output,
        Some(1)
    );
    assert_eq!(
        apply(Uuid::now_v7(), 1, Change::Claim)
            .await
            .unwrap()
            .output,
        None
    );
    let maximum = Usage {
        input: 500,
        output: 50,
        microusd: 10,
    };
    let reserve = || {
        Change::Append(Record::Reserved {
            digest: "a".repeat(64),
            maximum,
        })
    };
    assert_eq!(
        apply(Uuid::now_v7(), 1, reserve()).await.unwrap().output,
        None
    );
    assert_eq!(apply(attempt, 1, reserve()).await.unwrap().output, Some(2));
    assert_eq!(apply(attempt, 1, reserve()).await.unwrap().output, None);
    let part = Part::ToolCall {
        id: "one".into(),
        name: "read_issue".into(),
        arguments: serde_json::json!({"number":1}),
    };
    let decision = Record::Decision {
        continuation: None,
        part,
        usage: maximum,
    };
    assert_eq!(
        apply(attempt, 2, Change::Append(decision))
            .await
            .unwrap()
            .output,
        Some(3)
    );
    let receipt = |id: &str| {
        Change::Append(Record::Observation {
            id: id.into(),
            result: "saved".into(),
            files: None,
            listing_after: None,
            workspace_snapshot: None,
        })
    };
    assert!(matches!(
        apply(attempt, 3, receipt("two")).await,
        Err(Error::RequestConflict)
    ));
    let stop_worker = Change::Append(Record::Interrupted(crate::cells::agents::Failure::Worker));
    assert_eq!(
        apply(attempt, 3, stop_worker).await.unwrap().output,
        Some(4)
    );
    let request_id = Uuid::now_v7();
    for _ in 0..2 {
        assert_eq!(
            apply(
                Uuid::nil(),
                4,
                Change::Resume {
                    request_id,
                    choice: None
                }
            )
            .await
            .unwrap()
            .output,
            Some(5)
        );
    }
    let next = Uuid::now_v7();
    assert_eq!(apply(next, 5, Change::Claim).await.unwrap().output, Some(5));
    assert_eq!(
        apply(attempt, 5, receipt("one")).await.unwrap().output,
        None
    );
    assert_eq!(
        apply(next, 5, receipt("one")).await.unwrap().output,
        Some(6)
    );
    stop(node.node).await;
    let restored = runtime::test_node(local.path(), addr).await;
    let history = restored
        .client
        .query::<History>(address, None, (key, actor, 1))
        .await
        .unwrap()
        .output;
    assert_eq!(history.usage().microusd, 10);
    assert!(
        matches!(history.records.last(),Some(Record::Observation{id,result, files:None,listing_after:None,workspace_snapshot:None}) if id=="one" && result=="saved")
    );
    stop(restored.node).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarification_survives_restart_without_renewing_expiry_or_consuming_failure_retries() {
    use crate::cells::agents::{Change, History, Part, Question, Record, Update, Usage};

    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let key = Key {
        repository: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    let address = Address::AgentSession(key);
    let mut turn = FirstTurn {
        key,
        ask: ask(key.repository),
        created_ms: unix_now_ms().unwrap(),
    };
    turn.ask.execute = true;
    turn.ask.session_minutes = Some(7 * 24 * 60);
    let deadline = turn.created_ms + 7 * 86_400_000;
    let actor = turn.ask.actor.clone();
    let node = runtime::test_node(local.path(), addr).await;
    node.client
        .command::<Start>(address, identity(), turn)
        .await
        .unwrap();
    let update = |attempt, revision, change| Update {
        key,
        actor: actor.clone(),
        epoch: 1,
        attempt,
        revision,
        change,
    };
    let apply = |input| node.client.command::<Update>(address, identity(), input);
    let maximum = Usage {
        input: 10,
        output: 2,
        microusd: 1,
    };
    let mut revision = 1;
    for i in 0..4 {
        if i > 0 {
            let resume = Change::Resume {
                request_id: Uuid::now_v7(),
                choice: Some(0),
            };
            let answer = update(Uuid::nil(), revision, resume);
            assert_eq!(apply(answer).await.unwrap().output, Some(revision + 1));
            revision += 1;
        }
        let attempt = Uuid::now_v7();
        let claim = update(attempt, revision, Change::Claim);
        assert_eq!(apply(claim).await.unwrap().output, Some(revision));
        let question = Question {
            question: format!("Choice {i}?"),
            choices: vec!["A".into(), "B".into()],
        };
        let part = Part::ToolCall {
            id: i.to_string(),
            name: "ask_user".into(),
            arguments: serde_json::to_value(&question).unwrap(),
        };
        for record in [
            Record::Reserved {
                digest: "a".repeat(64),
                maximum,
            },
            Record::Decision {
                continuation: None,
                part,
                usage: maximum,
            },
            Record::Waiting(question),
        ] {
            let append = update(attempt, revision, Change::Append(record));
            assert_eq!(apply(append).await.unwrap().output, Some(revision + 1));
            revision += 1;
        }
        let renew = update(attempt, revision, Change::Renew);
        assert_eq!(apply(renew).await.unwrap().output, None);
    }
    stop(node.node).await;
    let restored = runtime::test_node(local.path(), addr).await;
    let claim = update(Uuid::now_v7(), revision, Change::Claim);
    assert_eq!(
        restored
            .client
            .command::<Update>(address, identity(), claim)
            .await
            .unwrap()
            .output,
        None
    );
    let history = restored
        .client
        .query::<History>(address, None, (key, actor, 1))
        .await
        .unwrap()
        .output;
    assert_eq!(history.status(), "waiting");
    assert_eq!(history.deadline, deadline);
    assert!(
        matches!(history.records.last(),Some(Record::Waiting(q)) if q.question=="Choice 3?" && q.choices == ["A","B"])
    );
    stop(restored.node).await;
}
