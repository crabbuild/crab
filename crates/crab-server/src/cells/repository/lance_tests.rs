use cellar::sdk::ShutdownMode;

use super::*;
use crate::{app, cells::runtime};

fn plan(scope: Scope) -> Plan {
    let part = Part {
        bytes: PART_BYTES,
        sha256: "a".repeat(64),
    };
    Plan {
        scope,
        request_id: Uuid::now_v7(),
        table: Uuid::now_v7(),
        branch: "refs/heads/test".into(),
        parent: "a".repeat(40),
        config: "default".into(),
        split: "train".into(),
        version: 1,
        manifest_sha256: "b".repeat(64),
        files: BTreeMap::from([
            ("_transactions/1-abc.txn".into(), vec![part.clone()]),
            ("_versions/2.manifest".into(), vec![part.clone()]),
            ("data/a.lance".into(), vec![part; 16]),
        ]),
    }
}

fn actor() -> IdentityKey {
    IdentityKey {
        issuer: "test".into(),
        subject: "writer".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_receipt_survives_replay_and_rejects_changed_intent_and_epoch() {
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let scope = Scope {
        repository,
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let plan = plan(scope);
    let id = plan.request_id;
    let change = |scope, actor, action| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            (scope, id, actor, action),
        )
    };
    let action = |a| change(scope, actor(), a);
    let reserve = Action::Reserve(Box::new(plan.clone()));
    let entry = action(reserve).await.unwrap().output.unwrap();
    assert!(entry.state == State::Uploading);
    let mut changed = plan.clone();
    changed.parent = "c".repeat(40);
    assert!(
        action(Action::Reserve(Box::new(changed)))
            .await
            .unwrap()
            .output
            .is_none()
    );
    let moved = Scope {
        ownership_epoch: 2,
        ..scope
    };
    assert!(
        change(moved, actor(), Action::Abort)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let other = IdentityKey {
        subject: "reader".into(),
        ..actor()
    };
    assert!(
        change(scope, other, Action::Abort)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert!(action(Action::Seal).await.unwrap().output.is_none());
    for i in std::iter::once(0).chain(0..18) {
        assert!(action(Action::Uploaded(i)).await.unwrap().output.is_some());
    }
    assert!(action(Action::Seal).await.unwrap().output.unwrap().state == State::Sealed);
    assert!(action(Action::Publish).await.unwrap().output.unwrap().state == State::Publishing);
    assert!(action(Action::Abort).await.unwrap().output.is_none());
    let oid = "f".repeat(40);
    for _ in 0..2 {
        let receipt = action(Action::Receipt(oid.clone()))
            .await
            .unwrap()
            .output
            .unwrap();
        assert_eq!(receipt.commit.as_ref(), Some(&oid));
    }
    assert!(
        action(Action::Receipt("e".repeat(40)))
            .await
            .unwrap()
            .output
            .is_none()
    );
    let (recovered, ready) = node
        .client
        .query::<Inspect>(repository, None, (moved, id))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(!ready && recovered.commit == Some(oid) && recovered.digest == entry.digest);
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

#[test]
fn only_unpublished_parts_can_expire_after_grace() {
    let scope = Scope {
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement_generation: 1,
    };
    for state in [
        State::Uploading,
        State::Sealed,
        State::Publishing,
        State::Published,
        State::Attached,
    ] {
        let mut entry = Entry {
            plan: plan(scope),
            actor: actor(),
            readers: vec![],
            digest: String::new(),
            expires: DAY,
            uploaded: 0,
            state,
            commit: None,
        };
        assert!(!entry.change(Action::Reclaim, DAY));
        assert_eq!(
            entry.change(Action::Reclaim, 2 * DAY),
            matches!(state, State::Uploading | State::Sealed)
        );
        assert!(!entry.change(Action::Reclaim, 3 * DAY));
    }
}
