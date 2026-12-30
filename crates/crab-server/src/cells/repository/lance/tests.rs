use cellule::sdk::ShutdownMode;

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

pub(in crate::cells::repository) struct SeedLedger;

impl Mutation for SeedLedger {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 550;
    type Input = Vec<Entry>;
    type Output = ();

    fn execute(cx: &mut Transaction<'_>, entries: Self::Input) -> Result<MutationResult<()>> {
        cx.put_document("lance/managed/v1", &entries)?;
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_single_ledger_migrates_without_changing_the_original_receipt() {
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let scope = Scope {
        repository,
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let mut snapshot = plan(scope);
    snapshot.files.clear();
    let entries = (0..32)
        .map(|_| Entry {
            plan: Plan {
                request_id: Uuid::now_v7(),
                ..snapshot.clone()
            },
            scope,
            digest: "c".repeat(64),
            actor: actor(),
            readers: vec![actor()],
            expires: DAY,
            state: State::Attached,
            uploaded: 0,
            commit: Some(snapshot.parent.clone()),
        })
        .collect::<Vec<_>>();
    let first = entries[0].plan.clone();
    node.client
        .command::<SeedLedger>(repository, app::mutation_identity().unwrap(), entries)
        .await
        .unwrap();
    let inspect = || {
        node.client
            .query::<Inspect>(repository, None, (scope, first.request_id))
    };
    let before = inspect().await.unwrap().output.unwrap().0;
    let reserve = |plan: Plan| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            (
                scope,
                plan.request_id,
                actor(),
                Action::Reserve(Box::new(plan)),
            ),
        )
    };
    let last = reserve(snapshot).await.unwrap().output.unwrap();
    let replay = reserve(first.clone()).await.unwrap().output.unwrap();
    assert!(
        before.plan == replay.plan
            && before.digest == replay.digest
            && before.readers == replay.readers
    );
    let page = node
        .client
        .query::<History>(repository, None, (scope, 0))
        .await
        .unwrap()
        .output;
    assert_eq!(page.requests[0], first.request_id);
    assert_eq!(page.next, Some(32));
    let end = node
        .client
        .query::<History>(repository, None, (scope, 32))
        .await
        .unwrap()
        .output;
    assert_eq!(end.requests, vec![last.plan.request_id]);
    assert_eq!(end.next, None);
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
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
    let permissions = |target| {
        node.client
            .query::<Permissions>(repository, None, (target, plan.table))
    };
    let mut policy = permissions(scope).await.unwrap().output.unwrap();
    policy.grants = serde_json::from_value(serde_json::json!([
        {"identity": actor(), "rights": ["select", "insert"]}
    ]))
    .unwrap();
    let replace = |policy| {
        node.client.command::<ReplaceGrants>(
            repository,
            app::mutation_identity().unwrap(),
            (actor(), policy),
        )
    };
    let mut saved = replace(policy).await.unwrap().output.unwrap();
    assert!(saved.allows(&actor(), Right::Select) && saved.allows(&actor(), Right::Insert));
    assert!(!saved.allows(&actor(), Right::Update) && !saved.allows(&actor(), Right::Delete));
    let moved_scope = Scope {
        placement_generation: 2,
        ..scope
    };
    assert!(
        !permissions(moved_scope)
            .await
            .unwrap()
            .output
            .unwrap()
            .allows(&actor(), Right::Select)
    );
    saved.grants.clear();
    assert!(
        !replace(saved)
            .await
            .unwrap()
            .output
            .unwrap()
            .allows(&actor(), Right::Select)
    );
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
    let mut other = plan.clone();
    other.request_id = Uuid::now_v7();
    let attempt = |a| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            (scope, other.request_id, actor(), a),
        )
    };
    attempt(Action::Reserve(Box::new(other.clone())))
        .await
        .unwrap()
        .output
        .unwrap();
    // Three reservations fit, including the first one. A rejected fourth
    // cannot leave an ID behind or consume the remainder of the quota.
    let mut third = plan.clone();
    third.request_id = Uuid::now_v7();
    let reserve_plan = |plan: Plan| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            (
                scope,
                plan.request_id,
                actor(),
                Action::Reserve(Box::new(plan)),
            ),
        )
    };
    assert!(reserve_plan(third.clone()).await.unwrap().output.is_some());
    third.request_id = Uuid::now_v7();
    assert!(reserve_plan(third.clone()).await.unwrap().output.is_none());
    third.files.clear();
    assert!(reserve_plan(third).await.unwrap().output.is_some());
    for part in 0..18 {
        attempt(Action::Uploaded(part))
            .await
            .unwrap()
            .output
            .unwrap();
    }
    attempt(Action::Seal).await.unwrap().output.unwrap();
    assert!(attempt(Action::Publish).await.unwrap().output.is_none());
    assert!(attempt(Action::Abort).await.unwrap().output.unwrap().state == State::Aborted);
    let oid = "f".repeat(40);
    let replacement = IdentityKey {
        subject: "successor".into(),
        ..actor()
    };
    assert!(
        change(moved, replacement.clone(), Action::Receipt(oid.clone()))
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert!(
        node.client
            .command::<Reconcile>(
                repository,
                app::mutation_identity().unwrap(),
                (moved, id, oid.clone())
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    use crate::cells::repository::file_commands as commands;
    let binding = entry.binding("original".into());
    let intended = commands::Intended {
        reference: plan.branch.clone(),
        old: Some(plan.parent.clone()),
        new: oid.clone(),
        plan_id: binding.plan().unwrap(),
    };
    let reservation = commands::Reservation {
        binding: binding.clone(),
        author: commands::Author {
            name: "Writer".into(),
            email: "writer@example.test".into(),
        },
    };
    node.client
        .command::<commands::Reserve>(repository, app::mutation_identity().unwrap(), reservation)
        .await
        .unwrap();
    node.client
        .command::<commands::Freeze>(
            repository,
            app::mutation_identity().unwrap(),
            commands::FreezeInput {
                binding: binding.clone(),
                intended,
            },
        )
        .await
        .unwrap();
    let destination = Scope {
        placement_generation: 2,
        ..moved
    };
    let queued = || {
        node.client
            .query::<Unsettled>(repository, None, (scope, None))
    };
    assert_eq!(queued().await.unwrap().output, vec![id]);
    let pending = node
        .client
        .query::<Pending>(repository, None, (destination, None, 0))
        .await
        .unwrap()
        .output
        .0;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].binding, binding);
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
    assert!(queued().await.unwrap().output.is_empty());
    let (recovered, ready) = node
        .client
        .query::<Inspect>(repository, None, (moved, id))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(!ready && recovered.commit.as_ref() == Some(&oid) && recovered.digest == entry.digest);
    action(Action::Readers(vec![actor()]))
        .await
        .unwrap()
        .output
        .unwrap();
    let recover = |target, hash| {
        node.client.command::<Reconcile>(
            repository,
            app::mutation_identity().unwrap(),
            (target, id, hash),
        )
    };
    assert!(
        recover(destination, "e".repeat(40))
            .await
            .unwrap()
            .output
            .is_none()
    );
    let saved = recover(destination, oid.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(saved.scope == destination && saved.readers.is_empty() && saved.digest == entry.digest);
    assert!(recover(scope, oid.clone()).await.unwrap().output.is_none());
    assert!(action(Action::Receipt(oid)).await.unwrap().output.is_none());
    assert!(
        node.client
            .query::<Pending>(repository, None, (destination, None, 0))
            .await
            .unwrap()
            .output
            .0
            .is_empty()
    );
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
            scope,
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

#[test]
fn only_published_parents_with_matching_manifests_supply_overlay_data() {
    let scope = Scope {
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let mut parent = plan(scope);
    parent.files.get_mut("_versions/2.manifest").unwrap()[0].bytes = 128;
    let mut next = plan(scope);
    next.table = parent.table;
    next.version = 2;
    next.manifest_sha256 = "a".repeat(64);
    next.parent = "f".repeat(40);
    next.files = next
        .files
        .into_iter()
        .map(|(name, parts)| {
            (
                name.replace("1-abc", "2-def")
                    .replace("2.manifest", "3.manifest")
                    .replace("a.lance", "b.lance"),
                parts,
            )
        })
        .collect();
    let mut published = Entry {
        scope,
        plan: parent,
        state: State::Published,
        commit: Some(next.parent.clone()),
        digest: "c".repeat(64),
        actor: actor(),
        readers: vec![],
        expires: 0,
        uploaded: 0,
    };
    let lineage =
        |entry: &Entry, plan: &Plan| ancestors(std::slice::from_ref(entry), plan, Some(plan.scope));
    assert_eq!(lineage(&published, &next).unwrap().len(), 1);
    let mut collision = next.clone();
    collision
        .files
        .insert("data/a.lance".into(), next.files["data/b.lance"].clone());
    assert!(lineage(&published, &collision).is_none());
    let mut stale = next.clone();
    stale.scope.ownership_epoch += 1;
    assert!(lineage(&published, &stale).is_none());
    stale = next.clone();
    stale.manifest_sha256 = "0".repeat(64);
    assert!(lineage(&published, &stale).is_none());
    published.state = State::Publishing;
    assert!(lineage(&published, &next).unwrap().is_empty());
}

#[test]
fn moving_a_receipt_preserves_intent_and_fences_old_writers_and_grants() {
    let source = Scope {
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let destination = Scope {
        placement_generation: 2,
        ..source
    };
    let mut entry = Entry {
        scope: source,
        plan: plan(source),
        digest: "b".repeat(64),
        actor: actor(),
        readers: vec![actor()],
        state: State::Publishing,
        commit: None,
        expires: DAY,
        uploaded: (1 << 18) - 1,
    };
    let key = entry.object(0);
    let oid = "c".repeat(40);
    assert!(entry.reconcile(destination, oid.clone(), DAY));
    assert!(entry.scope == destination && entry.plan.scope == source && entry.readers.is_empty());
    assert_eq!(entry.object(0), key);
    entry.readers.push(actor());
    assert!(entry.reconcile(destination, oid.clone(), DAY));
    assert!(!entry.readers.is_empty());
    assert!(!entry.reconcile(source, oid.clone(), DAY));
    assert!(!entry.reconcile(destination, "d".repeat(40), DAY));
    assert!(!entry.reconcile(
        Scope {
            repository: Uuid::now_v7(),
            ..destination
        },
        oid.clone(),
        DAY
    ));
    let transfer = Scope {
        ownership_epoch: 2,
        ..destination
    };
    assert!(entry.reconcile(transfer, oid.clone(), DAY));
    assert!(entry.readers.is_empty());
    assert!(!entry.reconcile(destination, oid, DAY));
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_replacement_and_revocation_fence_namespace_commits() {
    use namespace::{Commit, Intent, Open, Snapshot, Subject, Write};
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let scope = Scope {
        repository,
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let table = Uuid::now_v7();
    let open = |request, expected, admin| Open {
        name: ["default".into(), "test".into()],
        version: None,
        subject: Subject {
            scope,
            identity: actor(),
            admin,
        },
        intent: Some(Intent {
            request,
            expected,
            right: Right::Insert,
            digest: [1; 32],
        }),
    };
    let commit = |open| {
        node.client.command::<Commit>(
            repository,
            app::mutation_identity().unwrap(),
            Write {
                open,
                file: "YWJj".into(),
                rows: 1,
                affected: 1,
            },
        )
    };
    assert!(matches!(
        commit(open(table, 0, true)).await.unwrap().output,
        Snapshot::Applied(_)
    ));
    let rights = serde_json::from_value(serde_json::json!([
        {"identity":actor(),"rights":["insert"]}
    ]))
    .unwrap();
    let replace = |policy| {
        node.client.command::<ReplaceGrants>(
            repository,
            app::mutation_identity().unwrap(),
            (actor(), policy),
        )
    };
    let mut policy = replace(Policy {
        scope,
        table,
        revision: 0,
        grants: rights,
    })
    .await
    .unwrap()
    .output
    .unwrap();
    let pending = open(Uuid::now_v7(), 1, false);
    assert!(matches!(
        node.client
            .query::<namespace::Load>(repository, None, pending.clone())
            .await
            .unwrap()
            .output,
        Snapshot::Current(_, _)
    ));
    policy.grants.clear();
    replace(policy).await.unwrap().output.unwrap();
    assert!(matches!(
        commit(pending).await.unwrap().output,
        Snapshot::Forbidden
    ));
    let (a, b) = tokio::join!(
        commit(open(Uuid::now_v7(), 1, true)),
        commit(open(Uuid::now_v7(), 1, true))
    );
    let outcomes = [a.unwrap().output, b.unwrap().output];
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result,Snapshot::Applied(r) if r.version == 2))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result, Snapshot::Conflict))
            .count(),
        1
    );
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

pub(in crate::cells::repository) struct AgeVersions;

impl Mutation for AgeVersions {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 552;
    type Input = Uuid;
    type Output = ();

    fn execute(cx: &mut Transaction<'_>, table: Uuid) -> Result<MutationResult<()>> {
        for version in 1..=9 {
            let key = format!("{}/version/{table}/{version}", namespace::ROOT);
            let mut receipt = cx.document::<namespace::Receipt>(&key)?.unwrap();
            receipt.created_ms = cx.now_ms() - DAY - 1;
            cx.put_document(&key, &receipt)?;
        }
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_reclaims_only_detached_segments_after_grace_and_confirmation() {
    use namespace::{Commit, Intent, Open, Snapshot, Subject, Write};
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let scope = Scope {
        repository,
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let table = Uuid::now_v7();
    let open = Open {
        name: ["default".into(), "test".into()],
        version: None,
        subject: Subject {
            scope,
            identity: actor(),
            admin: true,
        },
        intent: None,
    };
    for expected in 0..9 {
        let intent = Intent {
            request: if expected == 0 { table } else { Uuid::now_v7() },
            expected,
            right: Right::Insert,
            digest: [1; 32],
        };
        let write = Write {
            open: Open {
                intent: Some(intent),
                ..open.clone()
            },
            file: "YWJj".into(),
            rows: if expected == 8 { 9 } else { 1 },
            affected: 1,
        };
        let result = node
            .client
            .command::<Commit>(repository, app::mutation_identity().unwrap(), write)
            .await
            .unwrap()
            .output;
        assert!(matches!(result, Snapshot::Applied(_)));
    }
    let retire = |request| {
        node.client.command::<retention::Retire>(
            repository,
            app::mutation_identity().unwrap(),
            (
                scope,
                table,
                actor(),
                serde_json::from_value(request).unwrap(),
            ),
        )
    };
    let preview = || async {
        serde_json::to_value(
            retire(serde_json::json!({"keep":1}))
                .await
                .unwrap()
                .output
                .unwrap(),
        )
        .unwrap()
    };
    let early = preview().await;
    assert_eq!(early["bytes"], 0);
    node.client
        .command::<AgeVersions>(repository, app::mutation_identity().unwrap(), table)
        .await
        .unwrap();
    assert!(
        retire(serde_json::json!({"keep":1,"confirm":early}))
            .await
            .unwrap()
            .output
            .is_none()
    );
    let dry = preview().await;
    assert_eq!(dry["bytes"], 24);
    let applied = retire(serde_json::json!({"keep":1,"confirm":dry}))
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(serde_json::to_value(applied).unwrap(), dry);
    assert_eq!(preview().await["bytes"], 0);
    for version in [1, 8, 9] {
        let read = Open {
            version: Some(version),
            ..open.clone()
        };
        let result = node
            .client
            .query::<namespace::Load>(repository, None, read)
            .await
            .unwrap()
            .output;
        assert!(match result {
            Snapshot::Missing => version != 9,
            Snapshot::Current(receipt, files) =>
                version == 9 && receipt.rows == 9 && files.len() == 1,
            _ => false,
        });
    }
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}
