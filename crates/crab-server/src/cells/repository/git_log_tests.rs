use std::collections::{BTreeMap, BTreeSet};

use crab_metadata::capsule_protocol::{
    Capsule, CapsuleGitPack, CapsuleRefEdit, CapsuleRefHead, RootSnapshot,
};
use crab_storage::{Store, StoreLayout};

use super::*;
use crate::{
    cells::{
        MutationIdentity, RepositoryCell,
        repository::{
            CreateIssueInput, ListDiscussions, ReplaceRepositoryLifecycle,
            ReplaceRepositoryLifecycleInput, RepositoryAuthor, SearchInput, issues,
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
        let pack = CapsuleGitPack::new(
            Bytes::from(vec![plan; padding]),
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
        let leaf = encode_leaf(&bytes);
        let submission = Submission {
            authority: Authority::begin(),
            request: request(plan),
            events: Default::default(),
            replaces: false,
            transaction,
            entry: Entry {
                placement: 1,
                accepted: logged.accepted,
                chunks: leaf.len(),
            },
            leaf,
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
            seen: self.seen,
            pushes,
        }
    }

    /// Append one push.
    async fn append(&self, mut group: Group) -> Outcome {
        // Tests may prepare an entry long before they append it.
        group.pushes[0].authority = Authority::begin();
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

    /// Leaf documents that the log still has for one entry.
    async fn leaf(&self, sequence: u64) -> Vec<String> {
        let mut chunks = Vec::new();
        loop {
            let skip = chunks.len();
            let page = self.read::<Leaf>(LeafInput { sequence, skip }).await;
            if page.is_empty() {
                return chunks;
            }
            chunks.extend(page);
        }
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
    // More than one page of leaf documents.
    let (push, leaf) = owner.prepare(1, (CHUNKS_PER_PAGE + 1) * CHUNK).await;
    let Entry {
        accepted, chunks, ..
    } = push.pushes[0].entry.clone();
    assert!(chunks > CHUNKS_PER_PAGE);
    assert_eq!(owner.append(push).await, accepted_at(1));

    let page = owner.load(0).await;
    assert!(!page.state.is_settled());
    let [(1, entry)] = page.entries.as_slice() else {
        panic!("expected the accepted entry");
    };
    assert_eq!(entry.accepted, accepted);
    let stored = owner.leaf(1).await;
    assert_eq!(stored.len(), chunks);
    assert_eq!(decode_leaf(&accepted.leaf, &stored).unwrap(), leaf);

    assert!(owner.settle(owner.epoch, 1).await.unwrap().has_ended());
    assert!(owner.load(0).await.entries.is_empty());
    assert!(owner.leaf(1).await.is_empty());
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_append_deletes_only_a_few_installed_entries() {
    let mut owner = Owner::start().await;
    let installed = 2 * APPEND_TRIM + 1;
    for sequence in 1..=installed {
        assert_eq!(owner.create().await, sequence);
    }
    owner.applied = installed;
    for deleted in [APPEND_TRIM, 2 * APPEND_TRIM, installed] {
        let last = owner.create().await;
        assert!(owner.leaf(deleted).await.is_empty());
        let kept = owner.leaf(deleted + 1).await;
        assert!(!kept.is_empty(), "entry {}", deleted + 1);
        // Waiting for deletion does not make an installed entry pending again.
        let page = owner.load(0).await;
        let pending = page.entries.iter().map(|(sequence, _)| *sequence);
        assert!(pending.eq(installed + 1..=last));
    }
    let state = owner.settle(owner.epoch, installed + 3).await.unwrap();
    assert!(state.has_ended());
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_only_after_its_last_entry_is_deleted() {
    let mut owner = Owner::start().await;
    let last = SETTLE_TRIM + 1;
    for sequence in 1..=last {
        assert_eq!(owner.create().await, sequence);
    }
    let state = owner.settle(owner.epoch, last).await.unwrap();
    assert!(state.is_settled() && !state.has_ended());
    assert_eq!(state.session, owner.session);
    assert!(!owner.leaf(last).await.is_empty());
    let state = owner.settle(owner.epoch, last).await.unwrap();
    assert!(state.has_ended());
    assert!(owner.leaf(last).await.is_empty());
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
    let [(1, first), (2, second)] = page.entries.as_slice() else {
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
    let names: Vec<_> = (0..=MAX_REFS)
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
    let allowed = owner.change(1, &refs[..MAX_REFS]).await;
    assert_eq!(owner.append(allowed).await, accepted_at(1));
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_holds_the_largest_entries_that_the_log_takes() {
    let owner = Owner::start().await;
    // A push that moves as many refs as it can, with every field of an entry in use.
    let largest = async |plan: u8, fill: &str| {
        let edits = (0..MAX_REFS).map(|number| {
            let name = format!("refs/tags/{plan:03}/{number:03}{}", fill.repeat(108));
            assert_eq!(name.len(), 125);
            CapsuleRefEdit::new(name, None, Some(oid(1)), Some(oid(2)))
        });
        let (mut group, _) = owner.prepare_edits(plan, edits.collect(), 64).await;
        for moved in &mut group.pushes[0].entry.accepted.refs {
            moved.predecessor = Some("a".repeat(64));
            moved.lender = Some(moved.name.clone());
        }
        group
    };
    for plan in 0..=PAGE as u8 {
        let push = largest(plan, "n").await;
        assert!(push.pushes[0].entry.fits());
        let sequence = u64::from(plan) + 1;
        assert_eq!(owner.append(push).await, accepted_at(sequence));
    }
    let page = owner.load(0).await;
    assert_eq!(page.entries.len(), PAGE);
    assert_eq!(owner.load(PAGE as u64).await.entries.len(), 1);
    // JSON needs two bytes for a quote, so such a push has to go to the origin directly.
    assert!(!largest(0, "\"").await.pushes[0].entry.fits());
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_request_finds_its_latest_transaction() {
    let mut owner = Owner::start().await;
    let topic = "refs/heads/topic";
    let create = owner.change(1, &[(topic, Some(1))]).await;
    let first = create.pushes[0].transaction.clone();
    owner.commit(create).await;
    assert_eq!(owner.read::<FindRequest>(request(1)).await, Some(first));
    let delete = owner.change(2, &[(topic, None)]).await;
    owner.commit(delete).await;
    // The same bytes from the client are a new push once the branch is gone.
    let again = owner.change(1, &[(topic, Some(1))]).await;
    let latest = again.pushes[0].transaction.clone();
    assert_eq!(owner.commit(again).await, 3);
    // The receipt outlives the entry that it names.
    owner.settle(owner.epoch, 3).await.unwrap();
    assert_eq!(owner.read::<FindRequest>(request(1)).await, Some(latest));
    assert_eq!(owner.read::<FindRequest>(request(3)).await, None);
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

/// Append pushes once every receipt so far has expired.
pub(in crate::cells::repository) struct AppendLater;

impl Mutation for AppendLater {
    const CLASS: &'static str = Append::CLASS;
    const ID: u32 = 65_506;
    type Input = Group;
    type Output = Vec<Outcome>;

    fn execute(
        context: &mut Transaction<'_>,
        group: Group,
    ) -> Result<MutationResult<Vec<Outcome>>> {
        context.wait(RECEIPT_TTL_MS + 1);
        Append::execute(context, group)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_deletes_the_two_oldest_expired_receipts() {
    let mut owner = Owner::start().await;
    for plan in 1..=5 {
        owner.accept(plan).await;
    }
    let (mut push, _) = owner.prepare(6, 64).await;
    push.pushes[0].authority = Authority::begin();
    owner.write::<AppendLater>(push).await;
    let mut left = Vec::new();
    for plan in 1..=6 {
        if owner.read::<FindRequest>(request(plan)).await.is_some() {
            left.push(plan);
        }
    }
    assert_eq!(left, [3, 4, 5, 6]);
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

#[test]
fn an_authority_ends_on_either_clock() {
    let current = Authority::begin();
    let suspended = Authority { wall: 0, ..current };
    let set_back = Authority {
        steady: 0,
        ..current
    };
    let is_current = [current, suspended, set_back].map(Authority::is_current);
    assert_eq!(is_current, [true, false, false]);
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
    let entries = entries.map(|(sequence, entry)| (*sequence, &*entry.accepted.refs[0].name));
    assert!(entries.eq([(1, "refs/heads/one"), (2, "refs/heads/two")]));
    for sequence in 1..=2 {
        assert_eq!(owner.leaf(sequence).await.len(), 1);
    }
    // The next group deletes both, and a later session continues behind them.
    owner.reopen().await;
    owner.applied = 2;
    assert_eq!(owner.create().await, 3);
    assert!(owner.leaf(1).await.is_empty() && owner.leaf(2).await.is_empty());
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
    let destination = "d".repeat(64);
    let subscription = serde_json::json!({
        "id": Uuid::now_v7(), "destination": &destination, "push": true, "pull_request": false,
    });
    let hook = webhooks::ConfigureInput {
        destination,
        expected: None,
        subscription: serde_json::from_value(subscription).unwrap(),
    };
    assert!(owner.write::<webhooks::Configure>(hook).await);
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
    let destination = "d".repeat(64);
    let subscription = serde_json::json!({
        "id": Uuid::now_v7(), "destination": &destination, "push": false, "pull_request": false,
        "create": true, "delete": true,
    });
    let hook = webhooks::ConfigureInput {
        destination,
        expected: None,
        subscription: serde_json::from_value(subscription).unwrap(),
    };
    assert!(owner.write::<webhooks::Configure>(hook).await);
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
    // Chunks must differ, or their order would not matter.
    let mut leaf = vec![7; CHUNK];
    leaf.push(8);
    let leaf = Bytes::from(leaf);
    let pointer = CapsulePointer::new(
        blake3::hash(&leaf).to_hex().to_string(),
        leaf.len() as u64,
        1,
        leaf.len() as u64 - 1,
        "3".repeat(64),
        0,
        vec!["2".repeat(64)],
        "1".repeat(64),
    )
    .unwrap();
    let mut chunks = encode_leaf(&leaf);
    assert_eq!(decode_leaf(&pointer, &chunks).unwrap(), leaf);
    chunks.swap(0, 1);
    assert!(decode_leaf(&pointer, &chunks).is_err());
}
