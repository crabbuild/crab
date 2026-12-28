//! Follow automatic runs through one native Repository Cell.
use super::*;
use crate::actions::{
    Planned,
    plan::{Event, Outcome, Plan, fixture, fixture_event},
};
use crate::cells::{
    application,
    enrollment::Enrollment,
    repository::{
        CreatePull, CreatePullInput, CreatePullOutcome, MergeMethod, PullMerge,
        PullMergeTransition, PullRecord, PullState, RepositoryAuthor, TransitionPullMerge,
        TransitionPullMergeInput, TransitionPullMergeOutcome, UpdatePull, UpdatePullInput,
        UpdatePullOutcome, checks::required, git_publication, pull_auto_merge as merge_queue,
    },
    runtime, unix_now_ms,
};
use cellule::sdk::containers::{SandboxAllocation, SandboxAllocationState};
use ed25519_dalek::{Signer, SigningKey};
use permits::{Assignment, Evidence, ExecutorPermit};
use serde_json::json;
use std::sync::Arc;

const BRANCH: &str = "refs/heads/main";
const TOPIC: &str = "refs/heads/topic";
const PATH: &str = ".github/workflows/ci.yml";
const OTHER: &str = ".github/workflows/lint.yml";
const NAME: &str = "team/private";

const PLAIN: &str = r#"on: [push, pull_request, merge_group]
jobs:
  ci:
    runs-on: ubuntu-latest
    steps: [{run: "echo ${{ github.event_name }}"}]
"#;

const LONG: &str = r#"on: [push, pull_request, merge_group]
jobs:
  ci:
    runs-on: ubuntu-latest
    timeout-minutes: 150
    steps: [{run: "cargo test"}]
"#;

// Only a pull request may cancel the run in progress.
const GROUPED: &str = r#"on: [push, pull_request, merge_group]
concurrency:
  group: deploy
  cancel-in-progress: ${{ github.event_name == 'pull_request' }}
jobs:
  ci:
    runs-on: ubuntu-latest
    concurrency: production
    steps: [{run: "echo ${{ github.event_name }}"}]
"#;

const SERIAL: &str = r#"on: [push, pull_request, merge_group]
jobs:
  ci:
    runs-on: ubuntu-latest
    strategy: {max-parallel: 1, matrix: {leg: [a, b]}}
    concurrency: production
    steps: [{run: "echo ${{ github.event_name }}"}]
"#;

// Only a run knows its pull request.
const SCOPED: &str = r#"on: [push, pull_request, merge_group]
concurrency:
  group: ci-${{ github.event.pull_request.number || github.ref }}
  cancel-in-progress: true
jobs:
  ci:
    runs-on: ubuntu-latest
    steps: [{run: "echo ${{ github.event_name }}"}]
"#;

const CONDITIONAL: &str = r#"on: [push, pull_request, merge_group]
concurrency: {group: deploy, cancel-in-progress: true}
jobs:
  ci:
    if: github.head_ref != 'topic'
    runs-on: ubuntu-latest
    steps: [{run: "echo ${{ github.event_name }}"}]
"#;

const TIMED: &str = r#"on:
  schedule:
    - cron: '* * * * *'
jobs:
  ci:
    runs-on: ubuntu-latest
    steps: [{run: "echo ${{ github.event.schedule }}"}]
"#;

const MANUAL: &str = r#"on: workflow_dispatch
concurrency: {group: deploy, cancel-in-progress: true}
jobs:
  ci:
    runs-on: ubuntu-latest
    concurrency: production
    steps: [{run: exit}]
"#;

fn oid(digit: char) -> String {
    digit.to_string().repeat(40)
}

fn transaction() -> String {
    "d".repeat(64)
}

fn on_push(source: &str) -> Plan {
    let event = Event::Push {
        branch: "main".into(),
        changed_paths: None,
    };
    fixture_event(source, event).unwrap()
}

fn on_pull(source: &str) -> Plan {
    let event = Event::PullRequest {
        base: "main".into(),
        activity: "opened".into(),
        changed_paths: None,
    };
    fixture_event(source, event).unwrap()
}

fn on_group(source: &str) -> Plan {
    let event = Event::MergeGroup {
        base: "main".into(),
    };
    fixture_event(source, event).unwrap()
}

fn push_plan() -> Plan {
    on_push(PLAIN)
}

fn pull_plan() -> Plan {
    on_pull(PLAIN)
}

fn group_plan() -> Plan {
    on_group(PLAIN)
}

fn person(name: &str) -> RepositoryAuthor {
    RepositoryAuthor {
        issuer: "https://identity.test".into(),
        subject: name.into(),
        name: name.into(),
    }
}

fn identity(name: &str) -> IdentityKey {
    let RepositoryAuthor {
        issuer, subject, ..
    } = person(name);
    IdentityKey { issuer, subject }
}

// The newest attempt of the only run that an event started.
fn receipt(ctx: &Transaction<'_>, event: Uuid) -> Result<Saved> {
    let mut runs = ctx.documents_after(&event_runs(event), None, 2)?;
    let (_, saved) = runs.pop().unwrap();
    assert!(runs.is_empty());
    Ok(saved)
}

fn selected(ctx: &Transaction<'_>, event: Uuid, workflow: Uuid) -> Result<Saved> {
    Ok(ctx.document(&automatic_receipt(event, workflow))?.unwrap())
}

// Settle an attempt in the order its ActionRun reports it.
fn complete(ctx: &mut Transaction<'_>, run: &Run, status: &str) -> Result<()> {
    let demand = Demand {
        key: run.key,
        ready: BTreeSet::new(),
    };
    acknowledged(ctx, demand, run.queued_ms, None)?;
    let number = check(ctx, run)?;
    native::publish(ctx, run, number, native::Phase::Running)?;
    Finish::execute(ctx, (run.clone(), status.into()))?;
    Ok(())
}

fn finish(ctx: &mut Transaction<'_>, event: Uuid, status: &str) -> Result<Run> {
    let run = receipt(ctx, event)?.run;
    complete(ctx, &run, status)?;
    Ok(run)
}

fn check(ctx: &mut Transaction<'_>, run: &Run) -> Result<u64> {
    let entry = Lookup::execute(ctx, run.key.run)?.unwrap();
    Ok(entry.check.unwrap())
}

fn rerun(ctx: &mut Transaction<'_>, previous: &Run, plan: Plan) -> Result<Option<Run>> {
    let submission = Uuid::now_v7();
    let binding = Binding {
        repository: previous.key.repository,
        owner_epoch: previous.owner_epoch,
        actor: identity("writer"),
        submission,
        fingerprint: "f".repeat(64),
    };
    let request = rerun::Rerun {
        binding: binding.clone(),
        previous: previous.key,
        plan,
        replay: Replay::default(),
    };
    let run = match rerun::Rerun::execute(ctx, request)? {
        MutationResult::Success(Decision::Accepted(run)) => *run,
        MutationResult::Rejected(Decision::Conflict) => return Ok(None),
        _ => panic!("unexpected rerun decision"),
    };
    assert_eq!(run.key.run, previous.key.run);
    assert_eq!(run.key.attempt, previous.key.attempt + 1);
    // The writer's submission and the event both resolve to the new attempt.
    let lookup = Receipt {
        repository: binding.repository,
        owner_epoch: binding.owner_epoch,
        actor: binding.actor.clone(),
        submission,
    };
    assert_eq!(Receipt::execute(ctx, lookup)?, Some(run.key));
    let selected = selected(ctx, run.event, run.workflow)?;
    assert!(selected.run == run);
    assert_eq!(selected.binding.submission, run.event);
    assert_ne!(selected.binding.actor, binding.actor);
    Ok(Some(run))
}

fn publish(
    ctx: &mut Transaction<'_>,
    repository: Uuid,
    commit: String,
    plan: Plan,
) -> Result<Uuid> {
    let event = announce(ctx, repository, commit)?;
    start(ctx, event, plan)?;
    Ok(event)
}

fn approved_by(ctx: &Transaction<'_>) -> Arc<push::Policy> {
    let approvals = ctx.executor.unwrap().approvals.current();
    let repository = approvals.policies().next().unwrap().repository;
    approvals.policy(repository).unwrap()
}

fn updated(ctx: &Transaction<'_>, repository: Uuid, commit: String) -> push::Push {
    let workflows = approved_by(ctx).select(ctx.now_ms(), |w| w.on_push);
    push::Push {
        binding: Binding {
            repository,
            owner_epoch: 1,
            actor: identity("pusher"),
            submission: Uuid::now_v7(),
            fingerprint: push::digest(&workflows),
        },
        origin: push::Origin {
            plan: "e".repeat(64),
            previous: None,
            comparison: None,
        },
        reference: BRANCH.into(),
        commit,
        tag_oid: None,
        workflows,
        refusable: true,
    }
}

fn announce(ctx: &mut Transaction<'_>, repository: Uuid, commit: String) -> Result<Uuid> {
    let push = updated(ctx, repository, commit);
    let event = push.binding.submission;
    assert!(push::reserve(ctx, &push)?);
    push::published(ctx, push, transaction(), false, &BTreeMap::new())?;
    Ok(event)
}

fn planned(plan: Plan) -> skips::Planning {
    Ok(Box::new(Planned {
        plan,
        revision: None,
        full_name: NAME.into(),
    }))
}

fn start(ctx: &mut Transaction<'_>, event: Uuid, plan: Plan) -> Result<()> {
    resolve(ctx, event, [(PATH.into(), planned(plan))].into())
}

fn resolve(ctx: &mut Transaction<'_>, event: Uuid, plans: skips::Plans) -> Result<()> {
    let resolve = push::Resolve {
        event,
        transaction: transaction(),
        plans,
    };
    push::Resolve::execute(ctx, resolve)?;
    Ok(())
}

// A newer event has replaced this one, so it reports nothing.
fn abandon(ctx: &mut Transaction<'_>, event: Uuid) -> Result<()> {
    resolve(ctx, event, [(PATH.into(), Err(None))].into())
}

fn pushes(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let publish = |ctx: &mut Transaction<'_>| publish(ctx, repository, oid('a'), push_plan());
    let event = publish(ctx)?;
    let queued = receipt(ctx, event)?.run;
    assert!(rerun(ctx, &queued, push_plan())?.is_none());
    let first = finish(ctx, event, "failure")?;
    let number = check(ctx, &first)?;
    let failed = native::owned(ctx, &first, number)?.unwrap();
    assert_eq!((failed.status, failed.conclusion), (2, Some(2)));

    let second = rerun(ctx, &first, push_plan())?.unwrap();
    assert_eq!(check(ctx, &second)?, number);
    let queued = native::owned(ctx, &second, number)?.unwrap();
    assert_eq!((queued.status, queued.conclusion), (0, None));
    assert!(queued.version > failed.version);
    finish(ctx, event, "success")?;
    let passed = native::owned(ctx, &second, number)?.unwrap();
    assert_eq!(passed.conclusion, Some(native::SUCCESS));

    // Publishing the same commit again gives its check to a new run.
    let newer = publish(ctx)?;
    assert!(rerun(ctx, &second, push_plan())?.is_none());
    let newer = finish(ctx, newer, "failure")?;
    assert_eq!(check(ctx, &newer)?, number);
    assert!(rerun(ctx, &second, push_plan())?.is_none());
    let third = rerun(ctx, &newer, push_plan())?.unwrap();

    // The run ends before the reply to its cancellation arrives. A new attempt
    // must wait for that reply, because the wake it leaves names this run.
    report(ctx, &third, &[])?;
    let cancel = CancelRun {
        attempt: third.key.attempt,
        repository,
        owner_epoch: third.owner_epoch,
        run: third.key.run,
    };
    CancelRun::execute(ctx, cancel)?;
    Finish::execute(ctx, (third.clone(), "cancelled".into()))?;
    assert!(rerun(ctx, &third, push_plan())?.is_none());
    report(ctx, &third, &[])?;
    assert!(rerun(ctx, &third, push_plan())?.is_some());
    finish(ctx, newer.event, "success")?;
    Ok(())
}

fn open(ctx: &mut Transaction<'_>) -> Result<PullRecord> {
    let input = CreatePullInput {
        metadata: Default::default(),
        code_owner_requests: Default::default(),
        draft: false,
        submission_id: *Uuid::now_v7().as_bytes(),
        author: person("author"),
        title: "Change".into(),
        body: String::new(),
        base_ref: BRANCH.into(),
        base_oid: oid('a'),
        head_ref: TOPIC.into(),
        head_repository: None,
        head_oid: oid('b'),
    };
    let MutationResult::Success(CreatePullOutcome::Created(pull)) =
        CreatePull::execute(ctx, input)?
    else {
        panic!("pull request was not created");
    };
    Ok(*pull)
}

fn edit(
    ctx: &mut Transaction<'_>,
    pull: &PullRecord,
    title: Option<String>,
    state: Option<PullState>,
) -> Result<PullRecord> {
    let input = UpdatePullInput {
        number: pull.number,
        actor: person("author"),
        can_triage: true,
        version: pull.version,
        title,
        body: None,
        state,
        reopen_comparison: None,
        label_ids: None,
        assignees: None,
    };
    let MutationResult::Success(UpdatePullOutcome::Updated(pull)) =
        UpdatePull::execute(ctx, input)?
    else {
        panic!("pull request was not updated");
    };
    Ok(*pull)
}

fn admit(
    ctx: &mut Transaction<'_>,
    event: Uuid,
    commit: String,
    parents: Option<gate::Parents>,
    plan: Plan,
) -> Result<()> {
    let plans = [(PATH.into(), planned(plan))].into();
    answer(ctx, event, commit, parents, plans)
}

// Publish the merge that an event tests and what became of its workflows.
fn answer(
    ctx: &mut Transaction<'_>,
    event: Uuid,
    commit: String,
    parents: Option<gate::Parents>,
    plans: skips::Plans,
) -> Result<()> {
    let prepare = pull::Step::Prepare(commit.clone());
    let publish = pull::Step::Published {
        commit,
        transaction: transaction(),
        parents,
        plans,
    };
    for (step, waiting) in [(prepare, true), (publish, false)] {
        assert!(matches!(
            pull::Resolve::execute(ctx, pull::Resolve { event, step })?,
            MutationResult::Success(more) if more == waiting
        ));
    }
    Ok(())
}

fn evidence(
    ctx: &mut Transaction<'_>,
    pull: &PullRecord,
    workflow: Uuid,
    parents: &gate::Parents,
    queue: Option<queue::Publication>,
) -> Result<gate::Evidence> {
    let candidate = queue.as_ref().map(|queue| queue.commit.clone());
    let queued = candidate.is_some();
    let input = required::Input {
        head: pull.head_oid.clone(),
        pull: pull.number,
        candidate,
        contexts: Vec::new(),
        workflows: vec![workflow],
        comparison: Some(gate::Comparison {
            epoch: 1,
            version: pull.version,
            base: pull.base_oid.clone(),
            parents: parents.clone(),
            queue,
        }),
        connections: Vec::new(),
        pipelines: Vec::new(),
    };
    gate::select(ctx, &input, workflow, queued)
}

// Return the run and check that the merge gate selects for a pull request.
fn gate(
    ctx: &mut Transaction<'_>,
    pull: &PullRecord,
    workflow: Uuid,
    parents: &gate::Parents,
    queue: Option<queue::Publication>,
) -> Result<(Uuid, Option<u8>)> {
    match evidence(ctx, pull, workflow, parents, queue)? {
        gate::Evidence::Current { run, check, .. } => Ok((run, check.conclusion)),
        gate::Evidence::Blocked(reason) => panic!("{reason}"),
        gate::Evidence::Needed(_) => panic!("the queue candidate has no run"),
    }
}

fn parents() -> Result<gate::Parents> {
    let transactions = json!({"base":"1".repeat(64),"head":"2".repeat(64)});
    Ok(serde_json::from_value(transactions)?)
}

fn arrange(ctx: &mut Transaction<'_>, change: merge_queue::Change) -> Result<()> {
    assert!(matches!(
        merge_queue::Edit::execute(ctx, change)?,
        MutationResult::Success(merge_queue::Outcome::Saved)
    ));
    Ok(())
}

// Queue a merge and publish its candidate as the worker does.
fn candidate(ctx: &mut Transaction<'_>, pull: &PullRecord) -> Result<(Uuid, queue::Publication)> {
    let job = merge_queue::Job {
        pull: pull.number,
        id: Uuid::now_v7(),
        actor: person("author"),
        base_ref: BRANCH.into(),
        head_ref: TOPIC.into(),
        head_repository: None,
        head_oid: pull.head_oid.clone(),
        tracked_head: None,
        initial_base_oid: pull.base_oid.clone(),
        initial_version: pull.version,
        generation: 0,
        queue_method_revision: 0,
        comparison_revision: None,
        method: MergeMethod::MergeCommit,
        message: String::new(),
        when_ready: false,
        queue: None,
    };
    let id = job.id;
    let arm = merge_queue::Change::Arm {
        version: pull.version,
        job: Box::new(job),
        queue: true,
        configured_queue_required: true,
        ruleset_queue_required: true,
    };
    let test = merge_queue::Change::Test {
        pull: pull.number,
        id,
        attempt: merge_queue::QueueTest {
            request_id: Uuid::now_v7(),
            version: pull.version,
            base_oid: pull.base_oid.clone(),
            previous_oid: None,
            order_revision: 0,
        },
        configured_queue_required: true,
        ruleset_queue_required: true,
    };
    arrange(ctx, arm)?;
    arrange(ctx, test)?;
    let publication = queue::Publication {
        commit: oid('e'),
        transaction: transaction(),
        prefix: pull.base_oid.clone(),
    };
    Ok((id, publication))
}

fn pulls(ctx: &mut Transaction<'_>, workflow: Uuid) -> Result<()> {
    let parents = parents()?;
    let opened = open(ctx)?;
    let event = latest(ctx, &opened)?;
    admit(ctx, event, oid('c'), Some(parents.clone()), pull_plan())?;
    let first = finish(ctx, event, "failure")?;
    let id = first.key.run;
    assert_eq!(gate(ctx, &opened, workflow, &parents, None)?, (id, Some(2)));

    // A title edit advances the pull request without changing its commits.
    let current = edit(ctx, &opened, Some("Retitled".into()), None)?;
    assert!(rerun(ctx, &first, pull_plan())?.is_some());
    assert_eq!(gate(ctx, &current, workflow, &parents, None)?, (id, None));
    let second = finish(ctx, event, "success")?;
    let success = (id, Some(native::SUCCESS));
    assert_eq!(gate(ctx, &current, workflow, &parents, None)?, success);

    // The queue starts its candidate from the event's own receipt, so a rerun
    // must leave that receipt usable.
    let (id, publication) = candidate(ctx, &current)?;
    let select = |ctx: &mut Transaction<'_>| {
        queue::select(
            ctx,
            current.number,
            current.version,
            workflow,
            &current.head_oid,
            &publication,
        )
    };
    let queue::Selection::Needed(request) = select(ctx)? else {
        panic!("the queue candidate needs a run");
    };
    queue::Request::execute(ctx, request)?;
    let queue::Selection::Current(group, _) = select(ctx)? else {
        panic!("the queue candidate was not reserved");
    };
    admit(
        ctx,
        group,
        publication.commit.clone(),
        Some(parents.clone()),
        group_plan(),
    )?;
    let failed = finish(ctx, group, "failure")?;
    assert!(rerun(ctx, &failed, group_plan())?.is_some());
    let candidate = finish(ctx, group, "success")?;
    let selected = gate(ctx, &current, workflow, &parents, Some(publication.clone()))?;
    assert_eq!(selected, (candidate.key.run, Some(native::SUCCESS)));
    assert_eq!(gate(ctx, &current, workflow, &parents, None)?, success);
    let disarm = merge_queue::Change::Disarm {
        pull: current.number,
        id,
        reason: merge_queue::Stop::ChecksFailed,
        front_revision: None,
    };
    arrange(ctx, disarm)?;
    assert!(rerun(ctx, &candidate, group_plan())?.is_none());

    // The head result outlives the queue entry, but not the open pull request.
    let closed = edit(ctx, &current, None, Some(PullState::Closed))?;
    assert!(rerun(ctx, &second, pull_plan())?.is_none());
    assert_eq!(closed.state, PullState::Closed);
    Ok(())
}

fn latest(ctx: &Transaction<'_>, pull: &PullRecord) -> Result<Uuid> {
    let latest = ctx.document::<(Uuid, Option<Uuid>)>(&pull::latest(pull.number))?;
    Ok(latest.unwrap().0)
}

fn capture(ctx: &Transaction<'_>, base: char, head: Option<char>) -> Result<Uuid> {
    let push = Uuid::now_v7();
    let changes = refresh::Changes {
        reference: BRANCH.into(),
        base: oid(base),
        heads: head
            .map(|head| (TOPIC.into(), oid(head)))
            .into_iter()
            .collect(),
    };
    refresh::capture(ctx, push, changes)?;
    Ok(push)
}

fn pending(ctx: &Transaction<'_>, pull: &PullRecord) -> Result<pull::Pending> {
    Ok(ctx.document(&pull::key(latest(ctx, pull)?))?.unwrap())
}

// The base and head that the latest event is waiting to test.
fn waiting(ctx: &Transaction<'_>, pull: &PullRecord) -> Result<(String, String)> {
    let origin = pending(ctx, pull)?.origin;
    Ok((origin.base_oid, origin.head_oid))
}

// Pretend that Crab received the latest event a second earlier.
fn delay(ctx: &Transaction<'_>, pull: &PullRecord) -> Result<Uuid> {
    let mut pending = pending(ctx, pull)?;
    pending.received_ms -= 1000;
    let event = pending.binding.submission;
    ctx.put_document(&pull::key(event), &pending)?;
    Ok(event)
}

fn page(ctx: &mut Transaction<'_>) -> Result<refresh::Page> {
    let Some(push::Work::Refresh(page)) = refresh::due(ctx)? else {
        panic!("the base push reserved no sweep");
    };
    Ok(*page)
}

fn advance(ctx: &mut Transaction<'_>, page: refresh::Page, head: char) -> Result<()> {
    let refs = [(TOPIC.into(), oid(head))].into();
    refresh::Advance::execute(ctx, page.resolve(Some(&refs)))?;
    Ok(())
}

fn absent(
    ctx: &mut Transaction<'_>,
    event: Uuid,
    reason: Option<skips::Reason>,
    moved: Option<(char, char)>,
) -> Result<()> {
    let step = pull::Step::Absent {
        commit: None,
        reason,
        moved: moved.map(|(base, head)| (oid(base), oid(head))),
    };
    pull::Resolve::execute(ctx, pull::Resolve { event, step })?;
    Ok(())
}

fn fill(ctx: &Transaction<'_>, queued: usize) -> Result<()> {
    let mut ledger = state(ctx)?.unwrap();
    ledger.queued = queued;
    ctx.put_document(STATE, &ledger)
}

// Each event finds tips that moved before it was recorded. Only the newest
// one follows them, and a sweep must not schedule the same tips again.
fn moves(ctx: &mut Transaction<'_>) -> Result<()> {
    let pull = open(ctx)?;
    let first = delay(ctx, &pull)?;
    absent(ctx, first, None, Some(('c', 'd')))?;
    assert_eq!(latest(ctx, &pull)?, first);
    assert_eq!(pending(ctx, &pull)?.received_ms, ctx.now_ms());
    assert_eq!(waiting(ctx, &pull)?, (oid('c'), oid('d')));

    let push = capture(ctx, 'c', Some('e'))?;
    refresh::published(ctx, push, &transaction())?;
    let second = latest(ctx, &pull)?;
    absent(ctx, first, None, Some(('f', 'e')))?;
    assert_eq!(latest(ctx, &pull)?, second);
    assert_eq!(waiting(ctx, &pull)?, (oid('c'), oid('e')));
    assert_eq!(state(ctx)?.unwrap().queued, 1);

    let push = capture(ctx, 'f', None)?;
    refresh::published(ctx, push, &transaction())?;
    absent(ctx, second, None, Some(('f', 'e')))?;
    assert!(refresh::due(ctx)?.is_none());
    assert_eq!(latest(ctx, &pull)?, second);
    assert_eq!(waiting(ctx, &pull)?, (oid('f'), oid('e')));
    Ok(())
}

fn openings(ctx: &mut Transaction<'_>) -> Result<()> {
    let pull = open(ctx)?;
    let event = latest(ctx, &pull)?;
    absent(ctx, event, None, Some(('c', 'b')))?;
    assert_eq!(waiting(ctx, &pull)?, (oid('c'), oid('b')));
    absent(ctx, event, None, Some(('c', 'd')))?;
    assert_eq!(state(ctx)?.unwrap().queued, 0);
    Ok(())
}

fn merge(
    ctx: &mut Transaction<'_>,
    pull: &PullRecord,
    transition: PullMergeTransition,
) -> Result<PullRecord> {
    let merge = PullMerge {
        request_id: [7; 16],
        author: person("author"),
        method: MergeMethod::MergeCommit,
        pull_version: pull.version,
        base_oid: pull.base_oid.clone(),
        head_oid: pull.head_oid.clone(),
        commit_oid: oid('9'),
        message: String::new(),
        created_at_ms: 1,
        publication_plan: None,
        bypass_rulesets: Vec::new(),
        tested_candidate: false,
    };
    let input = TransitionPullMergeInput {
        pull: pull.number,
        merge,
        transition,
    };
    let MutationResult::Success(TransitionPullMergeOutcome::Applied(pull)) =
        TransitionPullMerge::execute(ctx, input)?
    else {
        panic!("the merge did not advance");
    };
    Ok(*pull)
}

// A pending merge starts no run. Giving it up must not leave the pull request
// without one after a push or the event's worker passed it by.
fn merges(ctx: &mut Transaction<'_>) -> Result<()> {
    use PullMergeTransition::{Abort, Begin};
    let pull = open(ctx)?;
    let first = latest(ctx, &pull)?;
    let pull = merge(ctx, &pull, Begin)?;
    let pull = merge(ctx, &pull, Abort)?;
    assert_eq!(latest(ctx, &pull)?, first);

    let pull = merge(ctx, &pull, Begin)?;
    let push = capture(ctx, 'c', None)?;
    refresh::published(ctx, push, &transaction())?;
    let page = page(ctx)?;
    advance(ctx, page, 'b')?;
    let pull = merge(ctx, &pull, Abort)?;
    let second = latest(ctx, &pull)?;
    assert_ne!(second, first);
    absent(ctx, first, None, Some(('c', 'b')))?;
    assert_eq!(latest(ctx, &pull)?, second);

    let pull = merge(ctx, &pull, Begin)?;
    absent(ctx, second, None, Some(('c', 'b')))?;
    assert_eq!(state(ctx)?.unwrap().queued, 0);
    let pull = merge(ctx, &pull, Abort)?;
    assert_ne!(latest(ctx, &pull)?, second);
    Ok(())
}

// Edit the pull request after each step that picks a comparison and before
// the step that reserves or starts its run.
fn edits(ctx: &mut Transaction<'_>) -> Result<()> {
    let retitle = |ctx: &mut Transaction<'_>, pull: &PullRecord| {
        edit(ctx, pull, Some(format!("Title {}", pull.version)), None)
    };
    let opened = open(ctx)?;
    let event = latest(ctx, &opened)?;
    let pull = retitle(ctx, &opened)?;
    admit(ctx, event, oid('c'), None, pull_plan())?;

    let push = capture(ctx, 'a', Some('e'))?;
    let pull = retitle(ctx, &pull)?;
    refresh::published(ctx, push, &transaction())?;
    assert_eq!(waiting(ctx, &pull)?, (oid('a'), oid('e')));

    let push = capture(ctx, 'f', None)?;
    refresh::published(ctx, push, &transaction())?;
    let page = page(ctx)?;
    let pull = retitle(ctx, &pull)?;
    advance(ctx, page, 'e')?;
    assert_eq!(waiting(ctx, &pull)?, (oid('f'), oid('e')));
    Ok(())
}

fn refusals(ctx: &mut Transaction<'_>, workflow: Uuid) -> Result<()> {
    let parents = parents()?;
    let pull = open(ctx)?;
    let blocked = |ctx: &mut Transaction<'_>| {
        let gate::Evidence::Blocked(reason) = evidence(ctx, &pull, workflow, &parents, None)?
        else {
            panic!("a refused event cannot satisfy the merge gate");
        };
        Ok::<_, Error>(reason)
    };
    let replaced = latest(ctx, &pull)?;
    let push = capture(ctx, 'a', Some('e'))?;
    refresh::published(ctx, push, &transaction())?;
    let current = latest(ctx, &pull)?;
    // The worker of the replaced event finishes last.
    absent(ctx, current, Some(skips::Reason::Conflict), None)?;
    absent(ctx, replaced, Some(skips::Reason::Definition), None)?;
    let skips = skips::List::execute(ctx, 1)?;
    let events: Vec<_> = skips.iter().map(|skip| skip.event).collect();
    assert_eq!(events, [current]);
    let expected = "No workflow run: the pull request conflicts with its base branch. Resolve the conflict and push the head branch.";
    assert_eq!(blocked(ctx)?, expected);

    // A full queue refuses the next head while a base sweep is running. The
    // sweep must still schedule the pull request once the queue has room.
    let push = capture(ctx, 'f', None)?;
    refresh::published(ctx, push, &transaction())?;
    fill(ctx, MAX_QUEUED)?;
    let push = capture(ctx, 'f', Some('d'))?;
    refresh::published(ctx, push, &transaction())?;
    let expected = "No workflow run: the repository queue is full. Wait for queued runs or cancel some, then update the branch or pull request again.";
    assert_eq!(blocked(ctx)?, expected);
    fill(ctx, 0)?;
    let page = page(ctx)?;
    advance(ctx, page, 'd')?;
    assert_eq!(waiting(ctx, &pull)?, (oid('f'), oid('d')));

    // Nothing tests the published merge, so its private ref goes at once.
    let event = latest(ctx, &pull)?;
    let unused = lines::Root::source(&pending(ctx, &pull)?.binding, &oid('c'));
    let refused = Err(Some(skips::Reason::Definition));
    let plans = [(PATH.into(), refused)].into();
    answer(ctx, event, oid('c'), Some(parents.clone()), plans)?;
    let expected = "No workflow run: the pull request changes the workflow, or a workflow or local action it uses. Merge the workflow change first. Pull requests run the base branch definition.";
    assert_eq!(blocked(ctx)?, expected);
    remove_root(ctx, &unused)
}

fn entry(ctx: &mut Transaction<'_>, run: &Run) -> Result<Entry> {
    Ok(Lookup::execute(ctx, run.key.run)?.unwrap())
}

// Acknowledge the last delivery with the jobs that ActionRun has ready.
fn report(ctx: &mut Transaction<'_>, run: &Run, ready: &[usize]) -> Result<()> {
    let row = entry(ctx, run)?;
    let demand = Demand {
        key: run.key,
        ready: ready.iter().copied().collect(),
    };
    let delivered = row.update.filter(|_| !row.pending);
    let now = ctx.now_ms();
    acknowledged(ctx, demand, now, delivered)
}

fn assignment(ctx: &Transaction<'_>, run: &Run, job: usize) -> Assignment {
    Assignment {
        run: run.clone(),
        job,
        executor: ctx.executor.unwrap().executor().into(),
        manifest: "b".repeat(64),
    }
}

fn sandbox(ctx: &mut Transaction<'_>, run: &Run, job: usize, evidence: Evidence) -> Result<()> {
    let permit = ExecutorPermit {
        assignment: assignment(ctx, run, job),
        evidence,
    };
    ExecutorPermit::execute(ctx, permit)?;
    Ok(())
}

fn launch(ctx: &mut Transaction<'_>, run: &Run, job: usize) -> Result<()> {
    let permitted = entry(ctx, run)?.permitted;
    granted(ctx, run.key, &permitted, ctx.now_ms())?;
    sandbox(ctx, run, job, Evidence::Open)
}

fn allocation(ctx: &Transaction<'_>, run: &Run, job: usize) -> Result<SandboxAllocation> {
    Ok(SandboxAllocation {
        name: assignment(ctx, run, job).name()?,
        parent_incarnation: "e".repeat(32),
        generation: 1,
        revision: 1,
        binding: crate::cells::sandbox::BINDING.into(),
        parameters_digest: "c".repeat(64),
        execution_name: format!("sandbox-{}", "f".repeat(64)),
        execution_scope: format!("Sandbox:sandbox-{}", "f".repeat(64)),
        state: SandboxAllocationState::Reserved,
    })
}

fn retire(ctx: &mut Transaction<'_>, run: &Run, job: usize) -> Result<()> {
    let mut child = allocation(ctx, run, job)?;
    sandbox(ctx, run, job, Evidence::Catalog(child.clone()))?;
    child.revision += 1;
    child.state = SandboxAllocationState::Deleted;
    sandbox(ctx, run, job, Evidence::Catalog(child))
}

fn long_job(ctx: &mut Transaction<'_>, repository: Uuid, cancel: bool) -> Result<()> {
    let event = publish(ctx, repository, oid('a'), on_push(LONG))?;
    let run = receipt(ctx, event)?.run;
    report(ctx, &run, &[0])?;
    launch(ctx, &run, 0)?;
    let mut child = allocation(ctx, &run, 0)?;
    child.state = SandboxAllocationState::Ready;
    let permit = ExecutorPermit {
        assignment: assignment(ctx, &run, 0),
        evidence: Evidence::Catalog(child.clone()),
    };
    sandbox(ctx, &run, 0, permit.evidence.clone())?;
    let deadline = ctx.now_ms() + 150 * 60_000;
    let sign = |ctx: &Transaction<'_>, sequence| -> Result<reports::Report> {
        let mut input = reports::Report {
            assignment: permit.assignment.clone(),
            sequence,
            valid_until_ms: ctx.now_ms() + reports::LEASE_MS,
            result: None,
            caches: Vec::new(),
            signature: Vec::new(),
        };
        let key = &ctx.executor.unwrap().key;
        input.signature = key.sign(&input.message(&permit)?).to_bytes().to_vec();
        Ok(input)
    };
    // Renew through the old one-hour ceiling using the repository clock.
    for sequence in 1..=121 {
        ctx.wait(reports::LEASE_MS / 2);
        let input = sign(ctx, sequence)?;
        reports::Report::execute(ctx, input)?;
        let lease = entry(ctx, &run)?.leases[&0];
        assert_eq!(lease.deadline, deadline);
        assert_eq!(lease.until, ctx.now_ms() + reports::LEASE_MS);
    }
    ctx.wait(reports::LEASE_MS / 2);
    let late = sign(ctx, 122)?;
    if cancel {
        CancelRun::execute(
            ctx,
            CancelRun {
                repository,
                owner_epoch: run.owner_epoch,
                run: run.key.run,
                attempt: run.key.attempt,
            },
        )?;
        assert!(entry(ctx, &run)?.cancelling());
        assert!(entry(ctx, &run)?.leases.is_empty());
    } else {
        ctx.wait(reports::LEASE_MS / 2);
        reports::expire(ctx)?;
        assert!(matches!(entry(ctx, &run)?.update, Some(Scope::Jobs(batch))
            if matches!(batch.get(&0), Some(Change::Expired { lost: true, .. }))));
    }
    assert!(matches!(
        reports::Report::execute(ctx, late),
        Err(Error::RequestConflict)
    ));
    assert!(reports::next(ctx)?.is_none());
    report(ctx, &run, &[])?;
    assert!(entry(ctx, &run)?.executing.contains(&0));
    child.revision += 1;
    child.state = SandboxAllocationState::Deleted;
    sandbox(ctx, &run, 0, Evidence::Catalog(child))?;
    assert!(entry(ctx, &run)?.executing.is_empty());
    Ok(())
}

// A newer push waits for the run in progress and replaces the one that waited
// before it. A pull request cancels that run but still waits for its sandbox.
fn groups(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let push = |ctx: &mut Transaction<'_>, digit| {
        let event = publish(ctx, repository, oid(digit), on_push(GROUPED))?;
        let run = receipt(ctx, event)?.run;
        report(ctx, &run, &[0])?;
        Ok::<_, Error>(run)
    };
    let first = push(ctx, 'a')?;
    launch(ctx, &first, 0)?;
    let second = push(ctx, 'b')?;
    let third = push(ctx, 'c')?;
    assert_eq!(entry(ctx, &first)?.phase(), "executing");
    let replaced = entry(ctx, &second)?.superseded_by();
    assert_eq!(replaced, Some(third.key.run));
    let row = entry(ctx, &third)?;
    assert_eq!(row.behind(None), Some(first.key.run));
    assert_eq!((row.phase(), row.permitted.len()), ("pending", 0));
    retire(ctx, &first, 0)?;
    Finish::execute(ctx, (first, "failure".into()))?;
    launch(ctx, &third, 0)?;

    let opened = open(ctx)?;
    let event = latest(ctx, &opened)?;
    admit(ctx, event, oid('d'), None, on_pull(GROUPED))?;
    let newest = receipt(ctx, event)?.run;
    report(ctx, &newest, &[0])?;
    let replaced = entry(ctx, &third)?.superseded_by();
    assert_eq!(replaced, Some(newest.key.run));
    assert!(entry(ctx, &newest)?.permitted.is_empty());
    retire(ctx, &third, 0)?;
    Finish::execute(ctx, (third, "cancelled".into()))?;
    launch(ctx, &newest, 0)
}

// Start the push run and the first run of a pull request side by side.
fn both(
    ctx: &mut Transaction<'_>,
    repository: Uuid,
    source: &str,
) -> Result<(Run, PullRecord, Run)> {
    let event = publish(ctx, repository, oid('a'), on_push(source))?;
    let push = receipt(ctx, event)?.run;
    report(ctx, &push, &[0])?;
    launch(ctx, &push, 0)?;
    let pull = open(ctx)?;
    let event = latest(ctx, &pull)?;
    admit(ctx, event, oid('c'), Some(parents()?), on_pull(source))?;
    let first = receipt(ctx, event)?.run;
    assert_eq!(entry(ctx, &push)?.superseded_by(), None);
    Ok((push, pull, first))
}

// A newer commit replaces only the run of its own pull request.
fn scoped(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let (push, pull, first) = both(ctx, repository, SCOPED)?;
    report(ctx, &first, &[0])?;
    launch(ctx, &first, 0)?;
    let moved = capture(ctx, 'a', Some('e'))?;
    refresh::published(ctx, moved, &transaction())?;
    let event = latest(ctx, &pull)?;
    admit(ctx, event, oid('d'), None, on_pull(SCOPED))?;
    let second = receipt(ctx, event)?.run;
    let replaced = entry(ctx, &first)?.superseded_by();
    assert_eq!(replaced, Some(second.key.run));
    assert_eq!(entry(ctx, &push)?.superseded_by(), None);
    Ok(())
}

// A run with nothing to do takes no group. It is no failure, but it tested
// nothing, so it cannot satisfy a required workflow either.
fn skipped(ctx: &mut Transaction<'_>, repository: Uuid, workflow: Uuid) -> Result<()> {
    let (_, pull, run) = both(ctx, repository, CONDITIONAL)?;
    assert_eq!(entry(ctx, &run)?.behind(None), None);
    finish(ctx, run.event, "skipped")?;
    let (selected, conclusion) = gate(ctx, &pull, workflow, &parents()?, None)?;
    assert_eq!((selected, conclusion), (run.key.run, Some(4)));
    assert_ne!(conclusion, Some(native::SUCCESS));
    Ok(())
}

// The second leg becomes ready when the first one ends. It must not start,
// or replace the first result, before that sandbox is gone.
fn legs(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let event = publish(ctx, repository, oid('a'), on_push(SERIAL))?;
    let run = receipt(ctx, event)?.run;
    report(ctx, &run, &[0])?;
    launch(ctx, &run, 0)?;
    let mut row = entry(ctx, &run)?;
    row.observe(ctx, 0, Change::Completed(Outcome::default()))?;
    ctx.put_document(&index(run.key.run), &row)?;
    report(ctx, &run, &[1])?;
    let row = entry(ctx, &run)?;
    assert_eq!(row.behind(Some(1)), Some(run.key.run));
    assert!(row.update.is_none() && row.permitted.is_empty());
    retire(ctx, &run, 0)?;
    launch(ctx, &run, 1)
}

// A host that cannot start a sandbox can fail the job, but not complete it.
// The slot stays taken until the reservation is gone.
fn unstarted(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let event = publish(ctx, repository, oid('a'), push_plan())?;
    let run = receipt(ctx, event)?.run;
    report(ctx, &run, &[0])?;
    launch(ctx, &run, 0)?;
    let host = ctx.executor.unwrap();
    let permit = ExecutorPermit {
        assignment: assignment(ctx, &run, 0),
        evidence: Evidence::Open,
    };
    let send = |ctx: &mut Transaction<'_>, result| {
        let mut report = reports::Report {
            assignment: permit.assignment.clone(),
            sequence: 1,
            valid_until_ms: entry(ctx, &run)?.leases[&0].until,
            result,
            caches: Vec::new(),
            signature: Vec::new(),
        };
        let signature = host.key.sign(&report.message(&permit)?);
        report.signature = signature.to_bytes().to_vec();
        reports::Report::execute(ctx, report)
    };
    for result in [None, Some(Outcome::default())] {
        assert!(matches!(send(ctx, result), Err(Error::RequestConflict)));
    }
    let failure = Outcome {
        failed: true,
        ..Default::default()
    };
    send(ctx, Some(failure))?;
    report(ctx, &run, &[])?;
    let row = entry(ctx, &run)?;
    assert!(row.leases.is_empty() && row.permitted.is_empty());
    assert_eq!(row.executing, [0].into());
    retire(ctx, &run, 0)?;
    assert!(entry(ctx, &run)?.executing.is_empty());
    Ok(())
}

// Change a run as an earlier admission would have stored it.
fn amend(
    ctx: &mut Transaction<'_>,
    run: &Run,
    change: impl FnOnce(&Transaction<'_>, &mut Entry) -> Result<()>,
) -> Result<Run> {
    let mut row = entry(ctx, run)?;
    change(ctx, &mut row)?;
    ctx.put_document(&index(run.key.run), &row)?;
    Ok(row.run)
}

// A leg that starts at the last moment keeps its full time, and the next one
// can still start after the queue deadline.
fn overdue(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let queued = |ctx: &mut Transaction<'_>, digit, deadline| {
        let event = publish(ctx, repository, oid(digit), on_push(SERIAL))?;
        let run = receipt(ctx, event)?.run;
        amend(ctx, &run, |_, row| {
            row.run.queue_deadline_ms = deadline;
            Ok(())
        })
    };
    let now = ctx.now_ms();
    let late = queued(ctx, 'a', now)?;
    report(ctx, &late, &[0])?;
    assert!(entry(ctx, &late)?.permitted.is_empty());
    Finish::execute(ctx, (late, "timed_out".into()))?;

    let run = queued(ctx, 'b', now + 1)?;
    report(ctx, &run, &[0])?;
    launch(ctx, &run, 0)?;
    assert_eq!(entry(ctx, &run)?.leases[&0].deadline, run.deadline_ms);
    ctx.wait(1);
    amend(ctx, &run, |ctx, row| {
        row.observe(ctx, 0, Change::Completed(Outcome::default()))
    })?;
    report(ctx, &run, &[1])?;
    retire(ctx, &run, 0)?;
    launch(ctx, &run, 1)?;

    // Only the last lease of a job lasts until its time limit.
    let limit = run.deadline_ms;
    ctx.wait(limit - ctx.now_ms());
    for (at, lost) in [(limit - 1, true), (limit, false)] {
        let mut row = entry(ctx, &run)?;
        row.leases.get_mut(&1).unwrap().until = at;
        row.update = None;
        row.lose(ctx, 1)?;
        let ended = Change::Expired { at, lost };
        assert!(row.update == Some(Scope::Jobs([(1, ended)].into())));
    }
    Ok(())
}

// Two planning-only runs come first. The approval of a third run is replaced
// while it waits, and that of a fourth while its job runs.
fn capacity(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    for _ in 0..JOB_LIMIT {
        let planning = manual(ctx, repository)?;
        report(ctx, &planning, &[0])?;
    }
    let push = |ctx: &mut Transaction<'_>, digit| {
        let event = publish(ctx, repository, oid(digit), push_plan())?;
        let run = receipt(ctx, event)?.run;
        report(ctx, &run, &[0])?;
        Ok::<_, Error>(run)
    };
    let running = [push(ctx, 'a')?, push(ctx, 'b')?];
    for run in &running {
        launch(ctx, run, 0)?;
    }
    let replace = |ctx: &mut Transaction<'_>, run: &Run| {
        amend(ctx, run, |_, row| {
            row.run.enrollment = Some("f".repeat(64));
            Ok(())
        })
    };
    let waiting = push(ctx, 'c')?;
    let waiting = replace(ctx, &waiting)?;
    let next = push(ctx, 'd')?;
    assert!(entry(ctx, &next)?.permitted.is_empty());
    let [ended, revoked] = running;
    retire(ctx, &ended, 0)?;
    Finish::execute(ctx, (ended, "cancelled".into()))?;
    assert!(entry(ctx, &waiting)?.cancelling());
    assert_eq!(entry(ctx, &next)?.permitted, [0].into());

    let revoked = replace(ctx, &revoked)?;
    amend(ctx, &revoked, |ctx, row| {
        row.renew(ctx, 0, 1, ctx.now_ms()).map(drop)
    })?;
    reports::expire(ctx)?;
    let row = entry(ctx, &revoked)?;
    assert!(row.cancelling() && row.leases.is_empty());
    Ok(())
}

// The new owner has not published yet. The old run must not start, and the
// old approval must not reserve another one.
fn transferred(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let event = publish(ctx, repository, oid('a'), push_plan())?;
    let run = receipt(ctx, event)?.run;
    for epoch in [2, 1] {
        publication::Owned::execute(ctx, epoch)?;
        let registry = state(ctx)?.unwrap().registry.unwrap();
        assert_eq!((registry.epoch, registry.head), (2, None));
        assert!(registry.workflows.is_empty());
    }
    report(ctx, &run, &[0])?;
    assert!(entry(ctx, &run)?.cancelling());
    let pull = open(ctx)?;
    let reserved = ctx.document::<(Uuid, Option<Uuid>)>(&pull::latest(pull.number))?;
    assert!(reserved.is_none());
    Ok(())
}

// A deleted repository can neither plan an event nor remove an unused root.
// Both wake its Cell again once somebody owns the repository.
fn deleted(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let ended = publish(ctx, repository, oid('a'), push_plan())?;
    let ended = finish(ctx, ended, "failure")?;
    let event = publish(ctx, repository, oid('b'), push_plan())?;
    let queued = receipt(ctx, event)?.run;
    announce(ctx, repository, oid('c'))?;
    move_branch(ctx, None, Some((TOPIC, &root(repository, 'd'))))?;
    let now = ctx.now_ms();
    assert_eq!(deadline(ctx)?, Some(now));
    for epoch in [2, 1] {
        publication::Deleted::execute(ctx, epoch)?;
        assert_eq!(state(ctx)?.unwrap().epoch(), 2);
        assert!(paused(ctx)?);
    }
    // Only the start of the queued run and the retention of the ended one need
    // no publication.
    report(ctx, &queued, &[0])?;
    assert!(entry(ctx, &queued)?.cancelling());
    report(ctx, &queued, &[])?;
    let retained = entry(ctx, &ended)?.run.source_expires_ms;
    assert_eq!(deadline(ctx)?, Some(retained));

    // The report of a deletion can arrive after the restore that kept its
    // epoch. Only another deletion pauses the repository again.
    for (restored, late) in [(true, 2), (false, 3)] {
        if restored {
            publication::Owned::execute(ctx, late)?;
        }
        publication::Deleted::execute(ctx, late)?;
        assert_eq!(paused(ctx)?, !restored);
        assert_eq!(deadline(ctx)?, Some(if restored { now } else { retained }));
    }
    let attempt = decide(ctx, None, None)?;
    let published = publication::Published {
        attempt,
        epoch: 3,
        snapshot: None,
    };
    publication::Published::execute(ctx, published)?;
    assert_eq!(deadline(ctx)?, Some(now));
    Ok(())
}

// Nobody has started a run here, but a branch was deleted and pull requests
// need a refresh. A deletion ends the refresh and only pauses the other work.
fn unregistered(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let pull = open(ctx)?;
    let push = capture(ctx, 'c', None)?;
    refresh::published(ctx, push, &transaction())?;
    ctx.delete_document(&pull::key(latest(ctx, &pull)?))?;
    let mut ledger = state(ctx)?.unwrap();
    ledger.registry = None;
    ctx.put_document(STATE, &ledger)?;
    let unused = root(repository, 'a');
    move_branch(ctx, None, Some((TOPIC, &unused)))?;
    publication::Deleted::execute(ctx, 2)?;
    assert!(refresh::due(ctx)?.is_none());
    assert_eq!(deadline(ctx)?, None);
    publication::Owned::execute(ctx, 2)?;
    assert_eq!(deadline(ctx)?, Some(ctx.now_ms()));
    remove_root(ctx, &unused)
}

// The report of a restore got lost. The approval of its owner must resume the
// Cell, or this event would wait for the next push.
fn approved(ctx: &mut Transaction<'_>) -> Result<()> {
    let mut ledger = state(ctx)?.unwrap();
    ledger.registry.as_mut().unwrap().epoch = 0;
    ledger.deleted = 1;
    ctx.put_document(STATE, &ledger)?;
    assert!(paused(ctx)?);
    open(ctx)?;
    assert_eq!(deadline(ctx)?, Some(ctx.now_ms()));
    Ok(())
}

// Whether this server uses the approvals that another one names, and whether it
// tests the open pull requests again.
fn named(ctx: &mut Transaction<'_>, names: &push::Names) -> Result<(bool, bool)> {
    let answer = refresh::Approved::execute(ctx, names.clone())?;
    let MutationResult::Success(same) = answer else {
        panic!("the report was rejected");
    };
    Ok((same, refresh::active(ctx)?.is_some()))
}

// Every server names its approvals when it starts and when they change. Only
// other ones invalidate the results of open pull requests.
fn renewed(ctx: &mut Transaction<'_>) -> Result<()> {
    let pull = open(ctx)?;
    let opened = latest(ctx, &pull)?;
    let current = approved_by(ctx).names(ctx.now_ms());
    assert!(current.updates.is_some());
    for updates in [Some("f".repeat(64)), None] {
        let pushes = current.pushes.clone();
        let unknown = push::Names {
            pushes,
            updates,
            schedules: None,
        };
        assert_eq!(named(ctx, &unknown)?, (false, false));
    }
    assert_eq!(named(ctx, &current)?, (true, true));
    let page = page(ctx)?;
    advance(ctx, page, 'e')?;
    assert_ne!(latest(ctx, &pull)?, opened);
    assert_eq!(waiting(ctx, &pull)?, (oid('a'), oid('e')));
    assert_eq!(named(ctx, &current)?, (true, false));
    Ok(())
}

// A full queue refuses a push. A merge only loses its run.
fn overflow(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    fill(ctx, MAX_QUEUED)?;
    let push = updated(ctx, repository, oid('a'));
    assert!(!push::reserve(ctx, &push)?);
    let merge = push::Push {
        refusable: false,
        ..push
    };
    let event = merge.binding.submission;
    assert!(push::reserve(ctx, &merge)?);
    assert_eq!(state(ctx)?.unwrap().queued, MAX_QUEUED + 1);
    push::published(ctx, merge, transaction(), false, &BTreeMap::new())?;
    assert_eq!(state(ctx)?.unwrap().queued, MAX_QUEUED);
    assert_eq!(push::next(ctx)?, None);
    assert!(lines::held(ctx)?.is_empty());
    let skips = skips::List::execute(ctx, 1)?;
    assert!(matches!(&skips[..], [skip] if skip.event == event
        && matches!(skip.reasons[PATH], skips::Reason::QueueFull)));
    Ok(())
}

// Only planning can tell whether an approval covers a new version of the
// workflow. The push itself completes.
fn unapproved(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let event = announce(ctx, repository, oid('a'))?;
    start(ctx, event, on_push(GROUPED))?;
    let runs = ctx.documents_after::<Saved>(&event_runs(event), None, 1)?;
    assert!(runs.is_empty());
    let skips = skips::List::execute(ctx, 1)?;
    assert!(matches!(&skips[..], [skip] if skip.event == event
        && matches!(skip.reasons[PATH], skips::Reason::Unapproved)));

    // Only other approvals can cover it, and only while it is the tip.
    let current = approved_by(ctx).names(ctx.now_ms());
    named(ctx, &current)?;
    assert_eq!(push::next(ctx)?, None);
    let other = |ctx: &mut Transaction<'_>| {
        let mut last: push::Unapproved = ctx.document(push::UNAPPROVED)?.unwrap();
        last.approvals = None;
        ctx.put_document(push::UNAPPROVED, &last)?;
        named(ctx, &current)?;
        assert!(
            ctx.document::<push::Unapproved>(push::UNAPPROVED)?
                .is_none()
        );
        Ok::<_, Error>(push::next(ctx)?.map(|(_, id)| id))
    };
    assert_eq!(other(ctx)?, Some(event));
    assert_eq!(state(ctx)?.unwrap().queued, 1);
    assert!(skips::List::execute(ctx, 1)?.is_empty());
    start(ctx, event, on_push(GROUPED))?;
    assert_eq!(skips::List::execute(ctx, 1)?.len(), 1);
    assert_eq!(other(ctx)?, Some(event));
    start(ctx, event, push_plan())?;
    assert_eq!(receipt(ctx, event)?.run.commit, oid('a'));
    assert!(skips::List::execute(ctx, 1)?.is_empty());

    let event = announce(ctx, repository, oid('b'))?;
    start(ctx, event, on_push(GROUPED))?;
    assert_eq!(other(ctx)?, None);
    Ok(())
}

// Each workflow of an event has a queue place, a run and a verdict of its own.
// They share the commit, so its private ref goes with the last of their runs.
fn several(ctx: &mut Transaction<'_>, repository: Uuid, workflow: Uuid) -> Result<()> {
    let listed = gate::Available::execute(ctx, (1, BRANCH.into(), oid('a')))?;
    let paths: Vec<_> = listed.iter().map(|w| w.path.as_str()).collect();
    assert_eq!(paths, [PATH, OTHER]);
    let other = listed[1].id;
    let both = |plan: fn() -> Plan| -> skips::Plans {
        [PATH, OTHER]
            .map(|path| (path.into(), planned(plan())))
            .into()
    };
    let queued = |ctx: &Transaction<'_>| Ok::<_, Error>(state(ctx)?.unwrap().queued);

    // A new version of one workflow must not stop the run of the other one.
    let event = announce(ctx, repository, oid('a'))?;
    assert_eq!(queued(ctx)?, 2);
    let mut plans = both(push_plan);
    plans.insert(OTHER.into(), planned(on_push(GROUPED)));
    resolve(ctx, event, plans)?;
    assert_eq!(receipt(ctx, event)?.run.path, PATH);
    let skips = skips::List::execute(ctx, 1)?;
    let refused: Vec<_> = skips[0].reasons.iter().collect();
    assert!(matches!(refused[..], [(path, skips::Reason::Unapproved)] if path == OTHER));
    finish(ctx, event, "success")?;
    assert_eq!(queued(ctx)?, 0);

    let parents = parents()?;
    let pull = open(ctx)?;
    let event = latest(ctx, &pull)?;
    let merge = lines::Root::source(&pending(ctx, &pull)?.binding, &oid('c'));
    assert_eq!(queued(ctx)?, 2);
    answer(ctx, event, oid('c'), Some(parents.clone()), both(pull_plan))?;
    let first = selected(ctx, event, workflow)?.run;
    let second = selected(ctx, event, other)?.run;
    complete(ctx, &second, "failure")?;
    complete(ctx, &first, "success")?;
    let passed = |run: &Run| (run.key.run, Some(native::SUCCESS));
    let failed = |run: &Run| (run.key.run, Some(2));
    let head = |ctx: &mut Transaction<'_>, id| gate(ctx, &pull, id, &parents, None);
    assert_eq!(head(ctx, workflow)?, passed(&first));
    assert_eq!(head(ctx, other)?, failed(&second));
    let second = rerun(ctx, &second, pull_plan())?.unwrap();
    complete(ctx, &second, "success")?;
    assert_eq!(head(ctx, workflow)?, passed(&first));
    assert_eq!(head(ctx, other)?, passed(&second));

    // One request of either workflow tests the queue candidate with both.
    let (_, publication) = candidate(ctx, &pull)?;
    let tested = |ctx: &mut Transaction<'_>, id| {
        evidence(ctx, &pull, id, &parents, Some(publication.clone()))
    };
    let gate::Evidence::Needed(request) = tested(ctx, other)? else {
        panic!("the queue candidate needs a run");
    };
    assert!(matches!(tested(ctx, workflow)?, gate::Evidence::Needed(_)));
    queue::Request::execute(ctx, *request)?;
    assert_eq!(queued(ctx)?, 2);
    let (number, head) = (pull.number, &pull.head_oid);
    let slot = queue::select(ctx, number, pull.version, workflow, head, &publication)?;
    let queue::Selection::Current(group, _) = slot else {
        panic!("the queue candidate was not reserved");
    };
    let commit = publication.commit.clone();
    answer(ctx, group, commit, Some(parents.clone()), both(group_plan))?;
    for (id, status, conclusion) in [
        (workflow, "failure", 2),
        (other, "success", native::SUCCESS),
    ] {
        let run = selected(ctx, group, id)?.run;
        complete(ctx, &run, status)?;
        assert!(
            matches!(tested(ctx, id)?, gate::Evidence::Current { check, .. }
            if check.conclusion == Some(conclusion))
        );
    }

    expire(ctx, &first)?;
    assert_eq!(lines::next(ctx)?, None);
    expire(ctx, &second)?;
    remove_root(ctx, &merge)
}

// The private ref of a previous tip.
fn root(repository: Uuid, commit: char) -> lines::Root {
    lines::Root {
        repository,
        name: crate::git::actions_root(Uuid::now_v7(), crate::git::ACTIONS_PREVIOUS),
        commit: oid(commit),
    }
}

// Complete a publication the way its publisher or a later owner does.
fn move_branch(
    ctx: &mut Transaction<'_>,
    push: Option<push::Push>,
    kept: Option<(&str, &lines::Root)>,
) -> Result<()> {
    let attempt = decide(ctx, push, kept)?;
    complete_publication(ctx, attempt)
}

fn complete_publication(ctx: &mut Transaction<'_>, attempt: Uuid) -> Result<()> {
    use git_publication::{Completion, Finish};

    for completion in [
        Completion::Materialized(attempt),
        Completion::PinsRetired(attempt),
        // A lost reply repeats the command.
        Completion::PinsRetired(attempt),
    ] {
        Finish::execute(ctx, completion)?;
    }
    Ok(())
}

fn expire(ctx: &mut Transaction<'_>, run: &Run) -> Result<()> {
    // Time stands still within one command.
    amend(ctx, run, |ctx, row| {
        row.schedule_source(ctx, Some(ctx.now_ms()))
    })?;
    assert!(entry(ctx, run)?.retained());
    for _ in 0..2 {
        retention::expire(ctx)?;
        assert!(!entry(ctx, run)?.retained());
    }
    Ok(())
}

// Confirm the removal of the only root that no event needs any more.
fn remove_root(ctx: &mut Transaction<'_>, expected: &lines::Root) -> Result<()> {
    let now = ctx.now_ms();
    let Some(push::Work::RemoveRoot(unused)) = lines::due(ctx)? else {
        panic!("expected an unused root");
    };
    assert_eq!(
        (&unused.root, &unused.transaction),
        (expected, &transaction())
    );
    // The Cell asks again until Git has confirmed the removal.
    let retry = now + lines::RETRY_MS;
    assert_eq!(lines::next(ctx)?, Some((retry, unused.line)));
    for _ in 0..2 {
        lines::Removed::execute(ctx, unused.line)?;
    }
    assert_eq!(lines::next(ctx)?, None);
    Ok(())
}

// Two events move the branch forward and a third one rewrites it. The first
// two share the root of the replaced tip, which the third compares with.
fn rewritten(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let forward = |ctx: &mut Transaction<'_>, commit| {
        let push = updated(ctx, repository, oid(commit));
        let event = push.binding.submission;
        move_branch(ctx, Some(push), None)?;
        assert_eq!(lines::held(ctx)?, [BRANCH]);
        Ok::<_, Error>(event)
    };
    let planned = forward(ctx, 'a')?;
    start(ctx, planned, push_plan())?;
    let first = finish(ctx, planned, "failure")?;
    let skipped = forward(ctx, 'b')?;

    let mut push = updated(ctx, repository, oid('c'));
    push.origin.comparison = Some(push::Comparison::Previous);
    let rewrite = push.binding.submission;
    let kept = root(repository, 'b');
    move_branch(ctx, Some(push), Some((BRANCH, &kept)))?;
    assert_eq!(lines::held(ctx)?, [BRANCH]);
    start(ctx, rewrite, push_plan())?;
    let third = finish(ctx, rewrite, "success")?;

    // Only the last of its three events gives up the root. A new attempt takes
    // over what the previous one held.
    abandon(ctx, skipped)?;
    let second = rerun(ctx, &first, push_plan())?.unwrap();
    finish(ctx, planned, "success")?;
    expire(ctx, &third)?;
    assert!(lines::held(ctx)?.is_empty());
    assert_eq!(lines::next(ctx)?, None);
    expire(ctx, &second)?;
    remove_root(ctx, &kept)
}

// The approval names one branch at a time, but events of an earlier one stay.
// The last event of a line can also end while its root is being published.
fn abandoned(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let mut push = updated(ctx, repository, oid('a'));
    push.reference = TOPIC.into();
    push.refusable = false;
    let event = push.binding.submission;
    move_branch(ctx, Some(push), None)?;
    let main = announce(ctx, repository, oid('b'))?;
    let mut held = lines::held(ctx)?;
    held.sort();
    assert_eq!(held, [BRANCH, TOPIC]);

    let topic = root(repository, 'a');
    move_branch(ctx, None, Some((TOPIC, &topic)))?;
    assert_eq!(lines::held(ctx)?, [BRANCH]);
    assert_eq!(lines::next(ctx)?, None);
    abandon(ctx, event)?;
    remove_root(ctx, &topic)?;

    abandon(ctx, main)?;
    assert!(lines::held(ctx)?.is_empty());
    let unused = root(repository, 'b');
    move_branch(ctx, None, Some((BRANCH, &unused)))?;
    remove_root(ctx, &unused)?;
    assert!(lines::held(ctx)?.is_empty());
    assert_eq!(state(ctx)?.unwrap().queued, 0);
    Ok(())
}

// A publisher reads the held branches before it completes the publication of
// a former owner, so that event has to count already.
fn undecided(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let push = updated(ctx, repository, oid('a'));
    decide(ctx, Some(push), None)?;
    assert!(lines::held(ctx)?.is_empty());
    let recovery = git_publication::GetPending::execute(ctx, ())?;
    let admission = git_publication::Admit::execute(ctx, ())?;
    let held = [recovery.actions.held, admission.actions.held];
    assert_eq!(held, [[BRANCH], [BRANCH]]);
    Ok(())
}

fn scheduled(ctx: &mut Transaction<'_>) -> Result<()> {
    let next = |ctx: &Transaction<'_>| schedules::next(ctx).map(Option::unwrap);
    let due = |ctx: &mut Transaction<'_>| -> Result<_> {
        let wait = next(ctx)? - ctx.now_ms();
        ctx.wait(wait);
        let Some(push::Work::Schedule(due)) = schedules::due(ctx)? else {
            panic!("expected a scheduled workflow")
        };
        Ok(*due)
    };
    schedules::approved(ctx)?;
    let first = due(ctx)?;
    let retry = due(ctx)?;
    assert_eq!(first.binding, retry.binding);
    let refusal = schedules::Refuse {
        event: first.binding.submission,
        commit: oid('a'),
        reason: skips::Reason::Missing,
    };
    schedules::Refuse::execute(ctx, refusal)?;
    assert_eq!(skips::List::execute(ctx, 1)?.len(), 1);
    assert!(next(ctx)? >= ctx.now_ms() + 240_000);

    let due = due(ctx)?;
    assert_ne!(first.binding, due.binding);
    let event = Event::Schedule {
        cron: Some(due.line.clone()),
    };
    let intent = Intent {
        schedule: Some(due.line),
        short_queue: false,
        short_source: false,
        binding: due.binding.clone(),
        generation: 1,
        head: (BRANCH.into(), oid('a')),
        paths: [PATH.into(), OTHER.into()].into(),
        reference: due.reference,
        path: due.path,
        commit: oid('a'),
        plan: fixture_event(TIMED, event).unwrap(),
        revision: None,
        full_name: NAME.into(),
    };
    let reserved = Reserve::execute(ctx, intent)?;
    assert!(matches!(
        reserved,
        MutationResult::Success(Decision::Reserved(_))
    ));
    assert!(skips::List::execute(ctx, 1)?.is_empty());
    assert!(!schedules::settle(ctx, due.binding.submission, None)?);
    captures::age(ctx, due.binding.submission, 60_000)?;
    assert!(check_due(ctx)?.scheduled);
    assert!(settle(ctx, &due.binding, true)?);
    let entry = submitted(ctx, &due.binding)?;
    assert_eq!(entry.run.trigger(), "schedule");
    assert!(entry.run.enrollment.is_some());
    assert!(entry.check.is_none());
    Ok(())
}

fn request(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<Binding> {
    let binding = Binding {
        repository,
        owner_epoch: 1,
        actor: identity("writer"),
        submission: Uuid::now_v7(),
        fingerprint: "f".repeat(64),
    };
    let intent = Intent {
        schedule: None,
        short_queue: false,
        short_source: false,
        binding: binding.clone(),
        generation: 1,
        head: (BRANCH.into(), oid('a')),
        paths: [PATH.into(), OTHER.into()].into(),
        reference: BRANCH.into(),
        path: PATH.into(),
        commit: oid('a'),
        plan: fixture(MANUAL).unwrap(),
        revision: None,
        full_name: NAME.into(),
    };
    let reserved = Reserve::execute(ctx, intent)?;
    assert!(matches!(
        reserved,
        MutationResult::Success(Decision::Reserved(_))
    ));
    Ok(binding)
}

fn check_due(ctx: &mut Transaction<'_>) -> Result<captures::Unconfirmed> {
    match captures::due(ctx)? {
        Some(push::Work::Capture(pending)) => Ok(*pending),
        _ => panic!("expected an unconfirmed request"),
    }
}

fn settle(ctx: &mut Transaction<'_>, binding: &Binding, published: bool) -> Result<bool> {
    let settle = captures::Settle {
        binding: binding.clone(),
        transaction: published.then(transaction),
    };
    let (MutationResult::Success(settled) | MutationResult::Rejected(settled)) =
        captures::Settle::execute(ctx, settle)?;
    Ok(settled)
}

fn submitted(ctx: &mut Transaction<'_>, binding: &Binding) -> Result<Entry> {
    let saved = ctx.document::<Saved>(&submission_key(binding.submission))?;
    entry(ctx, &saved.unwrap().run)
}

// Announce a push whose planning takes longer than that of a newer one.
fn late(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<Uuid> {
    let event = announce(ctx, repository, oid('a'))?;
    let mut pending = ctx.document::<push::Pending>(&push::key(event))?.unwrap();
    pending.published_ms -= 1000;
    ctx.put_document(&push::key(event), &pending)?;
    Ok(event)
}

fn manual(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<Run> {
    let binding = request(ctx, repository)?;
    assert!(settle(ctx, &binding, true)?);
    Ok(submitted(ctx, &binding)?.run)
}

// The older push and pull request are planned last. The executor never
// approved the manual run. None may stop the newer run or take its check.
fn outranked(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let (first, second) = (late(ctx, repository)?, late(ctx, repository)?);
    let pull = open(ctx)?;
    let opened = delay(ctx, &pull)?;
    let event = publish(ctx, repository, oid('a'), on_push(GROUPED))?;
    let newest = receipt(ctx, event)?.run;
    start(ctx, first, on_push(GROUPED))?;
    admit(ctx, opened, oid('d'), None, on_pull(GROUPED))?;
    let first = receipt(ctx, first)?.run;
    assert_eq!(first.queue_deadline_ms, newest.queue_deadline_ms);
    let others = [first, receipt(ctx, opened)?.run, manual(ctx, repository)?];
    for run in others {
        let ended = entry(ctx, &run)?.superseded_by();
        assert_eq!(ended, Some(newest.key.run));
    }
    let row = entry(ctx, &newest)?;
    assert!(row.stop.is_none() && row.groups.len() == 2);
    let number = check(ctx, &newest)?;
    assert!(native::owned(ctx, &newest, number)?.is_some());

    report(ctx, &newest, &[0])?;
    launch(ctx, &newest, 0)?;
    let unapproved = manual(ctx, repository)?;
    let ended = entry(ctx, &unapproved)?.superseded_by();
    assert_eq!(ended, Some(newest.key.run));
    assert!(entry(ctx, &newest)?.stop.is_none());

    // A cancelled run keeps nobody out. An older push waits for its sandbox.
    let cancel = CancelRun {
        attempt: newest.key.attempt,
        repository,
        owner_epoch: newest.owner_epoch,
        run: newest.key.run,
    };
    CancelRun::execute(ctx, cancel)?;
    start(ctx, second, on_push(GROUPED))?;
    let second = receipt(ctx, second)?.run;
    let row = entry(ctx, &second)?;
    assert_eq!(row.superseded_by(), None);
    assert_eq!(row.behind(None), Some(newest.key.run));
    Ok(())
}

// The second manual run claims the group of its job once the first one is
// gone. The executor approved neither, so a push keeps its place in that group.
fn promoted(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let push = |ctx: &mut Transaction<'_>, digit| {
        let event = publish(ctx, repository, oid(digit), on_push(SERIAL))?;
        let run = receipt(ctx, event)?.run;
        report(ctx, &run, &[0])?;
        Ok::<_, Error>(run)
    };
    let running = push(ctx, 'a')?;
    launch(ctx, &running, 0)?;
    let waiting = push(ctx, 'b')?;
    let first = manual(ctx, repository)?;
    let second = manual(ctx, repository)?;
    for run in [&first, &second] {
        report(ctx, run, &[0])?;
    }
    assert_eq!(entry(ctx, &second)?.behind(None), Some(first.key.run));
    Finish::execute(ctx, (first, "cancelled".into()))?;
    let row = entry(ctx, &second)?;
    assert!(row.behind(None).is_none() && row.unclaimed.is_empty());
    assert!(row.groups.len() == 1 && row.update.is_some());
    let row = entry(ctx, &waiting)?;
    assert_eq!(row.behind(Some(0)), Some(running.key.run));
    assert!(row.update.is_none());
    Ok(())
}

// Its group would let either run cancel the other. Only the request time
// shows that the recovered one is older.
fn recovered(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    let older = request(ctx, repository)?;
    captures::age(ctx, older.submission, 600_000)?;
    assert!(!check_due(ctx)?.expired);
    let newer = request(ctx, repository)?;
    let proof = Admit {
        binding: newer.clone(),
        commit: oid('a'),
        transaction: transaction(),
    };
    Admit::execute(ctx, proof)?;
    assert!(settle(ctx, &older, true)?);
    let newer = submitted(ctx, &newer)?;
    let older = submitted(ctx, &older)?;
    assert_eq!(older.superseded_by(), Some(newer.run.key.run));
    assert!(newer.stop.is_none() && newer.groups.len() == 2);
    let requested = ctx.now_ms() - 600_000;
    assert_eq!(older.run.queued_ms, requested);
    assert_eq!(older.run.queue_deadline_ms, requested + QUEUE_MS);

    let expired = request(ctx, repository)?;
    captures::age(ctx, expired.submission, QUEUE_MS)?;
    assert!(check_due(ctx)?.expired);
    assert!(settle(ctx, &expired, true)?);
    let expired = submitted(ctx, &expired)?;
    assert!(expired.stop.is_none() && expired.groups.is_empty());
    assert_eq!(expired.run.queue_deadline_ms, ctx.now_ms());
    Ok(())
}

fn decision(
    ctx: &Transaction<'_>,
    push: Option<push::Push>,
    kept: Option<(&str, &lines::Root)>,
) -> Result<git_publication::Decision> {
    use crab_coordination::write_coordinator::CoordinatedCapsulePublication;
    use git_publication::{Decision, Update};

    let kept = kept.map(|(reference, root)| (reference.into(), root.clone()));
    Ok(Decision {
        attempt: Uuid::now_v7(),
        epoch: ctx.owner_epoch()?,
        placement: 1,
        update: Update::Capsule(CoordinatedCapsulePublication {
            base_root_digest: "0".repeat(64),
            transaction_id: transaction(),
            activation_id: "1".repeat(64),
            run_hash: "2".repeat(64),
            run_size: 1,
        }),
        materialized: false,
        policy: None,
        push: push.map(Box::new),
        kept: kept.into_iter().collect(),
        billing_owner: None,
        billing_acknowledged_at_ms: None,
        billing_sequence: None,
        billing_activation: None,
    })
}

fn decide(
    ctx: &mut Transaction<'_>,
    push: Option<push::Push>,
    kept: Option<(&str, &lines::Root)>,
) -> Result<Uuid> {
    let decision = decision(ctx, push, kept)?;
    observe(ctx, decision, None)
}

fn observe(
    ctx: &mut Transaction<'_>,
    decision: git_publication::Decision,
    continuity: Option<publication::Continuity>,
) -> Result<Uuid> {
    use git_publication::{Decide, Observed};

    let attempt = decision.attempt;
    let observed = Observed {
        tag_edits: vec![],
        tags: vec![],
        pulls: None,
        continuity,
    };
    let decided = Decide::execute(ctx, (None, decision, observed))?;
    assert!(matches!(decided, MutationResult::Success(true)));
    Ok(attempt)
}

// The registry knows the workflow files of one commit. A publication that keeps
// them says so, and its completion then needs no look at the new commit.
fn continued(ctx: &mut Transaction<'_>, repository: Uuid, workflow: Uuid) -> Result<()> {
    use publication::{Continuity, Tracking};

    let kept = |epoch, reference: &str, before, after| Continuity {
        epoch,
        reference: reference.into(),
        before: oid(before),
        after: oid(after),
    };
    let head = |ctx: &Transaction<'_>| {
        let registry = state(ctx)?.unwrap().registry.unwrap();
        assert_eq!(registry.workflows[PATH], workflow);
        Ok::<_, Error>(registry.head.unwrap())
    };
    let publish = |ctx: &mut Transaction<'_>, continuity| {
        let decision = decision(ctx, None, None)?;
        let attempt = observe(ctx, decision, Some(continuity))?;
        let look = Tracking::execute(ctx, (attempt, 1))?;
        complete_publication(ctx, attempt)?;
        Ok::<_, Error>((look, head(ctx)?))
    };
    let main = |commit| (BRANCH.to_owned(), oid(commit));
    for (before, after) in [('a', 'a'), ('a', 'b')] {
        let known = kept(1, BRANCH, before, after);
        assert_eq!(publish(ctx, known)?, (None, main(after)));
    }
    // Another writer moved the branch, or the statement is about another branch
    // or from another owner.
    for unknown in [
        kept(1, BRANCH, 'c', 'c'),
        kept(1, BRANCH, 'a', 'c'),
        kept(1, TOPIC, 'b', 'b'),
        kept(2, BRANCH, 'b', 'b'),
    ] {
        assert_eq!(publish(ctx, unknown)?, (Some(main('b')), main('b')));
    }

    // The event gets the workflows of its own commit.
    let push = updated(ctx, repository, oid('c'));
    let event = push.binding.submission;
    let decision = decision(ctx, Some(push), None)?;
    let attempt = observe(ctx, decision, Some(kept(1, BRANCH, 'b', 'c')))?;
    complete_publication(ctx, attempt)?;
    assert_eq!(head(ctx)?, main('c'));
    let pending: push::Pending = ctx.document(&push::key(event))?.unwrap();
    assert_eq!(pending.workflows, [(PATH.into(), workflow)].into());

    // A manual run can look at the branch before the completion does.
    let decision = self::decision(ctx, None, None)?;
    let attempt = observe(ctx, decision, Some(kept(1, BRANCH, 'c', 'd')))?;
    let mut ledger = state(ctx)?.unwrap();
    ledger.registry.as_mut().unwrap().head = Some(main('e'));
    ctx.put_document(STATE, &ledger)?;
    assert_eq!(Tracking::execute(ctx, (attempt, 1))?, Some(main('e')));
    complete_publication(ctx, attempt)?;
    assert_eq!(head(ctx)?, main('e'));
    Ok(())
}

// One decision moves the trusted branch and the head of an open pull request.
// Both events must follow the transaction of their own branch. The new head only
// knows the old base, so whichever event comes last has to test both new tips.
fn shared(ctx: &mut Transaction<'_>, repository: Uuid, workflow: Uuid) -> Result<()> {
    use crab_metadata::capsule_protocol::{CapsuleRefEdit, CapsuleTransaction};
    use git_publication::{Completion, DecideBatch, Finish, Member, Observed, Update};
    use publication::Continuity;

    let pull = open(ctx)?;
    let mut tips = ['a', 'b'];
    // The publisher completes a group in one command, a later owner in two.
    for (recovered, next) in [(false, ['c', 'd']), (true, ['e', 'f'])] {
        let [base, head] = tips.map(oid);
        let [new_base, new_head] = next.map(oid);
        let mut push = updated(ctx, repository, new_base.clone());
        push.refusable = false;
        let event = push.binding.submission;
        let mut moved = [
            (BRANCH, &base, &new_base, Some(push)),
            (TOPIC, &head, &new_head, None),
        ];
        if recovered {
            moved.reverse();
        }
        let mut transactions = BTreeMap::new();
        let mut attempts = Vec::new();
        let mut group = Vec::new();
        for (reference, old, new, push) in moved {
            let edit = CapsuleRefEdit::new(reference, Some(old.clone()), Some(new.clone()), None);
            let plan = blake3::hash(Uuid::now_v7().as_bytes()).to_string();
            let root = "0".repeat(64);
            let transaction = CapsuleTransaction::for_plan_attempt(&root, &plan, vec![edit]);
            let transaction = transaction.unwrap();
            let mut decision = decision(ctx, push, None)?;
            let Update::Capsule(capsule) = &mut decision.update else {
                panic!("expected a capsule");
            };
            capsule.transaction_id = transaction.id().unwrap();
            transactions.insert(reference, capsule.transaction_id.clone());
            attempts.push(decision.attempt);
            let trusted = reference == BRANCH;
            let after = if trusted { new.clone() } else { base.clone() };
            let heads = (!trusted).then(|| (reference.into(), new.clone()));
            group.push(Member {
                hints: Default::default(),
                transaction,
                decision,
                observed: Observed {
                    tag_edits: vec![],
                    tags: vec![],
                    pulls: Some(refresh::Changes {
                        reference: BRANCH.into(),
                        base: after.clone(),
                        heads: heads.into_iter().collect(),
                    }),
                    continuity: Some(Continuity {
                        epoch: 1,
                        reference: BRANCH.into(),
                        before: base.clone(),
                        after,
                    }),
                },
            });
        }
        let decided = DecideBatch::execute(ctx, (None, group))?;
        assert!(matches!(decided, MutationResult::Success(true)));
        assert!(publication::Tracking::execute(ctx, (attempts[0], 1))?.is_none());
        let retired = git_publication::Admit::execute(ctx, ())?.cleanup;
        let completions = if recovered {
            vec![
                Completion::GroupMaterialized(attempts.clone()),
                Completion::GroupPinsRetired(attempts.clone()),
                // A lost reply repeats the command.
                Completion::GroupPinsRetired(attempts),
            ]
        } else {
            vec![Completion::Published {
                attempts,
                retired: retired.map(|cleanup| cleanup.attempt),
            }]
        };
        for completion in completions {
            Finish::execute(ctx, completion)?;
        }
        assert!(git_publication::Get::execute(ctx, ())?.is_none());
        let registry = state(ctx)?.unwrap().registry.unwrap();
        assert_eq!(registry.head, Some((BRANCH.into(), new_base.clone())));
        let pushed: push::Pending = ctx.document(&push::key(event))?.unwrap();
        assert_eq!(pushed.transaction, transactions[BRANCH]);
        assert_eq!(pushed.workflows, [(PATH.into(), workflow)].into());
        let synchronized = pending(ctx, &pull)?.origin;
        assert_eq!(synchronized.transaction, transactions.remove(TOPIC));
        assert_eq!(waiting(ctx, &pull)?, (base, new_head.clone()));
        if recovered {
            let page = page(ctx)?;
            assert_eq!(page.sweep.transaction, transactions.remove(BRANCH));
            advance(ctx, page, next[1])?;
        } else {
            assert!(refresh::due(ctx)?.is_none());
            let covering = latest(ctx, &pull)?;
            absent(ctx, covering, None, Some(next.into()))?;
        }
        assert_eq!(waiting(ctx, &pull)?, (new_base, new_head));
        tips = next;
    }
    Ok(())
}

// Each check waits as long as the request has. An accepted decision can still
// publish a capture that has no receipt, so the request keeps its place.
fn released(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<()> {
    use git_publication::{Completion, Finish};

    let binding = request(ctx, repository)?;
    let id = binding.submission;
    let now = ctx.now_ms();
    assert_eq!(captures::next(ctx)?, Some((now + 60_000, id)));
    assert!(captures::due(ctx)?.is_none());
    for (age, wait) in [(600_000, 600_000), (QUEUE_MS, 3_600_000)] {
        captures::age(ctx, id, age)?;
        check_due(ctx)?;
        assert_eq!(captures::next(ctx)?, Some((now + wait, id)));
    }
    let attempt = decide(ctx, None, None)?;
    assert!(!settle(ctx, &binding, false)?);
    assert_eq!(state(ctx)?.unwrap().queued, 1);
    for completion in [
        Completion::Materialized(attempt),
        Completion::PinsRetired(attempt),
    ] {
        Finish::execute(ctx, completion)?;
    }
    // A lost reply repeats the command.
    for _ in 0..2 {
        assert!(settle(ctx, &binding, false)?);
        assert_eq!(state(ctx)?.unwrap().queued, 0);
        assert_eq!(captures::next(ctx)?, None);
    }
    assert!(Submission::execute(ctx, binding)?.is_none());
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(in crate::cells::repository) enum Case {
    Reruns,
    Edits,
    Moves,
    Openings,
    Merges,
    Refusals,
    Groups,
    Scoped,
    Skipped,
    Legs,
    Overdue,
    LongCancel,
    LongExpiry,
    Unstarted,
    Capacity,
    Outranked,
    Promoted,
    Recovered,
    Released,
    Transferred,
    Deleted,
    Unregistered,
    Approved,
    Scheduled,
    Renewed,
    Overflow,
    Unapproved,
    Several,
    Rewritten,
    Abandoned,
    Undecided,
    Continued,
    Shared,
    AgentSession,
}

impl Case {
    fn source(&self) -> &'static str {
        match self {
            Self::Groups | Self::Outranked => GROUPED,
            Self::Scoped => SCOPED,
            Self::LongCancel | Self::LongExpiry => LONG,
            Self::Skipped => CONDITIONAL,
            Self::Legs | Self::Overdue | Self::Promoted => SERIAL,
            _ => PLAIN,
        }
    }
}

pub(in crate::cells::repository) struct Exercise;

impl Mutation for Exercise {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_524;
    type Input = (Uuid, Case);
    type Output = ();

    fn execute(
        ctx: &mut Transaction<'_>,
        (repository, case): Self::Input,
    ) -> Result<MutationResult<()>> {
        let workflow = Uuid::now_v7();
        let mut ledger = state(ctx)?.unwrap();
        ledger.registry = Some(Registry {
            epoch: 1,
            generation: 1,
            head: Some((BRANCH.into(), oid('a'))),
            workflows: [(PATH.into(), workflow), (OTHER.into(), Uuid::now_v7())].into(),
        });
        ctx.put_document(STATE, &ledger)?;
        match case {
            Case::Reruns => {
                pushes(ctx, repository)?;
                pulls(ctx, workflow)?;
                assert_eq!(state(ctx)?.unwrap().queued, 0);
            }
            Case::Edits => edits(ctx)?,
            Case::Moves => moves(ctx)?,
            Case::Openings => openings(ctx)?,
            Case::Merges => merges(ctx)?,
            Case::Refusals => refusals(ctx, workflow)?,
            Case::Groups => groups(ctx, repository)?,
            Case::Scoped => scoped(ctx, repository)?,
            Case::Skipped => skipped(ctx, repository, workflow)?,
            Case::Legs => legs(ctx, repository)?,
            Case::Overdue => overdue(ctx, repository)?,
            Case::LongCancel => long_job(ctx, repository, true)?,
            Case::LongExpiry => long_job(ctx, repository, false)?,
            Case::Unstarted => unstarted(ctx, repository)?,
            Case::Capacity => capacity(ctx, repository)?,
            Case::Outranked => outranked(ctx, repository)?,
            Case::Promoted => promoted(ctx, repository)?,
            Case::Recovered => recovered(ctx, repository)?,
            Case::Released => released(ctx, repository)?,
            Case::Transferred => transferred(ctx, repository)?,
            Case::Deleted => deleted(ctx, repository)?,
            Case::Unregistered => unregistered(ctx, repository)?,
            Case::Approved => approved(ctx)?,
            Case::Scheduled => scheduled(ctx)?,
            Case::Renewed => renewed(ctx)?,
            Case::Overflow => overflow(ctx, repository)?,
            Case::Unapproved => unapproved(ctx, repository)?,
            Case::Several => several(ctx, repository, workflow)?,
            Case::Rewritten => rewritten(ctx, repository)?,
            Case::Abandoned => abandoned(ctx, repository)?,
            Case::Undecided => undecided(ctx, repository)?,
            Case::Continued => continued(ctx, repository, workflow)?,
            Case::Shared => shared(ctx, repository, workflow)?,
            Case::AgentSession => {
                let at = ctx.now_ms() + 15_000;
                let action = wake(workflow, at);
                ctx.put_document(&action, &(at, workflow))?;
                super::super::agents::exercise(ctx, repository, &action)?;
            }
        }
        // Discard the runs before their alarm can deliver them.
        Ok(MutationResult::Rejected(()))
    }
}

/// Lets an HTTP test meet a full queue without a hundred real events. `None`
/// leaves a repository that no operator has prepared.
pub(crate) struct SetQueue;

impl Mutation for SetQueue {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_526;
    type Input = Option<usize>;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, queued: Self::Input) -> Result<MutationResult<()>> {
        match queued {
            Some(queued) => fill(ctx, queued)?,
            None => assert!(ctx.delete_document(STATE)?),
        }
        Ok(MutationResult::Success(()))
    }
}

/// Stands for an event of a branch that an earlier approval trusted.
pub(crate) struct Rely;

impl Mutation for Rely {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_515;
    type Input = String;
    type Output = Uuid;

    fn execute(ctx: &mut Transaction<'_>, branch: String) -> Result<MutationResult<Uuid>> {
        Ok(MutationResult::Success(lines::enter(ctx, &branch)?))
    }
}

/// Ends the event that `Rely` stands for.
pub(crate) struct Settle;

impl Mutation for Settle {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_511;
    type Input = Uuid;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, line: Uuid) -> Result<MutationResult<()>> {
        Ok(MutationResult::Success(lines::leave(ctx, line)?))
    }
}

async fn exercise(case: Case) {
    let local = tempfile::tempdir().unwrap();
    let repository = Uuid::now_v7();
    let digest = |plan: Plan| plan.digest().unwrap();
    let source = case.source();
    let updates = !matches!(case, Case::Openings);
    let lifetime = if matches!(case, Case::LongCancel | Case::LongExpiry) {
        180 * 60_000
    } else {
        120_000
    };
    let paths = match case {
        Case::Several => vec![PATH, OTHER],
        _ => vec![PATH],
    };
    // Two slots prove that a run waits for its group and not for capacity.
    let policies = paths.into_iter().map(|path| {
        if matches!(case, Case::Scheduled) {
            let plan = fixture_event(TIMED, Event::Schedule { cron: None }).unwrap();
            return json!({
                "repository":repository,"owner_epoch":1,"plan_digest":plan.digest().unwrap(),"slots":2,
                "trusted_branch":{"reference":BRANCH,"path":path,"schedule":plan.times},
                "image":format!("sha256:{}","5".repeat(64)),
                "fence_image":format!("sha256:{}","6".repeat(64)),
                "expires_ms":unix_now_ms().unwrap()+900_000
            });
        }
        json!({
            "repository":repository,"owner_epoch":1,"plan_digest":digest(on_pull(source)),"slots":2,
            "trusted_branch":{"reference":BRANCH,"path":path,"on_push":true,"on_pull_request":true,
                "include_updates":updates,"push_plan_digest":digest(on_push(source)),
                "merge_group_plan_digest":updates.then(|| digest(on_group(source)))},
            "image":format!("sha256:{}","5".repeat(64)),
            "fence_image":format!("sha256:{}","6".repeat(64)),
            "expires_ms":unix_now_ms().unwrap()+lifetime
        })
    });
    let mut options = crate::tests::actions::signed(
        local.path(),
        &SigningKey::from_bytes(&[11; 32]),
        &SigningKey::from_bytes(&[13; 32]),
        policies,
    );
    options.slots = 2;
    let host = application::RepositoryHost {
        sql_work: tokio::sync::mpsc::channel(1).0,
        agent_host: None,
        publications: Default::default(),
        executor: Some(Arc::new(Enrollment::load(&options).await.unwrap())),
        local: application::LocalOwner::new(application::OwnerNode {
            name: "runner".into(),
            advertise: "localhost".into(),
            generation: "1".into(),
        }),
        source_work: tokio::sync::mpsc::channel(1).0,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cells = runtime::test_node_with_application(
        local.path(),
        listener.local_addr().unwrap(),
        application::compiled(Some(Arc::new(host))).unwrap(),
    )
    .await;
    cells.client.initialize(repository).await.unwrap();
    let request = crate::app::mutation_identity().unwrap();
    let result = cells
        .client
        .command::<Exercise>(repository, request, (repository, case))
        .await;
    let stopped = cells
        .node
        .shutdown(cellule::sdk::ShutdownMode::Preserve)
        .await;
    runtime::finish_shutdown(stopped.unwrap()).unwrap();
    result.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_reruns_require_and_keep_the_current_result() {
    exercise(Case::Reruns).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_a_pull_request_does_not_drop_its_next_run() {
    exercise(Case::Edits).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pull_request_keeps_its_next_run_when_its_branches_move() {
    exercise(Case::Moves).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pull_request_keeps_its_next_run_when_a_merge_is_abandoned() {
    exercise(Case::Merges).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_for_openings_does_not_test_later_commits() {
    exercise(Case::Openings).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_event_explains_the_merge_gate_until_a_newer_one() {
    exercise(Case::Refusals).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_run_waits_for_its_group_unless_it_may_cancel() {
    exercise(Case::Groups).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_commit_replaces_only_the_run_of_its_pull_request() {
    exercise(Case::Scoped).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_without_work_takes_no_group_and_cannot_satisfy_a_merge_rule() {
    exercise(Case::Skipped).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_has_started_outlives_its_queue_deadline() {
    exercise(Case::Overdue).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn long_job_cancellation_fences_heartbeats_until_retirement() {
    exercise(Case::LongCancel).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn long_job_lost_lease_does_not_release_the_sandbox() {
    exercise(Case::LongExpiry).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_without_a_sandbox_can_only_fail_and_keeps_its_slot() {
    exercise(Case::Unstarted).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn job_slots_go_only_to_work_that_the_approval_can_start() {
    exercise(Case::Capacity).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_planned_late_or_without_approval_does_not_replace_newer_work() {
    exercise(Case::Outranked).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_promoted_run_without_approval_does_not_replace_waiting_jobs() {
    exercise(Case::Promoted).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recovered_request_keeps_its_time_and_yields_to_newer_runs() {
    exercise(Case::Recovered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unpublished_request_leaves_the_queue_once_git_has_settled() {
    exercise(Case::Released).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_fences_the_runs_and_approval_of_the_former_owner() {
    exercise(Case::Transferred).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_pauses_git_work_until_the_repository_has_an_owner() {
    exercise(Case::Deleted).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_ends_a_refresh_that_no_registry_can_pause() {
    exercise(Case::Unregistered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_event_resumes_a_cell_that_missed_its_restore() {
    exercise(Case::Approved).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn open_pull_requests_are_tested_once_under_a_new_approval() {
    exercise(Case::Renewed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_loses_only_its_run_when_the_queue_is_full() {
    exercise(Case::Overflow).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_loses_only_its_run_without_an_approval() {
    exercise(Case::Unapproved).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_event_runs_each_approved_workflow_with_its_own_verdict() {
    exercise(Case::Several).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn events_of_a_rewritten_branch_share_one_root_until_the_last_one_ends() {
    exercise(Case::Rewritten).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_root_goes_once_no_event_of_its_branch_is_left() {
    exercise(Case::Abandoned).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undecided_push_event_already_holds_its_branch() {
    exercise(Case::Undecided).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_publication_that_keeps_the_workflows_needs_no_look_at_its_commit() {
    exercise(Case::Continued).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_session_retry_preserves_action_sql_and_transfer_deadlines() {
    exercise(Case::AgentSession).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_decision_hands_over_the_event_of_each_branch() {
    exercise(Case::Shared).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_serialized_leg_starts_after_the_previous_sandbox_is_gone() {
    exercise(Case::Legs).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn schedule_retries_once_per_event_and_recovers_without_a_check() {
    exercise(Case::Scheduled).await;
}
