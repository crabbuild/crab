use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    Capsule, CapsuleGitPack, CapsulePointer, CapsuleRefEdit, CapsuleRefHead, RootSnapshot,
};
use crab_storage::{Store, StoreLayout};
use serde_json::json;

use super::{
    authority::GROUP_TIME,
    record::{RECEIPT_LEAST_MS, RECEIPT_TTL_MS, RECEIPTS_KEPT, position},
    *,
};
use crate::{
    cells::{
        MutationIdentity, RepositoryCell,
        directory::IdentityKey,
        repository::{
            CreateIssueInput, ListDiscussions, ReplaceRepositoryLifecycle,
            ReplaceRepositoryLifecycleInput, RepositoryAuthor, SearchInput, issues,
            push_attribution, recent_pushes,
        },
    },
    server::Server,
    tests::server as fixtures,
};
use git_publication::{Completion, Decide, Decision, Finish, Head, Update};

fn identity() -> MutationIdentity {
    let now = crate::cells::unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    }
}

const MAIN: &str = "refs/heads/main";

/// Request digest that belongs to a plan number.
fn request(plan: u8) -> String {
    blake3::hash(&[plan]).to_hex().to_string()
}

fn oid(value: u8) -> String {
    format!("{value:040x}")
}

fn pusher() -> IdentityKey {
    IdentityKey {
        issuer: "issuer".into(),
        subject: "subject".into(),
    }
}

/// What a push of `main` tells about its pusher.
fn recent(push: &Submission) -> recent_pushes::RecordInput {
    let update = &push.entry.accepted.refs[0];
    recent_pushes::RecordInput {
        actor: pusher(),
        intent: recent_pushes::Intent {
            plan: push.transaction.plan_id().unwrap().into(),
            branches: vec![recent_pushes::Branch {
                name: update.name.clone(),
                oid: update.oid.clone().unwrap(),
            }],
            transaction: None,
        },
    }
}

/// Does to the log what only time or another version of the server does.
pub(in crate::cells::repository) struct Exercise;

#[derive(Default, Deserialize, Serialize)]
pub(in crate::cells::repository) struct Steps {
    /// Documents to store.
    documents: Vec<(String, serde_json::Value)>,
    /// Time that passes before the log is settled.
    wait_ms: i64,
    settle: Option<Mark>,
    /// Whose recent pushes to list.
    recent_of: Option<IdentityKey>,
}

impl Mutation for Exercise {
    const CLASS: &'static str = Append::CLASS;
    const ID: u32 = 65_506;
    type Input = Steps;
    /// Keys of the log afterwards, or the plans of the recent pushes.
    type Output = Vec<String>;

    fn execute(context: &mut Transaction<'_>, steps: Steps) -> Result<MutationResult<Vec<String>>> {
        for (key, document) in steps.documents {
            context.put_document(&key, &document)?;
        }
        context.wait(steps.wait_ms);
        if let Some(mark) = steps.settle {
            Settle::execute(context, mark)?;
        }
        if let Some(actor) = steps.recent_of {
            let recent = recent_pushes::List::execute(context, actor)?;
            let plans = recent.into_iter().map(|push| push.plan);
            return Ok(MutationResult::Success(plans.collect()));
        }
        Ok(MutationResult::Success(context.keys("git/log/")?))
    }
}

/// The answer to a push of a repository without webhooks.
fn accepted_at(sequence: u64) -> Outcome {
    Outcome::Accepted {
        sequence,
        delivers: false,
    }
}

/// One owner session that appends ref changes.
struct Owner {
    _server: std::sync::Arc<Server>,
    cell: RepositoryCell,
    layout: StoreLayout<Store>,
    root: RootSnapshot,
    epoch: u64,
    session: Uuid,
    opened: u64,
    applied: u64,
    seen: u64,
    heads: BTreeMap<String, CapsuleRefHead>,
}

impl Owner {
    async fn start() -> Self {
        let server = fixtures::fixture().await;
        let layout = server.repositories.values()[0].layout.clone();
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let cell = server
            .cells()
            .unwrap()
            .repository(server.repositories.values()[0].id)
            .unwrap();
        let mut owner = Self {
            _server: server,
            cell,
            layout,
            root,
            epoch: 0,
            session: Uuid::now_v7(),
            opened: 0,
            applied: 0,
            seen: 0,
            heads: BTreeMap::new(),
        };
        let page = owner.load(0).await;
        (owner.epoch, owner.opened) = (page.epoch, page.state.next);
        owner
    }

    async fn load(&self, after: u64) -> Page {
        let page = self
            .cell
            .client
            .query::<Load>(self.cell.target, None, after);
        page.await.unwrap().output
    }

    fn tip(&self, name: &str) -> Option<String> {
        let shown = self.heads.get(name)?.visible(&BTreeSet::new());
        shown.oid().map(str::to_owned)
    }

    /// Prepare the next move of `main`. `padding` sizes its leaf.
    async fn prepare(&self, plan: u8, padding: usize) -> (Group, Bytes) {
        // This fixture's empty root lacks the branch that the first push moves.
        let old = self.tip(MAIN).unwrap_or_else(|| "0".repeat(40));
        let edit = CapsuleRefEdit::new(MAIN, Some(old), Some(oid(plan)), None);
        self.prepare_edits(plan, vec![edit], padding).await
    }

    /// Prepare changes of refs to the given values.
    async fn change(&self, plan: u8, refs: &[(&str, Option<u8>)]) -> Group {
        let edits = refs.iter().map(|(name, value)| {
            let value = value.map(oid);
            CapsuleRefEdit::new(*name, self.tip(name), value, None)
        });
        self.prepare_edits(plan, edits.collect(), 64).await.0
    }

    async fn prepare_edits(
        &self,
        plan: u8,
        edits: Vec<CapsuleRefEdit>,
        padding: usize,
    ) -> (Group, Bytes) {
        let mut current = self.heads.clone();
        for edit in &edits {
            if let Some(old) = edit.expected_old()
                && !current.contains_key(edit.ref_name())
            {
                let epoch = self.root.record().root().ref_epoch().to_owned();
                let head =
                    CapsuleRefHead::from_root(edit.ref_name(), epoch, Some(old.to_owned()), None);
                current.insert(edit.ref_name().to_owned(), head.unwrap());
            }
        }
        let transaction = CapsuleTransaction::for_plan_attempt(
            self.root.record().digest(),
            &format!("{plan:064x}"),
            edits,
        )
        .unwrap();
        // No bytes of it repeat, as in a real pack.
        let mut content = vec![0; padding];
        let mut seed = blake3::Hasher::new();
        seed.update(&[plan]).finalize_xof().fill(&mut content);
        let pack = CapsuleGitPack::new(
            Bytes::from(content),
            Bytes::from_static(b"index"),
            Bytes::from_static(b"reverse"),
            Bytes::from_static(b"locator"),
            "4".repeat(40),
            1,
        );
        let capsule = Capsule::build(&transaction, vec![pack.unwrap()], Vec::new()).unwrap();
        let logged = crab_write::capsule_protocol::prepare_logged(
            &self.layout,
            &self.root,
            &transaction,
            capsule,
            &current,
            &BTreeMap::new(),
        )
        .await
        .unwrap();
        let bytes = logged.leaf.bytes().clone();
        let submission = Submission {
            authority: Authority::begin(),
            request: request(plan),
            seen: self.seen,
            events: Default::default(),
            replaces: false,
            transaction,
            entry: Entry {
                placement: 1,
                accepted: logged.accepted,
            },
            leaf: Some(Leaf::pack(&bytes).unwrap()),
            hints: Hints::default(),
            closure: None,
            webhooks: None,
        };
        (self.group(vec![submission]), bytes)
    }

    fn group(&self, pushes: Vec<Submission>) -> Group {
        Group {
            session: self.session,
            opened: self.opened,
            epoch: self.epoch,
            policy: PolicyVersion {
                protections: 0,
                rulesets: 0,
            },
            auto_merge: false,
            applied: self.applied,
            pushes,
        }
    }

    /// Append one push, however long the test took to prepare it.
    async fn append(&self, mut group: Group) -> Outcome {
        group.pushes[0].authority = Authority::after(Duration::from_secs(60));
        let outcomes = self.write::<Append>(group).await;
        let [outcome] = outcomes.as_slice() else {
            panic!("expected one outcome: {outcomes:?}");
        };
        outcome.clone()
    }

    async fn accept(&mut self, plan: u8) -> u64 {
        let (push, _) = self.prepare(plan, 64).await;
        self.commit(push).await
    }

    /// Accept a push that adds one more branch.
    async fn create(&mut self) -> u64 {
        let name = format!("refs/heads/topic-{}", self.heads.len());
        let create = self.change(1, &[(&name, Some(1))]).await;
        self.commit(create).await
    }

    /// Append an entry that has to be accepted, and show its refs.
    async fn commit(&mut self, push: Group) -> u64 {
        let accepted = push.pushes[0].entry.accepted.clone();
        let Outcome::Accepted { sequence, .. } = self.append(push).await else {
            panic!("the append was not accepted");
        };
        self.seen = sequence;
        for moved in &accepted.refs {
            let shown = self.heads.get(&moved.name);
            let shown = shown.map(|head| head.visible(&BTreeSet::new()));
            let root = self.root.record().root();
            let head = CapsuleRefHead::accepted(root, shown, &accepted, moved).unwrap();
            self.heads.insert(moved.name.clone(), head);
        }
        sequence
    }

    /// Let a webhook receive some events of the repository.
    async fn subscribe(&self, mut events: serde_json::Value) {
        let destination = "d".repeat(64);
        events["id"] = json!(Uuid::now_v7());
        events["destination"] = json!(&destination);
        let hook = webhooks::ConfigureInput {
            destination,
            expected: None,
            subscription: serde_json::from_value(events).unwrap(),
        };
        assert!(self.write::<webhooks::Configure>(hook).await);
    }

    /// Positions of the pushes that wait to be filed.
    async fn unfiled(&self) -> Vec<u64> {
        let keys = self.write::<Exercise>(Steps::default()).await;
        let positions = keys.iter().map(|key| position("git/log/record/", key));
        positions.filter_map(Result::ok).collect()
    }

    /// Transaction that committed a request, as far as the log knows.
    async fn committed(&self, plan: u8) -> Option<String> {
        self.read::<FindRequest>(request(plan)).await
    }

    /// Settle the log once some time has passed. Returns the keys that it still has.
    async fn settle_after(&self, wait_ms: i64, applied: u64) -> Vec<String> {
        let epoch = self.epoch;
        let steps = Steps {
            wait_ms,
            settle: Some(Mark { epoch, applied }),
            ..Default::default()
        };
        self.write::<Exercise>(steps).await
    }

    async fn settle(&self, epoch: u64, applied: u64) -> Option<State> {
        let mark = Mark { epoch, applied };
        let command = self
            .cell
            .client
            .command::<Settle>(self.cell.target, identity(), mark);
        command.await.unwrap().output
    }

    async fn read<T: Read>(&self, input: T::Input) -> T::Output {
        let query = self.cell.client.query::<T>(self.cell.target, None, input);
        query.await.unwrap().output
    }

    async fn write<T: Mutation>(&self, input: T::Input) -> T::Output {
        let client = &self.cell.client;
        let command = client.command::<T>(self.cell.target, identity(), input);
        command.await.unwrap().output
    }

    /// Open a new session that saw every entry so far.
    async fn reopen(&mut self) {
        let state = self.load(0).await.state;
        self.session = Uuid::now_v7();
        (self.opened, self.applied) = (state.next, state.applied);
        self.seen = state.next - 1;
    }

    /// Accept a direct decision, then record its completion.
    async fn decide(&self, granted: Option<Authority>) -> bool {
        let decision = Decision {
            attempt: Uuid::now_v7(),
            epoch: self.epoch,
            placement: 1,
            update: Update::Head(Head {
                expected: "refs/heads/main".into(),
                branch: "refs/heads/next".into(),
                oid: "2".repeat(40),
            }),
            materialized: false,
            policy: None,
            push: None,
            kept: Default::default(),
            billing_owner: None,
            billing_acknowledged_at_ms: None,
            billing_sequence: None,
            billing_activation: None,
        };
        let attempt = decision.attempt;
        let client = &self.cell.client;
        let input = (granted, decision, Default::default());
        let command = client.command::<Decide>(self.cell.target, identity(), input);
        if !command.await.unwrap().output {
            return false;
        }
        for completion in [
            Completion::Materialized(attempt),
            Completion::PinsRetired(attempt),
        ] {
            let command = client.command::<Finish>(self.cell.target, identity(), completion);
            command.await.unwrap();
        }
        true
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_append_replay_before_installation_charges_the_workflow_once() {
    use crate::cells::{
        directory::IdentityKey,
        repository::actions::{self, publication::Continuity, push, tests::SetQueue},
    };
    let owner = Owner::start().await;
    let binding = || actions::Binding {
        repository: owner.cell.target,
        owner_epoch: 1,
        actor: IdentityKey {
            issuer: "urn:crab:test".into(),
            subject: "alice".into(),
        },
        submission: Uuid::now_v7(),
        fingerprint: "a".repeat(64),
    };
    let path = ".github/workflows/ci.yml";
    let source =
        "on: workflow_dispatch\njobs: {build: {runs-on: ubuntu-latest, steps: [{run: echo hi}]}}";
    let intent = actions::Intent {
        schedule: None,
        short_queue: false,
        short_source: false,
        binding: binding(),
        generation: 1,
        head: (MAIN.into(), oid(0)),
        paths: [path.into()].into(),
        reference: MAIN.into(),
        path: path.into(),
        commit: oid(0),
        revision: None,
        plan: crate::actions::plan::fixture(source).unwrap(),
        full_name: "team/private".into(),
    };
    assert!(matches!(
        owner.write::<actions::Reserve>(intent).await,
        actions::Decision::Reserved(_)
    ));
    let (mut group, _) = owner.prepare(1, 64).await;
    let event = binding();
    let submission = &mut group.pushes[0];
    submission.events.push = Some(Box::new(push::Push {
        binding: event.clone(),
        origin: push::Origin {
            plan: submission.transaction.plan_id().unwrap().into(),
            previous: Some(oid(0)),
            comparison: None,
        },
        reference: MAIN.into(),
        commit: oid(1),
        tag_oid: None,
        workflows: [path.into()].into(),
        refusable: true,
    }));
    submission.events.observed.continuity = Some(Continuity {
        epoch: 1,
        reference: MAIN.into(),
        before: oid(0),
        after: oid(1),
    });
    let bytes = serde_json::to_vec(&group).unwrap();
    let fresh = || serde_json::from_slice::<Group>(&bytes).unwrap();
    owner.write::<SetQueue>(Some(100)).await;
    assert_eq!(owner.append(fresh()).await, Outcome::Busy);
    assert!(
        owner
            .read::<actions::Submission>(event.clone())
            .await
            .is_none()
    );
    assert!(owner.load(0).await.entries.is_empty());

    owner.write::<SetQueue>(Some(99)).await;
    let mut group = fresh();
    group.pushes[0].authority = Authority::begin();
    let request = identity();
    let bytes = serde_json::to_vec(&group).unwrap();
    for _ in 0..2 {
        let input = serde_json::from_slice(&bytes).unwrap();
        let result = owner
            .cell
            .client
            .command::<Append>(owner.cell.target, request, input)
            .await
            .unwrap();
        assert_eq!(result.output, [accepted_at(1)]);
    }
    assert_eq!(owner.load(0).await.entries.len(), 1);
    assert!(matches!(
        owner.read::<actions::Submission>(event).await,
        Some(actions::Decision::Conflict)
    ));
    assert!(owner.read::<push::QueueFull>(1).await);
    assert!(!owner.read::<push::QueueFull>(0).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_entry_keeps_its_exact_leaf_until_the_origin_has_it() {
    let owner = Owner::start().await;
    let (push, leaf) = owner.prepare(1, 300 * 1024).await;
    let accepted = push.pushes[0].entry.accepted.clone();
    assert_eq!(owner.append(push).await, accepted_at(1));

    let page = owner.load(0).await;
    assert!(!page.state.is_settled());
    let [(1, entry, Some(stored))] = page.entries.as_slice() else {
        panic!("expected the accepted entry and its leaf");
    };
    assert_eq!(entry.accepted, accepted);
    assert_eq!(stored.unpack(&accepted.leaf).unwrap(), leaf);

    assert!(owner.settle(owner.epoch, 1).await.unwrap().has_ended());
    assert!(owner.load(0).await.entries.is_empty());
    assert!(owner.unfiled().await.is_empty());
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn appends_file_installed_pushes_in_batches() {
    let mut owner = Owner::start().await;
    let installed = 2 * APPEND_WORK;
    for sequence in 1..=installed {
        assert_eq!(owner.create().await, sequence);
    }
    owner.applied = installed;
    let mut first = 1;
    // A batch takes half as many pushes again as came since the last one.
    for filed in [APPEND_WORK * 3 / 2, installed] {
        assert_eq!(owner.unfiled().await[0], first);
        let last = owner.create().await;
        first = filed + 1;
        assert!(owner.unfiled().await.into_iter().eq(first..=last));
        // Waiting for that does not make an installed push pending again.
        let page = owner.load(0).await;
        let pending = page.entries.iter().map(|(sequence, ..)| *sequence);
        assert!(pending.eq(installed + 1..=last));
        for _ in 1..APPEND_WORK {
            owner.create().await;
        }
    }
    fixtures::close(&owner._server).await;
}

/// Filing one push of many refs can take longer than the authority of the next lasts.
#[tokio::test(flavor = "multi_thread")]
async fn an_append_keeps_what_it_filed_even_if_its_own_push_expired() {
    let mut owner = Owner::start().await;
    for _ in 0..APPEND_WORK {
        owner.create().await;
    }
    owner.applied = APPEND_WORK;
    let mut late = owner.change(1, &[("refs/heads/late", Some(1))]).await;
    late.pushes[0].authority = Authority::after(GROUP_TIME / 2);
    let outcomes = owner.write::<Append>(late).await;
    assert_eq!(
        (outcomes, owner.unfiled().await),
        (vec![Outcome::Expired], vec![])
    );
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_of_many_refs_is_filed_alone() {
    let mut owner = Owner::start().await;
    let names = (0..SETTLE_WORK).map(|number| format!("refs/heads/topic-{number}"));
    let names = names.collect::<Vec<_>>();
    let refs = names.iter().map(|name| (name.as_str(), Some(1)));
    let refs = refs.collect::<Vec<_>>();
    owner.accept(1).await;
    let many = owner.change(2, &refs).await;
    owner.commit(many).await;
    owner.accept(3).await;
    let mut unfiled = Vec::new();
    for _ in 0..3 {
        owner.settle(owner.epoch, 3).await.unwrap();
        unfiled.push(owner.unfiled().await);
    }
    assert_eq!(unfiled, [vec![2, 3], vec![3], vec![]]);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_only_after_its_last_entry_is_filed() {
    let mut owner = Owner::start().await;
    // Each of these is as much work as one call does.
    let names = (0..SETTLE_WORK).map(|number| format!("refs/heads/topic-{number}"));
    let names = names.collect::<Vec<_>>();
    for value in 1..=2 {
        let refs = names.iter().map(|name| (name.as_str(), Some(value)));
        let push = owner.change(value, &refs.collect::<Vec<_>>()).await;
        owner.commit(push).await;
    }
    let state = owner.settle(owner.epoch, 2).await.unwrap();
    assert!(state.is_settled() && !state.has_ended());
    assert_eq!(state.session, owner.session);
    assert_eq!(owner.unfiled().await, [2]);
    // Readers could miss the hints of that push behind those of a direct one.
    assert!(!owner.decide(None).await);
    let state = owner.settle(owner.epoch, 2).await.unwrap();
    assert!(state.has_ended());
    assert!(owner.unfiled().await.is_empty());
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn readers_find_the_hints_of_a_push_before_and_after_it_is_filed() {
    let mut owner = Owner::start().await;
    let merges = push_attribution::Authority {
        repository: owner.cell.target,
        ownership_epoch: 1,
    };
    let version = |transaction: &String| push_attribution::RefVersion {
        epoch: "epoch".into(),
        transaction: transaction.clone(),
    };
    let mut transactions = Vec::<String>::new();
    for plan in 1..=3 {
        let (mut group, _) = owner.prepare(plan, 64).await;
        let push = &mut group.pushes[0];
        let transaction = push.transaction.id().unwrap();
        push.hints.recent = Some(recent(push));
        push.hints.attribution = Some(push_attribution::Attribution {
            publication: version(&transaction),
            authority: Some(merges),
            actor: [plan; 32],
            predecessors: BTreeMap::from([(MAIN.into(), transactions.last().cloned())]),
        });
        transactions.push(transaction);
        owner.commit(group).await;
    }
    // What a user pushed lately, and whether each push followed the one before.
    let mut answers = Vec::new();
    for filed in 0..=3 {
        owner.settle(owner.epoch, filed).await.unwrap();
        let recent = owner.read::<recent_pushes::List>(pusher()).await;
        let recent = recent.into_iter().filter_map(|push| push.transaction);
        let chain = push_attribution::VerifyInput {
            reference: MAIN.into(),
            authority: merges,
            previous: version(&transactions[0]),
            visible: version(&transactions[2]),
        };
        let follows = owner.read::<push_attribution::Verify>(chain).await;
        answers.push((recent.collect::<Vec<_>>(), follows));
    }
    transactions.reverse();
    assert_eq!(answers, vec![(transactions, true); 4]);
    fixtures::close(&owner._server).await;
}

/// The last push of a session waits to be filed until the session ends.
#[tokio::test(flavor = "multi_thread")]
async fn an_unfiled_push_is_recent_for_a_day() {
    let mut owner = Owner::start().await;
    let (mut group, _) = owner.prepare(1, 64).await;
    let push = &mut group.pushes[0];
    push.hints.recent = Some(recent(push));
    owner.commit(group).await;
    let mut listed = Vec::new();
    for hours in [0, 25] {
        let steps = Steps {
            wait_ms: hours * 60 * 60 * 1000,
            recent_of: Some(pusher()),
            ..Default::default()
        };
        listed.push(owner.write::<Exercise>(steps).await.len());
    }
    assert_eq!(listed, [1, 0]);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sealing_rejects_the_whole_logged_push_without_blocking_other_tags() {
    use crate::cells::repository::{
        CreateRelease, CreateReleaseInput, CreateReleaseOutcome,
        releases::protection::{Change, SetPolicy},
    };
    let owner = Owner::start().await;
    let actor = RepositoryAuthor {
        issuer: "issuer".into(),
        subject: "subject".into(),
        name: "Writer".into(),
    };
    owner
        .write::<SetPolicy>(Change {
            request_id: *Uuid::now_v7().as_bytes(),
            expected_version: 0,
            lock_future_releases: true,
            actor: actor.clone(),
        })
        .await
        .unwrap();
    let reserved = owner
        .write::<CreateRelease>(CreateReleaseInput {
            policy_version: Some(1),
            submission_id: *Uuid::now_v7().as_bytes(),
            author: actor,
            tag_name: "v1".into(),
            target_oid: oid(1),
            title: "Release".into(),
            body: String::new(),
            prerelease: false,
            draft: false,
        })
        .await;
    assert!(matches!(
        reserved,
        CreateReleaseOutcome::PublicationPending(_)
    ));
    let mixed = owner
        .change(1, &[(MAIN, Some(1)), ("refs/tags/v1", Some(1))])
        .await;
    assert_eq!(owner.append(mixed).await, Outcome::ReleaseLocked);
    assert!(owner.load(0).await.entries.is_empty());
    let other = owner.change(2, &[("refs/tags/V1", Some(2))]).await;
    assert_eq!(owner.append(other).await, accepted_at(1));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_entry_changes_several_refs_together() {
    let mut owner = Owner::start().await;
    let (topic, tag) = ("refs/heads/topic", "refs/tags/v1");
    let create = owner.change(1, &[(topic, Some(1)), (tag, Some(2))]).await;
    owner.commit(create).await;
    let mixed = [(topic, None), ("refs/heads/next", Some(1)), (tag, Some(3))];
    let mixed = owner.change(2, &mixed).await;
    owner.commit(mixed).await;

    let page = owner.load(0).await;
    let [(1, first, _), (2, second, _)] = page.entries.as_slice() else {
        panic!("expected both entries");
    };
    let first = first.accepted.transaction_id().unwrap();
    // A ref that moved before names the entry that it replaces.
    let expected = [
        ("refs/heads/next", Some(oid(1)), None),
        (topic, None, Some(first)),
        (tag, Some(oid(3)), Some(first)),
    ];
    let moved = second.accepted.refs.iter().map(|moved| {
        let predecessor = moved.predecessor.as_deref();
        (moved.name.as_str(), moved.oid.clone(), predecessor)
    });
    assert!(moved.eq(expected));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_entry_must_describe_exactly_its_own_refs() {
    let owner = Owner::start().await;
    let names: Vec<_> = (0..=MAX_COMMANDS)
        .map(|n| format!("refs/heads/topic-{n}"))
        .collect();
    let refs: Vec<_> = names.iter().map(|name| (name.as_str(), Some(1))).collect();
    let too_many = owner.change(1, &refs).await;
    let foreign = owner.change(1, &[("refs/notes/commits", Some(1))]).await;
    let mut swapped = owner.change(1, &refs[..2]).await;
    swapped.pushes[0].entry.accepted.refs.swap(0, 1);
    let mut missing = owner.change(1, &refs[..2]).await;
    missing.pushes[0].entry.accepted.refs.pop();
    let mut other = owner.change(1, &refs[..1]).await;
    other.pushes[0].entry.accepted.refs[0].oid = Some(oid(2));
    for mut group in [too_many, foreign, swapped, missing, other] {
        // A push that fits its description does not go in without the others.
        let fitting = owner.change(1, &[("refs/heads/other", Some(1))]).await;
        group.pushes.splice(..0, fitting.pushes);
        let client = &owner.cell.client;
        let command = client.command::<Append>(owner.cell.target, identity(), group);
        assert!(command.await.is_err());
    }
    assert!(owner.load(0).await.state.is_settled());
    let allowed = owner.change(1, &refs[..MAX_COMMANDS]).await;
    assert_eq!(owner.append(allowed).await, accepted_at(1));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_admission_counts_the_whole_logged_tuple() {
    let owner = Owner::start().await;
    let (mut group, _) = owner.prepare(1, 64).await;
    let push = group.pushes.pop().unwrap();
    for leaf in [Some(push.leaf.unwrap()), None] {
        let logged = (u64::MAX, &push.entry, &leaf);
        let size = serde_json::to_vec(&logged).unwrap().len();
        assert!(push.entry.fits_recovery(leaf.as_ref(), size));
        assert!(!push.entry.fits_recovery(leaf.as_ref(), size - 1));
    }
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn quorum_recovery_splits_before_crossing_the_native_receipt_limit() {
    let owner = Owner::start().await;
    let entry = async |plan, padding| {
        let (mut group, _) = owner.prepare(plan, padding).await;
        let push = group.pushes.pop().unwrap();
        (u64::from(plan), push.entry, push.leaf)
    };
    let first = entry(1, 340 * 1024).await;
    let second = entry(2, 500 * 1024).await;
    let limit = crate::cells::quorum::RESULT_BYTES;
    let size = |entry: &Logged| serde_json::to_vec(entry).unwrap().len();
    assert!(size(&first) < PAGE && size(&first) + size(&second) > limit);
    let entries = [Ok(first), Ok(second.clone())];
    let loaded = page(entries.into_iter(), limit).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].0, 1);
    let next = page(std::iter::once(Ok(second.clone())), limit).unwrap();
    assert_eq!(next[0].0, 2);
    assert!(page(std::iter::once(Ok(second)), PAGE).is_err());
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_holds_the_largest_entries_that_the_log_takes() {
    let owner = Owner::start().await;
    // A push that moves as many refs as it can, with every field of an entry in use.
    let largest = async |padding: usize| {
        let edits = (0..MAX_COMMANDS).map(|number| {
            let name = format!("refs/tags/{number:04}{}", "n".repeat(padding));
            CapsuleRefEdit::new(name, None, Some(oid(1)), Some(oid(2)))
        });
        let (mut group, _) = owner.prepare_edits(2, edits.collect(), 64).await;
        let push = &mut group.pushes[0];
        // The owner stores a leaf with so many long names itself.
        push.leaf = None;
        for moved in &mut push.entry.accepted.refs {
            moved.predecessor = Some("a".repeat(64));
            moved.lender = Some(moved.name.clone());
        }
        group
    };
    let text = |push: &Group| {
        let Submission { entry, leaf, .. } = &push.pushes[0];
        serde_json::to_vec(entry).unwrap().len() + leaf.as_ref().map_or(0, Leaf::text_len)
    };
    let fits = |push: &Group| {
        let push = &push.pushes[0];
        push.entry.fits(push.leaf.as_ref())
    };
    // The first push almost makes up a page. The next one is as large as an entry can be.
    // Zstd does not shorten the text of a leaf that stands beside so many random bytes.
    let room = PAGE - text(&owner.prepare(1, 64).await.0);
    let (first, _) = owner.prepare(1, room / 4 * 3 - 4096).await;
    assert!((PAGE - PAGE / 64..PAGE).contains(&text(&first)));
    let longest = (ENTRY_TEXT - text(&largest(0).await)) / (2 * MAX_COMMANDS);
    assert!(!fits(&largest(longest + 1).await));
    let second = largest(longest).await;
    let third = owner.change(3, &[("refs/heads/topic", Some(1))]).await;
    for (sequence, push) in (1..).zip([first, second, third]) {
        assert!(fits(&push));
        assert_eq!(owner.append(push).await, accepted_at(sequence));
    }
    assert_eq!(owner.load(0).await.entries.len(), 2);
    assert_eq!(owner.load(2).await.entries.len(), 1);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deliveries_of_too_many_refs_need_a_direct_publication() {
    let owner = Owner::start().await;
    let events = json!({ "push": true, "pull_request": true });
    owner.subscribe(events).await;
    // JSON needs two bytes for a quote.
    let names = (0..257).map(|number| format!("refs/heads/{number:03}{}", "\"".repeat(111)));
    let names = names.collect::<Vec<_>>();
    let refs = names.iter().map(|name| (name.as_str(), Some(1)));
    let refs = refs.collect::<Vec<_>>();
    let mut outcomes = Vec::new();
    for refs in [&refs[..], &refs[1..]] {
        let mut push = owner.change(1, refs).await;
        push.pushes[0].webhooks = Some(Vec::new());
        outcomes.push(owner.append(push).await);
    }
    let accepted = Outcome::Accepted {
        sequence: 1,
        delivers: true,
    };
    assert_eq!(outcomes, [Outcome::Busy, accepted]);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_request_finds_its_latest_transaction() {
    let mut owner = Owner::start().await;
    let topic = "refs/heads/topic";
    let create = owner.change(1, &[(topic, Some(1))]).await;
    let first = create.pushes[0].transaction.id().unwrap();
    owner.commit(create).await;
    assert_eq!(owner.committed(1).await, Some(first));
    let delete = owner.change(2, &[(topic, None)]).await;
    owner.commit(delete).await;
    // The same bytes from the client are a new push once the branch is gone.
    let again = owner.change(1, &[(topic, Some(1))]).await;
    let latest = again.pushes[0].transaction.id().unwrap();
    assert_eq!(owner.commit(again).await, 3);
    // The receipt outlives the entry that it names.
    owner.settle(owner.epoch, 3).await.unwrap();
    assert_eq!(owner.committed(1).await, Some(latest));
    assert_eq!(owner.committed(3).await, None);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_group_commits_nothing_again() {
    let owner = Owner::start().await;
    let late = owner.change(1, &[("refs/heads/late", Some(1))]).await;
    let mut pushes = late.pushes;
    pushes[0].authority = Authority::after(GROUP_TIME / 2);
    let one = owner.change(2, &[("refs/heads/one", Some(1))]).await;
    pushes.extend(one.pushes);
    let bytes = serde_json::to_vec(&owner.group(pushes)).unwrap();
    for _ in 0..2 {
        let group = serde_json::from_slice(&bytes).unwrap();
        let outcomes = owner.write::<Append>(group).await;
        assert_eq!(outcomes, [Outcome::Expired, accepted_at(1)]);
    }
    assert_eq!(owner.load(0).await.entries.len(), 1);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_that_goes_alone_finds_what_its_group_committed() {
    let mut owner = Owner::start().await;
    let one = owner.change(1, &[("refs/heads/one", Some(1))]).await;
    let bytes = serde_json::to_vec(&one).unwrap();
    let two = owner.change(2, &[("refs/heads/two", Some(1))]).await;
    let pushes = one.pushes.into_iter().chain(two.pushes);
    let outcomes = owner.write::<Append>(owner.group(pushes.collect())).await;
    assert_eq!(outcomes, [1, 2].map(accepted_at));
    let other = owner.change(3, &[("refs/heads/other", Some(1))]).await;
    owner.commit(other).await;
    // Its owner lost that answer and knows the last push by now.
    let alone = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(owner.append(alone).await, accepted_at(1));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repetition_finds_its_push_after_it_was_filed() {
    let mut owner = Owner::start().await;
    let (push, _) = owner.prepare(1, 64).await;
    let bytes = serde_json::to_vec(&push).unwrap();
    owner.commit(push).await;
    assert!(owner.settle(owner.epoch, 1).await.unwrap().has_ended());
    let late = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(owner.append(late).await, accepted_at(1));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repetition_that_arrives_after_its_refs_moved_commits_nothing() {
    let mut owner = Owner::start().await;
    let topic = "refs/heads/topic";
    let create = owner.change(1, &[(topic, Some(1))]).await;
    let bytes = serde_json::to_vec(&create).unwrap();
    owner.commit(create).await;
    let delete = owner.change(2, &[(topic, None)]).await;
    owner.commit(delete).await;
    let again = owner.change(1, &[(topic, Some(1))]).await;
    owner.commit(again).await;
    let late = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(owner.append(late).await, Outcome::Stale);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn filing_deletes_the_two_oldest_expired_receipts() {
    let mut owner = Owner::start().await;
    for plan in 1..=5 {
        let last = owner.accept(plan).await;
        owner.settle(owner.epoch, last).await.unwrap();
        owner.reopen().await;
    }
    let last = owner.accept(6).await;
    owner.settle_after(RECEIPT_TTL_MS, last).await;
    let mut left = Vec::new();
    for plan in 1..=6 {
        if owner.committed(plan).await.is_some() {
            left.push(plan);
        }
    }
    assert_eq!(left, [3, 4, 5, 6]);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn receipts_go_earlier_after_very_many_pushes() {
    let mut owner = Owner::start().await;
    let first = owner.accept(1).await;
    let mut state = owner.settle(owner.epoch, first).await.unwrap();
    // Skip the positions of those pushes.
    state.next += RECEIPTS_KEPT;
    (state.applied, state.trimmed) = (state.next - 1, state.next - 1);
    let steps = Steps {
        documents: vec![(STATE.into(), json!(state))],
        ..Default::default()
    };
    owner.write::<Exercise>(steps).await;
    let mut is_found = Vec::new();
    for (plan, wait_ms) in [(2, 0), (3, RECEIPT_LEAST_MS)] {
        owner.reopen().await;
        let last = owner.accept(plan).await;
        owner.settle_after(wait_ms, last).await;
        is_found.push(owner.committed(1).await.is_some());
    }
    assert_eq!(is_found, [true, false]);
    fixtures::close(&owner._server).await;
}

/// An owner of v2.0.0-alpha.3 or v2.0.0-alpha.4 that crashed left such documents.
#[tokio::test(flavor = "multi_thread")]
async fn a_log_of_a_released_version_is_loaded_and_deleted() {
    let mut owner = Owner::start().await;
    let state = json!({"session": Uuid::now_v7(), "next": 3, "applied": 0, "trimmed": 0});
    let mut documents = vec![("git/log/state".to_owned(), state)];
    let mut accepted = Vec::new();
    let expires = crate::cells::unix_now_ms().unwrap() + 3_600_000;
    for (plan, padding) in [(1, 64), (2, 200 * 1024)] {
        let name = format!("refs/heads/topic-{plan}");
        let create = CapsuleRefEdit::new(name, None, Some(oid(plan)), None);
        let (mut group, leaf) = owner.prepare_edits(plan, vec![create], padding).await;
        let push = group.pushes.remove(0);
        let chunks = leaf.chunks(90 * 1024).map(|chunk| STANDARD.encode(chunk));
        let chunks = chunks.collect::<Vec<_>>();
        let entry = json!({
            "placement": 1,
            "accepted": push.entry.accepted,
            "chunks": chunks.len(),
        });
        let receipt = json!({"sequence": plan, "transaction": push.transaction});
        let expiry = json!({"at_ms": expires, "request": push.request});
        documents.extend([
            (format!("git/log/entry/{plan:020}"), entry),
            (format!("git/log/request/{}", push.request), receipt),
            (format!("git/log/expiry/{plan:020}"), expiry),
        ]);
        let chunks = chunks.into_iter().enumerate();
        documents.extend(chunks.map(|(chunk, text)| {
            let key = format!("git/log/leaf/{plan:020}/{chunk:04}");
            (key, json!(text))
        }));
        accepted.push((u64::from(plan), push.entry.accepted, leaf));
    }
    let steps = Steps {
        documents,
        ..Default::default()
    };
    owner.write::<Exercise>(steps).await;

    let page = owner.load(0).await;
    let loaded = page.entries.into_iter().map(|(sequence, entry, leaf)| {
        let leaf = leaf.unwrap().unpack(&entry.accepted.leaf).unwrap();
        (sequence, entry.accepted, leaf)
    });
    let latest = accepted[1].1.transaction_id().unwrap().to_owned();
    assert_eq!(loaded.collect::<Vec<_>>(), accepted);
    assert!(owner.settle(owner.epoch, 2).await.unwrap().has_ended());
    // A client can still repeat what it sent to that owner.
    assert_eq!(owner.committed(2).await, Some(latest));
    owner.reopen().await;
    let last = owner.accept(3).await;
    let left = owner.settle_after(RECEIPT_TTL_MS, last).await;
    let receipts = format!("git/log/receipts/{last:020}");
    assert_eq!(left, [receipts, "git/log/state".to_owned()]);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn settling_records_installed_entries_and_ends_a_drained_session() {
    let mut owner = Owner::start().await;
    owner.accept(1).await;
    owner.accept(2).await;
    // The origin still lacks the second entry, so its session stays open.
    let state = owner.settle(owner.epoch, 1).await.unwrap();
    assert_eq!((state.session, state.is_settled()), (owner.session, false));
    // Another epoch can neither advance nor end this log.
    assert_eq!(owner.settle(owner.epoch + 1, 2).await, None);
    let state = owner.settle(owner.epoch, 2).await.unwrap();
    assert!(state.has_ended());
    let (late, _) = owner.prepare(3, 64).await;
    assert_eq!(owner.append(late).await, Outcome::Stale);
    owner.reopen().await;
    assert_eq!(owner.accept(4).await, 4);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_latest_session_can_extend_the_log() {
    let mut owner = Owner::start().await;
    owner.accept(1).await;
    let (late, _) = owner.prepare(2, 64).await;
    // A session that did not see the first entry cannot take over.
    let opened = std::mem::replace(&mut owner.session, Uuid::now_v7());
    let (blind, _) = owner.prepare(3, 64).await;
    assert_eq!(owner.append(blind).await, Outcome::Stale);
    owner.opened = owner.load(0).await.state.next;
    assert_eq!(owner.accept(4).await, 2);
    // The replaced session cannot append behind the new one.
    assert_eq!(late.session, opened);
    assert_eq!(owner.append(late).await, Outcome::Stale);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_decision_waits_for_installed_entries_and_ends_the_session() {
    let mut owner = Owner::start().await;
    owner.accept(1).await;
    assert!(!owner.decide(None).await);
    owner.settle(owner.epoch, 1).await.unwrap();
    // This session saw the settled log but has not appended to it.
    owner.reopen().await;
    assert!(owner.decide(None).await);
    let (late, _) = owner.prepare(2, 64).await;
    assert_eq!(owner.append(late).await, Outcome::Stale);
    // The decision took a position, so a new session starts after it.
    let page = owner.load(0).await;
    assert!(page.state.is_settled() && page.entries.is_empty());
    owner.reopen().await;
    assert_eq!(owner.accept(3).await, 4);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_change_rejects_an_append() {
    let owner = Owner::start().await;
    let (mut newer, _) = owner.prepare(1, 64).await;
    newer.policy.rulesets += 1;
    assert_eq!(owner.append(newer).await, Outcome::Policy);
    let (mut merges, _) = owner.prepare(1, 64).await;
    merges.auto_merge = true;
    assert_eq!(owner.append(merges).await, Outcome::Policy);
    let (archived, _) = owner.prepare(1, 64).await;
    let command = owner.cell.client.command::<ReplaceRepositoryLifecycle>(
        owner.cell.target,
        identity(),
        ReplaceRepositoryLifecycleInput {
            expected_version: 0,
            archived: true,
        },
    );
    command.await.unwrap();
    assert_eq!(owner.append(archived).await, Outcome::Policy);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_cannot_commit_after_a_reported_access_change() {
    let owner = Owner::start().await;
    let (push, _) = owner.prepare(1, 64).await;
    let granted = push.pushes[0].authority;
    // Whoever changes access or organization policy waits this long to report it.
    Authority::settled().await;
    assert_eq!(owner.write::<Append>(push).await, [Outcome::Expired]);
    assert!(owner.load(0).await.state.is_settled());
    assert!(!owner.decide(Some(granted)).await);
    // A decision that is still pending would refuse this one.
    assert!(owner.decide(Some(Authority::begin())).await);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_commits_every_push_that_is_still_authorized() {
    let mut owner = Owner::start().await;
    let branch = async |name| owner.change(1, &[(name, Some(1))]).await.pushes;
    let mut pushes = branch("refs/heads/late").await;
    pushes[0].authority = Authority::after(GROUP_TIME / 2);
    pushes.extend(branch("refs/heads/one").await);
    pushes.extend(branch("refs/heads/two").await);
    let outcomes = owner.write::<Append>(owner.group(pushes)).await;
    assert_eq!(outcomes[0], Outcome::Expired);
    assert_eq!(outcomes[1..], [1, 2].map(accepted_at));

    let page = owner.load(0).await;
    let entries = page.entries.iter();
    let entries = entries.map(|(sequence, entry, _)| (*sequence, &*entry.accepted.refs[0].name));
    assert!(entries.eq([(1, "refs/heads/one"), (2, "refs/heads/two")]));
    // A later session continues behind them.
    owner.reopen().await;
    assert_eq!(owner.create().await, 3);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_has_a_limited_number_of_pushes() {
    let owner = Owner::start().await;
    let group = async |count: usize| {
        let mut pushes = Vec::new();
        for number in 0..count {
            let name = format!("refs/heads/topic-{number}");
            pushes.extend(owner.change(1, &[(&name, Some(1))]).await.pushes);
        }
        for push in &mut pushes {
            push.authority = Authority::begin();
        }
        owner.group(pushes)
    };
    for count in [0, MAX_GROUP + 1] {
        let group = group(count).await;
        let client = &owner.cell.client;
        let command = client.command::<Append>(owner.cell.target, identity(), group);
        assert!(command.await.is_err());
    }
    let outcomes = owner.write::<Append>(group(MAX_GROUP).await).await;
    let accepted = (1..=MAX_GROUP as u64).map(accepted_at);
    assert!(outcomes.into_iter().eq(accepted));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deliveries_and_issue_closures_commit_only_with_their_push() {
    let owner = Owner::start().await;
    let author = RepositoryAuthor {
        issuer: "issuer".into(),
        subject: "subject".into(),
        name: "Pusher".into(),
    };
    let issue = CreateIssueInput {
        metadata: Default::default(),
        submission_id: *Uuid::now_v7().as_bytes(),
        author: author.clone(),
        title: "Closed by a push".into(),
        body: String::new(),
    };
    owner.write::<issues::CreateIssue>(issue).await;
    let events = json!({ "push": true, "pull_request": false });
    owner.subscribe(events).await;
    let push = async || {
        let (mut group, _) = owner.prepare(1, 64).await;
        let push = &mut group.pushes[0];
        let edit = &push.transaction.edits()[0];
        let after = edit.new_oid().unwrap().to_owned();
        push.closure = Some(commits::Reservation {
            publication: commits::Publication {
                plan: push.transaction.plan_id().unwrap().to_owned(),
                reference: edit.ref_name().to_owned(),
                before: edit.expected_old().map(str::to_owned),
                after: after.clone(),
            },
            actor: author.clone(),
            issues: BTreeMap::from([(1, after)]),
            cross: None,
        });
        push.webhooks = Some(Vec::new());
        group
    };
    let effects = async || {
        let deliveries = owner.read::<webhooks::View>(()).await.deliveries;
        let issue = owner.read::<issues::GetIssue>(1).await.unwrap();
        let open = SearchInput {
            query: Some("is:open".into()),
            ..Default::default()
        };
        let open = owner.read::<ListDiscussions>(open).await;
        (deliveries, issue.state, open.items.len())
    };

    let mut refused = push().await;
    refused.policy.rulesets += 1;
    assert_eq!(owner.append(refused).await, Outcome::Policy);
    let (deliveries, state, open) = effects().await;
    assert!(deliveries.is_empty() && state == 0 && open == 1);

    // Its owner learns from the answer that the sender has work.
    let accepted = Outcome::Accepted {
        sequence: 1,
        delivers: true,
    };
    assert_eq!(owner.append(push().await).await, accepted);
    let (deliveries, state, open) = effects().await;
    let [delivery] = deliveries.as_slice() else {
        panic!("expected one delivery");
    };
    let webhooks::Event::Push { updates, .. } = &delivery.event else {
        panic!("expected a push event");
    };
    // The delivery needs no receipt, which can expire before its last retry.
    assert_eq!(updates[0].after, Some(oid(1)));
    assert_eq!((state, open), (1, 0));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn created_and_deleted_refs_queue_their_own_events() {
    let mut owner = Owner::start().await;
    let events = json!({ "push": false, "pull_request": false, "create": true, "delete": true });
    owner.subscribe(events).await;
    let (topic, tag) = ("refs/heads/topic", "refs/tags/v1");
    for (plan, refs) in [
        (1, [(topic, Some(1)), (tag, Some(1))]),
        (2, [(topic, None), (tag, Some(2))]),
    ] {
        let mut push = owner.change(plan, &refs).await;
        push.pushes[0].webhooks = Some(Vec::new());
        owner.commit(push).await;
    }
    let deliveries = owner.read::<webhooks::View>(()).await.deliveries;
    let mut events: Vec<_> = deliveries
        .iter()
        .filter_map(|delivery| match &delivery.event {
            webhooks::Event::Create {
                ref_name,
                committed,
                ..
            } => Some(("create", ref_name.as_str(), *committed)),
            webhooks::Event::Delete {
                ref_name,
                committed,
                ..
            } => Some(("delete", ref_name.as_str(), *committed)),
            _ => None,
        })
        .collect();
    events.sort_unstable();
    let expected = [
        ("create", topic, true),
        ("create", tag, true),
        ("delete", topic, true),
    ];
    assert_eq!(events, expected);
    fixtures::close(&owner._server).await;
}

#[test]
fn a_leaf_must_match_its_pointer() {
    let unpacks = |stored: &[u8], named: &[u8]| {
        let size = named.len() as u64;
        let pointer = CapsulePointer::new(
            blake3::hash(named).to_hex().to_string(),
            size,
            1,
            size - 1,
            "3".repeat(64),
            0,
            vec!["2".repeat(64)],
            "1".repeat(64),
        );
        let leaf = Leaf::pack(stored).unwrap().unpack(&pointer.unwrap());
        leaf.is_ok_and(|leaf| leaf == stored)
    };
    let leaf = [7; 1000];
    let too_large = vec![7; MAX_LEAF + 1];
    let results = [
        unpacks(&leaf, &leaf),
        unpacks(&leaf, &[8; 1000]),
        unpacks(&leaf, &leaf[1..]),
        unpacks(&leaf[1..], &leaf),
        unpacks(&too_large, &too_large),
    ];
    assert_eq!(results, [true, false, false, false, false]);
}
