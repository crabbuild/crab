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
    async fn prepare(&self, plan: u8, padding: usize) -> (Submission, Bytes) {
        // This fixture's empty root lacks the branch that the first push moves.
        let old = self.tip(MAIN).unwrap_or_else(|| "0".repeat(40));
        let edit = CapsuleRefEdit::new(MAIN, Some(old), Some(oid(plan)), None);
        self.prepare_edits(plan, vec![edit], padding).await
    }

    /// Prepare changes of refs to the given values.
    async fn change(&self, plan: u8, refs: &[(&str, Option<u8>)]) -> Submission {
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
    ) -> (Submission, Bytes) {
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
        )
        .await
        .unwrap();
        let leaf = encode_leaf(&logged.leaf);
        let submission = Submission {
            session: self.session,
            opened: self.opened,
            epoch: self.epoch,
            authority: Authority::begin(),
            policy: PolicyVersion {
                protections: 0,
                rulesets: 0,
            },
            request: request(plan),
            transaction,
            entry: Entry {
                placement: 1,
                publication: logged.publication,
                heads: logged.heads,
                chunks: leaf.len(),
            },
            leaf,
            hints: Hints::default(),
            closure: None,
            webhooks: None,
            applied: self.applied,
        };
        (submission, logged.leaf)
    }

    async fn append(&self, mut submission: Submission) -> Outcome {
        // Tests may prepare an entry long before they append it.
        submission.authority = Authority::begin();
        self.write::<Append>(submission).await
    }

    async fn accept(&mut self, plan: u8) -> u64 {
        let (submission, _) = self.prepare(plan, 64).await;
        self.commit(submission).await
    }

    /// Append an entry that has to be accepted, and show its refs.
    async fn commit(&mut self, submission: Submission) -> u64 {
        let heads = submission.entry.heads.clone();
        let Outcome::Accepted { sequence } = self.append(submission).await else {
            panic!("the append was not accepted");
        };
        let heads = heads.into_iter().map(|accepted| accepted.head);
        self.heads
            .extend(heads.map(|head| (head.ref_name().to_owned(), head)));
        sequence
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
    }

    /// Accept a direct decision, then record its completion.
    async fn decide(&self) -> bool {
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
            billing_owner: None,
            billing_acknowledged_at_ms: None,
            billing_sequence: None,
            billing_activation: None,
        };
        let attempt = decision.attempt;
        let client = &self.cell.client;
        let command = client.command::<Decide>(self.cell.target, identity(), decision);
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
async fn an_accepted_entry_keeps_its_exact_leaf_until_the_origin_has_it() {
    let owner = Owner::start().await;
    // More than one page of leaf documents.
    let (submission, leaf) = owner.prepare(1, (CHUNKS_PER_PAGE + 1) * CHUNK).await;
    let publication = submission.entry.publication.clone();
    let chunks = submission.entry.chunks;
    assert!(chunks > CHUNKS_PER_PAGE);
    assert_eq!(
        owner.append(submission).await,
        Outcome::Accepted { sequence: 1 }
    );

    let page = owner.load(0).await;
    assert!(!page.state.is_settled());
    let [(1, entry)] = page.entries.as_slice() else {
        panic!("expected the accepted entry");
    };
    assert_eq!(entry.publication, publication);
    let mut stored = Vec::new();
    while stored.len() < chunks {
        let input = LeafInput {
            sequence: 1,
            skip: stored.len(),
        };
        let query = owner
            .cell
            .client
            .query::<Leaf>(owner.cell.target, None, input);
        stored.extend(query.await.unwrap().output);
    }
    assert_eq!(decode_leaf(&publication, &stored).unwrap(), leaf);

    assert!(owner.settle(owner.epoch, 1).await.unwrap().is_settled());
    assert!(owner.load(0).await.entries.is_empty());
    let input = LeafInput {
        sequence: 1,
        skip: 0,
    };
    let query = owner
        .cell
        .client
        .query::<Leaf>(owner.cell.target, None, input);
    assert!(query.await.unwrap().output.is_empty());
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
    let shown = |entry: &Entry| {
        let heads = entry.heads.iter().map(|accepted| {
            let shown = accepted.head.visible(&BTreeSet::new());
            (
                accepted.head.ref_name().to_owned(),
                shown.oid().map(str::to_owned),
            )
        });
        heads.collect::<Vec<_>>()
    };
    let expected = [
        ("refs/heads/next".to_owned(), Some(oid(1))),
        (topic.to_owned(), None),
        (tag.to_owned(), Some(oid(3))),
    ];
    assert_eq!(shown(&page.entries[1].1), expected);
    // Both later heads name the entry that they replace.
    let first = &page.entries[0].1.publication.transaction_id;
    for accepted in &page.entries[1].1.heads[1..] {
        assert_eq!(accepted.predecessor.as_ref(), Some(first));
    }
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
    swapped.entry.heads.swap(0, 1);
    let mut missing = owner.change(1, &refs[..2]).await;
    missing.entry.heads.pop();
    for submission in [too_many, foreign, swapped, missing] {
        let client = &owner.cell.client;
        let command = client.command::<Append>(owner.cell.target, identity(), submission);
        assert!(command.await.is_err());
    }
    assert!(owner.load(0).await.state.is_settled());
    let allowed = owner.change(1, &refs[..MAX_REFS]).await;
    let accepted = Outcome::Accepted { sequence: 1 };
    assert_eq!(owner.append(allowed).await, accepted);
    fixtures::close(&owner._server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_request_finds_its_latest_transaction() {
    let mut owner = Owner::start().await;
    let topic = "refs/heads/topic";
    let create = owner.change(1, &[(topic, Some(1))]).await;
    let first = create.transaction.clone();
    owner.commit(create).await;
    assert_eq!(owner.read::<FindRequest>(request(1)).await, Some(first));
    let delete = owner.change(2, &[(topic, None)]).await;
    owner.commit(delete).await;
    // The same bytes from the client are a new push once the branch is gone.
    let again = owner.change(1, &[(topic, Some(1))]).await;
    let latest = again.transaction.clone();
    assert_eq!(owner.commit(again).await, 3);
    // The receipt outlives the entry that it names.
    owner.settle(owner.epoch, 3).await.unwrap();
    assert_eq!(owner.read::<FindRequest>(request(1)).await, Some(latest));
    assert_eq!(owner.read::<FindRequest>(request(3)).await, None);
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
    assert!(state.session.is_nil() && state.is_settled());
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
    assert!(!owner.decide().await);
    owner.settle(owner.epoch, 1).await.unwrap();
    // This session saw the settled log but has not appended to it.
    owner.reopen().await;
    assert!(owner.decide().await);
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
    // Whoever changes access or organization policy waits this long to report it.
    Authority::settled().await;
    assert_eq!(owner.write::<Append>(push).await, Outcome::Expired);
    assert!(owner.load(0).await.state.is_settled());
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
        let (mut push, _) = owner.prepare(1, 64).await;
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
        push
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

    let accepted = Outcome::Accepted { sequence: 1 };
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
        push.webhooks = Some(Vec::new());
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
fn a_leaf_must_match_its_publication() {
    // Chunks must differ, or their order would not matter.
    let mut leaf = vec![7; CHUNK];
    leaf.push(8);
    let leaf = Bytes::from(leaf);
    let publication = CoordinatedCapsulePublication {
        base_root_digest: "1".repeat(64),
        transaction_id: "2".repeat(64),
        activation_id: "3".repeat(64),
        run_hash: blake3::hash(&leaf).to_hex().to_string(),
        run_size: leaf.len() as u64,
    };
    let mut chunks = encode_leaf(&leaf);
    assert_eq!(decode_leaf(&publication, &chunks).unwrap(), leaf);
    chunks.swap(0, 1);
    assert!(decode_leaf(&publication, &chunks).is_err());
}
