#![expect(clippy::unwrap_used, reason = "test assertions")]
use std::{
    fmt,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::Duration,
};

use crab_metadata::{
    capsule_protocol::{
        CapsuleGitPack, CapsuleRefEdit, CapsuleRefState, CapsuleSection, CapsuleSectionKind,
        CapsuleVisibilityDelta, RefHeadSnapshot as OriginHeads, capture_ref_head_snapshot,
        load_capsule_run_control,
    },
    git_visibility::GitVisibilityEdit,
};
use crab_storage::{PendingObjects, StorageOperation};
use futures_util::{FutureExt, stream::BoxStream};
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};
use tokio::sync::Barrier;

use super::{order::RUN_PUBLICATIONS, *};
use crate::capsule_protocol::{initialize, open_root, publish, tests::capsule};

/// How one write goes wrong.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// The process ends before it.
    Crash,
    /// Storage refuses it, while other writes go on.
    Refusal,
}

/// Storage that records its requests.
#[derive(Debug, Default)]
struct Requests {
    storage: InMemory,
    finished: Mutex<Vec<StorageOperation>>,
    /// What happens after this many more writes.
    fault: Mutex<Option<(usize, Fault)>>,
    /// Writes that have to be under way at the same time before any of them ends.
    together: Mutex<Option<Arc<Barrier>>>,
    /// How long every write takes.
    delay: Mutex<Duration>,
    /// Writes that are under way now, and how many were at most.
    under_way: Mutex<[usize; 2]>,
}

impl Requests {
    fn take(&self) -> Vec<StorageOperation> {
        std::mem::take(&mut *self.finished.lock().unwrap())
    }

    fn puts(&self) -> usize {
        let puts = self.take().into_iter();
        puts.filter(|operation| *operation == StorageOperation::Put)
            .count()
    }

    fn next_fault(&self) -> Option<Fault> {
        let mut fault = self.fault.lock().unwrap();
        if let Some((writes, _)) = fault.as_mut().filter(|(writes, _)| *writes > 0) {
            *writes -= 1;
            return None;
        }
        fault.take().map(|(_, fault)| fault)
    }
}

impl fmt::Display for Requests {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Requests")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Requests {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        match self.next_fault() {
            Some(Fault::Crash) => panic!("the process ends before this write"),
            Some(Fault::Refusal) => {
                return Err(object_store::Error::PermissionDenied {
                    path: location.to_string(),
                    source: "refused once".into(),
                });
            }
            None => {}
        }
        let together = self.together.lock().unwrap().clone();
        if let Some(writes) = together {
            writes.wait().await;
        }
        {
            let [now, most] = &mut *self.under_way.lock().unwrap();
            *now += 1;
            *most = (*most).max(*now);
        }
        let delay = *self.delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        self.under_way.lock().unwrap()[0] -= 1;
        self.finished.lock().unwrap().push(StorageOperation::Put);
        self.storage.put_opts(location, payload, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.finished.lock().unwrap().push(StorageOperation::Get);
        self.storage.get_opts(location, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.storage.put_multipart_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.storage.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.storage.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.storage.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.storage.copy_opts(from, to, options).await
    }
}

/// One push to accept.
#[derive(Default)]
struct Push<'a> {
    /// New tips. [`GONE`] deletes the ref.
    refs: &'a [(&'a str, u64)],
    /// Refs whose evidence builds on the current tip of another one.
    lenders: &'a [(&'a str, &'a str)],
    /// Objects of its pack, and others that its refs show. Without them the pack has an
    /// index that nobody can read.
    objects: Option<(&'a [u64], &'a [u64])>,
    /// An object that the pack lacks and that a delta in it builds on.
    base: Option<u64>,
    /// Too large for the log, so the origin has the leaf before the push commits.
    is_stored: bool,
}

const GONE: u64 = 0;

/// A log owner's view: one origin capture and every entry the origin may lack.
struct Owner {
    origin: StoreLayout<Store>,
    layout: StoreLayout<Store>,
    pending: PendingObjects,
    root: RootSnapshot,
    base: OriginHeads,
    accepted: Vec<(AcceptedPublication, Option<CapsuleRun>)>,
    installed: InstalledHeads,
    requests: Arc<Requests>,
}

impl Owner {
    async fn new() -> Self {
        let storage = Arc::new(InMemory::new());
        let origin = StoreLayout::new(Store::new(storage.clone()), "repositories/test".to_owned());
        initialize(&origin, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        Self::open(storage.fork(), PendingObjects::default()).await
    }

    async fn open(storage: InMemory, pending: PendingObjects) -> Self {
        let requests = Arc::new(Requests {
            storage,
            ..Requests::default()
        });
        let store = Store::new(requests.clone());
        let origin = StoreLayout::new(store.clone(), "repositories/test".to_owned());
        let store = store.with_pending_objects(pending.clone());
        let layout = StoreLayout::new(store, "repositories/test".to_owned());
        let root = open_root(&layout).await.unwrap();
        let base = capture_ref_head_snapshot(&layout, root.record().root())
            .await
            .unwrap();
        Self {
            origin,
            layout,
            pending,
            root,
            base,
            accepted: Vec::new(),
            installed: InstalledHeads::default(),
            requests,
        }
    }

    /// The same owner with its own copy of an origin that lacks each accepted push.
    async fn copy(&self) -> Self {
        let storage = self.requests.storage.fork();
        let mut copy = Self::open(storage, self.pending.clone()).await;
        copy.accepted = self.accepted.clone();
        copy
    }

    async fn shown(&self) -> OriginHeads {
        let root = self.root.record().root();
        let accepted = self.accepted.iter().map(|(accepted, _)| accepted);
        self.base
            .with_accepted(root, accepted)
            .unwrap()
            .resolve_history(&self.layout, root)
            .await
            .unwrap()
    }

    fn moves(&self, shown: &OriginHeads, refs: &[(&str, u64)]) -> CapsuleTransaction {
        let shown = states(shown);
        let edits = refs.iter().map(|(name, new)| {
            let old = shown.get(*name).and_then(CapsuleRefState::oid);
            let new = (*new != GONE).then(|| oid(*new));
            CapsuleRefEdit::new(*name, old.map(str::to_owned), new, None)
        });
        // A ref can take the same step twice, which are two publications.
        let plan = blake3::hash(&self.accepted.len().to_le_bytes()).to_hex();
        let base = self.root.record().digest();
        CapsuleTransaction::for_plan(base, plan.as_str(), edits.collect()).unwrap()
    }

    /// Accept one push exactly as the server does: prepare, log, then answer reads.
    async fn accept(&mut self, refs: &[(&str, u64)]) {
        self.accept_push(Push {
            refs,
            ..Push::default()
        })
        .await;
    }

    async fn accept_push(&mut self, push: Push<'_>) {
        let lenders = push.lenders.iter();
        let lenders = lenders.map(|(name, lender)| ((*name).to_owned(), (*lender).to_owned()));
        let lenders = lenders.collect();
        let shown = self.shown().await;
        let transaction = self.moves(&shown, push.refs);
        let current = shown
            .heads()
            .iter()
            .map(|head| (head.ref_name().to_owned(), CapsuleRefHead::clone(head)))
            .collect();
        let content = match push.objects {
            Some((packed, reused)) => content(&transaction, packed, reused, push.base),
            None => capsule(&transaction),
        };
        let mut logged = prepare_logged(
            &self.layout,
            &self.root,
            &transaction,
            content.clone(),
            &current,
            &lenders,
        )
        .await
        .unwrap();
        if let Some((packed, _)) = push.objects {
            // The pack is not a real one, so state here what its index would list.
            let packed = packed.iter().map(|object| object_id(*object));
            let packed = packed.collect::<Vec<_>>();
            let members = vec![packed; content.git_packs().len()];
            let run = CapsuleRun::leaf_with_member_oids(content, members).unwrap();
            logged.accepted.leaf = run_pointer(&run).unwrap();
            logged.leaf = run;
        }
        let path = self.layout.capsule_path(logged.accepted.leaf.hash());
        let body = logged.leaf.bytes().clone();
        if push.is_stored {
            let store = self.origin.store();
            store.put_direct_capsule(&path, body).await.unwrap();
            self.accepted.push((logged.accepted, None));
        } else {
            self.pending.insert(&path, body).await.unwrap();
            self.accepted.push((logged.accepted, Some(logged.leaf)));
        }
    }

    async fn install(&mut self) -> Result<()> {
        let root = self.root.record().root();
        let entries = self.accepted.iter();
        let entries = entries.map(|(accepted, leaf)| LogEntry {
            accepted,
            leaf: leaf.as_ref(),
        });
        let entries = entries.collect::<Vec<_>>();
        let writes = OriginWrites::default();
        install_logged(&self.origin, root, &entries, &mut self.installed, &writes).await
    }

    /// Install the log while one write goes wrong. Returns whether it ended before that.
    async fn install_until(&mut self, writes: usize, fault: Fault) -> bool {
        *self.requests.fault.lock().unwrap() = Some((writes, fault));
        let installed = AssertUnwindSafe(self.install()).catch_unwind().await;
        let is_whole = self.requests.fault.lock().unwrap().take().is_some();
        assert_eq!(installed.is_ok_and(|result| result.is_ok()), is_whole);
        is_whole
    }

    /// Install the whole log as an owner that knows nothing about the origin.
    async fn recover(&mut self) -> Result<()> {
        self.installed = InstalledHeads::default();
        self.install().await
    }

    /// Install the whole log and forget it, as an owner does while it keeps its heads.
    async fn settle(&mut self) {
        self.install().await.unwrap();
        self.base = self.origin_heads().await;
        self.accepted.clear();
    }

    async fn origin_heads(&self) -> OriginHeads {
        capture_ref_head_snapshot(&self.origin, self.root.record().root())
            .await
            .unwrap()
    }

    /// Publications in each run that the origin shows for a ref, after reading them all.
    async fn origin_runs(&self, name: &str) -> Vec<usize> {
        let heads = self.origin_heads().await;
        self.read_runs(&heads, name).await.unwrap()
    }

    async fn read_runs(&self, heads: &OriginHeads, name: &str) -> Result<Vec<usize>> {
        let mut sizes = Vec::new();
        for run in states(heads)[name].frontier() {
            let (_, controls) = load_capsule_run_control(&self.origin, run).await?;
            let held = controls.iter().map(|control| control.transaction_id());
            assert!(held.eq(run.transaction_ids()));
            sizes.push(controls.len());
        }
        Ok(sizes)
    }
}

fn oid(sequence: u64) -> String {
    format!("{sequence:040x}")
}

fn object_id(sequence: u64) -> [u8; 20] {
    let oid = gix_hash::ObjectId::from_hex(oid(sequence).as_bytes()).unwrap();
    oid.as_bytes().try_into().unwrap()
}

/// A capsule that packs some objects, and whose refs also show others.
fn content(
    transaction: &CapsuleTransaction,
    packed: &[u64],
    reused: &[u64],
    base: Option<u64>,
) -> Capsule {
    let pack = (!packed.is_empty()).then(|| {
        let part = Bytes::from_static;
        let count = packed.len() as u64;
        CapsuleGitPack::new_with_external_delta_bases(
            part(b"PACK"),
            part(b"index"),
            part(b"reverse"),
            part(b"locator"),
            "4".repeat(40),
            count,
            base.map(oid).into_iter().collect(),
        )
        .unwrap()
    });
    let evidence = transaction.edits().iter().filter_map(|edit| {
        let tip = edit.new_oid()?.to_owned();
        let shown = packed.iter().chain(reused).map(|object| oid(*object));
        let shown = shown.chain([tip.clone()]).collect();
        let old = edit.expected_old().map(str::to_owned);
        let evidence = GitVisibilityEdit::from_replacement_objects(old, tip, shown);
        Some((edit.ref_name().to_owned(), evidence))
    });
    let evidence = evidence.collect::<BTreeMap<_, _>>();
    let evidence = (!evidence.is_empty()).then(|| {
        let evidence = CapsuleVisibilityDelta::new(evidence).unwrap();
        let kind = CapsuleSectionKind::VisibilityDelta;
        CapsuleSection::new(kind, evidence.encode().unwrap())
    });
    let (packs, evidence) = (pack.into_iter(), evidence.into_iter());
    Capsule::build(transaction, packs.collect(), evidence.collect()).unwrap()
}

fn states(heads: &OriginHeads) -> BTreeMap<String, CapsuleRefState> {
    let visible = heads.heads().iter().map(|head| {
        let state = head.visible(heads.active()).clone();
        (head.ref_name().to_owned(), state)
    });
    visible.collect()
}

/// What a reader sees for each ref, however runs hold it: the tip and every transaction.
fn histories(heads: &OriginHeads) -> BTreeMap<String, (Option<String>, Vec<String>)> {
    let states = states(heads).into_iter();
    states
        .map(|(name, state)| {
            let runs = state.frontier().iter();
            let transactions = runs.flat_map(CapsulePointer::transaction_ids).cloned();
            let transactions = transactions.collect::<Vec<_>>();
            assert_eq!(
                state.transaction_id(),
                transactions.last().map(String::as_str)
            );
            (name, (state.oid().map(str::to_owned), transactions))
        })
        .collect()
}

fn tips(heads: &OriginHeads) -> BTreeMap<String, String> {
    let states = states(heads).into_iter();
    states
        .filter_map(|(name, state)| Some((name, state.oid()?.to_owned())))
        .collect()
}

fn refs(refs: &[(&str, u64)]) -> BTreeMap<String, String> {
    let refs = refs.iter();
    refs.map(|(name, tip)| ((*name).to_owned(), oid(*tip)))
        .collect()
}

const MAIN: &str = "refs/heads/main";
const OTHER: &str = "refs/heads/other";
const TAG: &str = "refs/tags/one";

#[tokio::test]
async fn accepting_a_push_makes_no_origin_request() {
    let mut owner = Owner::new().await;
    owner.requests.take();
    for sequence in 1..=8 {
        owner.accept(&[(MAIN, sequence)]).await;
    }
    assert_eq!(owner.requests.take(), Vec::<StorageOperation>::new());
}

#[tokio::test]
async fn accepted_heads_equal_the_origin_after_installation() {
    let mut owner = Owner::new().await;
    for sequence in 1..=8 {
        owner.accept(&[(MAIN, sequence)]).await;
        if sequence % 2 == 0 {
            owner.accept(&[(OTHER, 100 + sequence)]).await;
        }
        if sequence % 3 == 0 {
            let both = [(MAIN, 200 + sequence), (TAG, 300 + sequence)];
            owner.accept(&both).await;
        }
    }
    let shown = histories(&owner.shown().await);
    owner.install().await.unwrap();

    assert_eq!(histories(&owner.origin_heads().await), shown);
    // Pushes of main alone surround each push that also moves the tag.
    assert_eq!(owner.origin_runs(MAIN).await, [3, 1, 3, 1, 2]);
    assert_eq!(owner.origin_runs(OTHER).await, [4]);
    assert_eq!(owner.origin_runs(TAG).await, [1, 1]);
}

#[tokio::test]
async fn successive_pushes_of_a_ref_take_one_run_and_one_head() {
    let mut owner = Owner::new().await;
    for sequence in 1..=8 {
        owner.accept(&[(MAIN, sequence)]).await;
    }
    owner.requests.take();
    owner.settle().await;
    assert_eq!(owner.requests.puts(), 2);

    // The owner knows what it left at the origin, so it reads nothing before writing.
    owner.accept(&[(MAIN, 9)]).await;
    owner.requests.take();
    owner.install().await.unwrap();
    let requests = owner.requests.take();
    assert_eq!(requests.first(), Some(&StorageOperation::Put));
    let is_put = |operation: &&StorageOperation| **operation == StorageOperation::Put;
    assert_eq!(requests.iter().filter(is_put).count(), 2);
}

/// The developers of a large team mostly push to branches of their own.
#[tokio::test]
async fn many_branches_reach_the_origin_at_the_same_time() {
    const BRANCHES: usize = 32;
    let mut owner = Owner::new().await;
    for branch in 0..BRANCHES {
        let name = format!("refs/heads/branch-{branch}");
        owner.accept(&[(&name, 1)]).await;
    }
    *owner.requests.together.lock().unwrap() = Some(Arc::new(Barrier::new(BRANCHES)));
    let installed = tokio::time::timeout(Duration::from_secs(20), owner.install()).await;
    installed.expect("branches wait for each other").unwrap();
}

/// Developers fetch all tags of a release and push them to a fork at the same time.
#[tokio::test(start_paused = true)]
async fn every_ref_of_a_push_takes_a_turn_of_its_own() {
    let mut owner = Owner::new().await;
    for push in 1..=4 {
        let names = (0..32).map(|tag| format!("refs/tags/{push}-{tag}"));
        let names = names.collect::<Vec<_>>();
        let refs = names.iter().map(|name| (name.as_str(), push));
        owner.accept(&refs.collect::<Vec<_>>()).await;
    }
    // Slow answers leave no more turns than there are at first.
    *owner.requests.delay.lock().unwrap() = Duration::from_secs(1);
    owner.install().await.unwrap();
    let [_, most] = *owner.requests.under_way.lock().unwrap();
    assert!(most <= 32, "{most} writes at a time");
}

#[tokio::test]
async fn a_run_holds_a_bounded_number_of_pushes() {
    let mut owner = Owner::new().await;
    let pushes = 2 * RUN_PUBLICATIONS as u64 + 5;
    for sequence in 1..=pushes {
        owner.accept(&[(MAIN, sequence)]).await;
    }
    owner.requests.take();
    owner.install().await.unwrap();
    assert_eq!(owner.requests.puts(), 4);
    assert_eq!(
        owner.origin_runs(MAIN).await,
        [RUN_PUBLICATIONS, RUN_PUBLICATIONS, 5]
    );
}

#[tokio::test]
async fn later_runs_carry_the_pages_of_earlier_ones() {
    let mut owner = Owner::new().await;
    let mut sequence = 0;
    let mut expected = Vec::new();
    for batch in 1..=11_usize {
        for _ in 0..batch {
            sequence += 1;
            owner.accept(&[(MAIN, sequence)]).await;
        }
        let shown = histories(&owner.shown().await);
        owner.settle().await;
        expected.push(batch);
        assert_eq!(histories(&owner.base), shown);
        assert_eq!(owner.origin_runs(MAIN).await, expected);
        // The head itself stays small.
        let head = &owner.installed.0[MAIN].head;
        assert!(head.encode().unwrap().len() < 8 * 1024);
    }
    owner.accept(&[(MAIN, 1_000)]).await;
    owner.recover().await.unwrap();
    expected.push(1);
    assert_eq!(owner.origin_runs(MAIN).await, expected);
}

#[tokio::test]
async fn stored_leaves_wait_for_a_later_run_to_carry_their_page() {
    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1)]).await;
    for sequence in 2..=20 {
        let push = Push {
            refs: &[(MAIN, sequence)],
            is_stored: true,
            ..Push::default()
        };
        owner.accept_push(push).await;
    }
    owner.requests.take();
    owner.settle().await;
    // One leaf and one head: the origin had the others.
    assert_eq!(owner.requests.puts(), 2);
    assert_eq!(owner.installed.0[MAIN].visible.frontier().len(), 20);
    assert_eq!(owner.origin_runs(MAIN).await, [1; 20]);

    owner.accept(&[(MAIN, 21)]).await;
    owner.accept(&[(MAIN, 22)]).await;
    owner.settle().await;
    assert_eq!(owner.installed.0[MAIN].visible.frontier().len(), 1);
    let runs = owner.origin_runs(MAIN).await;
    assert_eq!((runs.len(), runs.last()), (21, Some(&2)));
}

#[tokio::test]
async fn only_a_push_of_several_refs_takes_a_group_commit() {
    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1), (OTHER, 1)]).await;
    owner.requests.take();
    owner.recover().await.unwrap();
    let group = owner.requests.puts();

    // More pushes of the same refs cost nothing extra.
    let mut owner = Owner::new().await;
    for sequence in 1..=6 {
        owner.accept(&[(MAIN, sequence), (OTHER, sequence)]).await;
    }
    owner.requests.take();
    owner.recover().await.unwrap();
    assert_eq!(owner.requests.puts(), group);

    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1)]).await;
    owner.accept(&[(MAIN, 2), (OTHER, 2)]).await;
    for sequence in 3..=6 {
        owner.accept(&[(MAIN, sequence)]).await;
        owner.accept(&[(OTHER, sequence)]).await;
    }
    owner.requests.take();
    owner.recover().await.unwrap();
    // The first push needs only its run. Those after the group take a run and a head
    // for each ref.
    assert_eq!(owner.requests.puts(), 1 + group + 4);
    let origin = owner.origin_heads().await;
    assert_eq!(tips(&origin), refs(&[(MAIN, 6), (OTHER, 6)]));
}

#[tokio::test]
async fn a_push_of_several_refs_is_never_half_visible() {
    let mut accepted = Owner::new().await;
    accepted.accept(&[(MAIN, 1), (OTHER, 1)]).await;
    accepted.accept(&[(MAIN, 2)]).await;
    accepted.accept(&[(MAIN, 3), (TAG, 3)]).await;
    let mut is_whole = false;
    let mut writes = 0;
    while !is_whole {
        let mut owner = accepted.copy().await;
        is_whole = owner.install_until(writes, Fault::Crash).await;

        let origin = tips(&owner.origin_heads().await);
        let first = refs(&[(MAIN, 1), (OTHER, 1)]);
        let last = refs(&[(MAIN, 3), (OTHER, 1), (TAG, 3)]);
        let moved = refs(&[(MAIN, 2), (OTHER, 1)]);
        assert!(
            origin.is_empty() || [&first, &moved, &last].contains(&&origin),
            "after {writes} writes the origin shows {origin:?}"
        );
        owner.recover().await.unwrap();
        assert_eq!(tips(&owner.origin_heads().await), last);
        writes += 1;
    }
    // Two group commits take several writes each, so the loop saw their middles.
    assert!(writes > 11, "only {writes} writes");
}

#[tokio::test]
async fn new_refs_split_the_runs_of_a_ref_only_while_it_moves() {
    let mut owner = Owner::new().await;
    let feature = |number: u64| format!("refs/heads/feature-{number}");
    owner.accept(&[(MAIN, 1)]).await;
    owner.settle().await;
    for number in 0..10 {
        let name = feature(number);
        let push = Push {
            refs: &[(&name, 1)],
            lenders: &[(&name, MAIN)],
            ..Push::default()
        };
        owner.accept_push(push).await;
    }
    owner.requests.take();
    owner.settle().await;
    assert_eq!(owner.requests.puts(), 20);

    for sequence in 2..=5 {
        owner.accept(&[(MAIN, sequence)]).await;
    }
    for number in 10..20 {
        let name = feature(number);
        let push = Push {
            refs: &[(&name, 1)],
            lenders: &[(&name, MAIN)],
            ..Push::default()
        };
        owner.accept_push(push).await;
    }
    for sequence in 6..=9 {
        owner.accept(&[(MAIN, sequence)]).await;
    }
    owner.requests.take();
    owner.settle().await;
    assert_eq!(owner.requests.puts(), 20 + 2 * 2);
    assert_eq!(owner.origin_runs(MAIN).await, [1, 4, 4]);
}

#[tokio::test]
async fn a_ref_follows_another_one_only_if_it_needs_its_objects() {
    let mut owner = Owner::new().await;
    for sequence in 1..=8 {
        let name = [MAIN, OTHER][sequence as usize % 2];
        let push = Push {
            refs: &[(name, sequence)],
            objects: Some((&[sequence], &[])),
            ..Push::default()
        };
        owner.accept_push(push).await;
    }
    owner.requests.take();
    owner.settle().await;
    assert_eq!(owner.requests.puts(), 4);

    // The tag shows a commit that only a push of the branch packs. It splits the run
    // of a branch that moves on.
    for (name, sequence) in [(MAIN, 9), (TAG, 9), (MAIN, 10)] {
        let packed = if name == MAIN { vec![sequence] } else { vec![] };
        let push = Push {
            refs: &[(name, sequence)],
            objects: Some((&packed, &[])),
            ..Push::default()
        };
        owner.accept_push(push).await;
    }
    owner.requests.take();
    owner.settle().await;
    assert_eq!(owner.requests.puts(), 6);
}

#[tokio::test]
async fn a_ref_follows_the_one_whose_push_packs_the_base_of_a_delta() {
    let mut owner = Owner::new().await;
    // No ref shows both objects.
    for (name, object, base) in [(MAIN, 1, None), (OTHER, 2, Some(1))] {
        let push = Push {
            refs: &[(name, object)],
            objects: Some((&[object], &[])),
            base,
            ..Push::default()
        };
        owner.accept_push(push).await;
    }
    // Two runs and two heads. Storage refuses one of them, and the others go on.
    for writes in 0..4 {
        let mut owner = owner.copy().await;
        assert!(!owner.install_until(writes, Fault::Refusal).await);
        let shown = tips(&owner.origin_heads().await);
        assert!(shown.contains_key(MAIN) || shown.is_empty(), "{shown:?}");
    }
}

#[tokio::test]
async fn a_publication_with_files_never_enters_the_log() {
    let owner = Owner::new().await;
    let transaction = owner.moves(&owner.base, &[(MAIN, 1)]);
    let file = CapsuleSection::new(CapsuleSectionKind::FileData, Bytes::from("file"));
    let content = Capsule::build(&transaction, Vec::new(), vec![file]).unwrap();
    let (heads, lenders) = (BTreeMap::new(), BTreeMap::new());
    let logged = prepare_logged(
        &owner.layout,
        &owner.root,
        &transaction,
        content,
        &heads,
        &lenders,
    );
    assert!(matches!(logged.await, Err(WriteError::Internal(_))));
}

/// One push of the random log below.
struct Logged {
    refs: Vec<&'static str>,
    /// Refs that must not move on before this push is visible.
    lenders: Vec<&'static str>,
    /// Pushes that must be visible before this one.
    needs: BTreeSet<usize>,
}

/// Whether two refs cannot exist at the same time.
fn conflict(one: &str, other: &str) -> bool {
    let is_folder = |folder: &str, name: &str| {
        name.strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    is_folder(one, other) || is_folder(other, one)
}

/// Random logs to install.
const SEEDS: u64 = 16;

/// Accept random pushes, one commit each at most. They build on tips of other refs,
/// show commits of earlier pushes or hold deltas of them, and replace refs whose names
/// are in their way.
async fn random_log(owner: &mut Owner, seed: u64) -> Vec<Logged> {
    const REFS: [&str; 5] = [MAIN, OTHER, TAG, "refs/heads/a", "refs/heads/a/b"];
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut below = |limit: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % limit as u64) as usize
    };
    let mut log = Vec::<Logged>::new();
    let mut tips = BTreeMap::<&str, u64>::new();
    // Every commit, with the push that packs it.
    let mut commits = Vec::<(u64, usize)>::new();
    for index in 0..12 {
        let commit = 1 + index as u64;
        let mut refs = BTreeMap::new();
        for _ in 0..=below(4) / 3 {
            let name = REFS[below(REFS.len())];
            let old = tips.get(name).copied();
            let in_the_way = tips.keys().find(|other| conflict(name, other));
            if let Some(other) = in_the_way {
                refs.insert(*other, GONE);
            }
            let is_free = in_the_way.is_none() || below(2) == 0;
            if is_free
                && !refs
                    .keys()
                    .any(|other| conflict(name, other) && refs[other] != GONE)
            {
                let new = match below(5) {
                    0 if old.is_some() => GONE,
                    1 if !commits.is_empty() => commits[below(commits.len())].0,
                    _ => commit,
                };
                if Some(new) != old {
                    refs.insert(name, new);
                }
            }
        }
        if refs.is_empty() {
            refs.insert(MAIN, commit);
        }
        let last = |name: &str| log.iter().rposition(|push| push.refs.contains(&name));
        let mut needs = BTreeSet::new();
        let mut lenders = Vec::new();
        for name in refs.keys().filter(|name| refs[*name] != GONE) {
            let lender = REFS[below(REFS.len())];
            if below(2) == 0 && !refs.contains_key(lender) && tips.contains_key(lender) {
                lenders.push((*name, lender));
                needs.extend(last(lender));
            }
        }
        let is_new = refs.values().any(|new| *new == commit);
        let packed = is_new.then_some(commit).into_iter().collect::<Vec<_>>();
        let mut shown = refs.values().copied().collect::<Vec<_>>();
        if below(3) == 0 && !commits.is_empty() && shown.iter().any(|new| *new != GONE) {
            shown.push(commits[below(commits.len())].0);
        }
        shown.retain(|object| *object != GONE && *object != commit);
        let base = (is_new && below(4) == 0 && !commits.is_empty())
            .then(|| commits[below(commits.len())].0);
        let holders = commits.iter();
        let holders = holders.filter(|(object, _)| shown.contains(object) || base == Some(*object));
        needs.extend(holders.map(|(_, push)| *push));
        let moves = refs.iter().map(|(name, new)| (*name, *new));
        let push = Push {
            refs: &moves.collect::<Vec<_>>(),
            lenders: &lenders,
            objects: Some((&packed, &shown)),
            base,
            is_stored: below(8) == 0,
        };
        owner.accept_push(push).await;
        commits.extend(packed.first().map(|commit| (*commit, index)));
        for (name, new) in &refs {
            match *new {
                GONE => tips.remove(name),
                new => tips.insert(*name, new),
            };
        }
        log.push(Logged {
            refs: refs.into_keys().collect(),
            lenders: lenders.into_iter().map(|(_, lender)| lender).collect(),
            needs,
        });
    }
    log
}

/// Assert that a reader of this origin finds what each ref needs.
async fn assert_usable(owner: &Owner, log: &[Logged], context: &str) {
    let origin = owner.origin_heads().await;
    let names = tips(&origin).into_keys().collect::<Vec<_>>();
    for name in &names {
        if let Err(error) = owner.read_runs(&origin, name).await {
            panic!("{context}: cannot read {name}: {error:?}");
        }
    }
    let origin = histories(&origin);
    let is_shown = log.iter().zip(&owner.accepted);
    let is_shown = is_shown.map(|(push, (accepted, _))| {
        let transaction = accepted.transaction_id().unwrap().to_owned();
        let mut histories = push.refs.iter().filter_map(|name| origin.get(*name));
        histories.any(|(_, history)| history.contains(&transaction))
    });
    let is_shown = is_shown.collect::<Vec<_>>();
    for name in &names {
        let other = names.iter().find(|other| conflict(name, other));
        assert_eq!(other, None, "{context}: beside {name}");
    }
    for (index, push) in log.iter().enumerate() {
        for need in &push.needs {
            assert!(
                !is_shown[index] || is_shown[*need],
                "{context}: {index} needs {need}"
            );
        }
        let later = (index + 1..log.len()).filter(|later| is_shown[*later]);
        for lender in &push.lenders {
            let moved = later.clone().find(|push| log[*push].refs.contains(lender));
            assert!(
                is_shown[index] || moved.is_none(),
                "{context}: {lender} left {index} for {moved:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_failure_leaves_refs_that_an_origin_reader_can_use() {
    let logs = (1..=SEEDS).map(|seed| tokio::spawn(fail_every_write(seed)));
    let mut covered = [0; 3];
    for log in logs.collect::<Vec<_>>() {
        let cases = log.await.unwrap();
        covered = std::array::from_fn(|index| covered[index] + cases[index]);
    }
    assert!(
        covered.iter().all(|cases| *cases > SEEDS as usize),
        "only {covered:?}"
    );
}

/// Install a random log once for each write that can fail. Returns how many pushes
/// it has that need earlier ones, that borrow, and that take the place of others.
async fn fail_every_write(seed: u64) -> [usize; 3] {
    let [mut needed, mut lent, mut renamed] = [0; 3];
    let mut accepted = Owner::new().await;
    let log = random_log(&mut accepted, seed).await;
    let shown = histories(&accepted.shown().await);
    for (index, push) in log.iter().enumerate() {
        needed += push.needs.len();
        lent += push.lenders.len();
        let earlier = log[..index].iter().flat_map(|push| &push.refs);
        let pairs = earlier.flat_map(|one| push.refs.iter().map(move |other| (one, other)));
        renamed += usize::from({ pairs }.any(|(one, other)| conflict(one, other)));
    }
    for fault in [Fault::Crash, Fault::Refusal] {
        let mut is_whole = false;
        let mut writes = 0;
        while !is_whole {
            let mut owner = accepted.copy().await;
            is_whole = owner.install_until(writes, fault).await;
            let context = format!("seed {seed}, {fault:?} after {writes} writes");
            assert_usable(&owner, &log, &context).await;
            owner.recover().await.unwrap();
            assert_eq!(histories(&owner.origin_heads().await), shown, "{context}");
            writes += 1;
        }
    }
    [needed, lent, renamed]
}

#[tokio::test]
async fn replaying_a_partly_installed_chain_reaches_the_last_entry() {
    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1)]).await;
    owner.accept(&[(MAIN, 2)]).await;
    owner.install().await.unwrap();

    owner.accept(&[(MAIN, 3)]).await;
    // A new owner replays from the first unconfirmed entry, twice.
    owner.recover().await.unwrap();
    owner.recover().await.unwrap();

    let origin = owner.origin_heads().await;
    assert_eq!(tips(&origin), refs(&[(MAIN, 3)]));
    assert_eq!(histories(&owner.shown().await), histories(&origin));
}

#[tokio::test]
async fn a_displaced_owner_cannot_roll_back_a_later_publication() {
    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1)]).await;
    owner.install().await.unwrap();
    let transaction = owner.moves(&owner.origin_heads().await, &[(MAIN, 2)]);
    publish(
        &owner.origin,
        owner.root.clone(),
        &transaction,
        capsule(&transaction),
    )
    .await
    .unwrap();

    assert!(matches!(
        owner.recover().await,
        Err(WriteError::RefChanged { .. })
    ));
    let origin = owner.origin_heads().await;
    assert_eq!(tips(&origin), refs(&[(MAIN, 2)]));
}

#[tokio::test]
async fn a_foreign_origin_head_is_not_hidden_by_accepted_heads() {
    let mut owner = Owner::new().await;
    let transaction = owner.moves(&owner.base, &[(MAIN, 7)]);
    owner.accept(&[(MAIN, 1)]).await;
    publish(
        &owner.origin,
        owner.root.clone(),
        &transaction,
        capsule(&transaction),
    )
    .await
    .unwrap();

    let origin = owner.origin_heads().await;
    let accepted = owner.accepted.iter().map(|(accepted, _)| accepted);
    let layered = origin.with_accepted(owner.root.record().root(), accepted);
    assert!(layered.is_err());
}

#[tokio::test]
async fn a_stale_expected_old_value_is_rejected_before_logging() {
    let mut owner = Owner::new().await;
    let transaction = owner.moves(&owner.base, &[(MAIN, 5)]);
    owner.accept(&[(MAIN, 1)]).await;
    let shown = owner.shown().await;
    let current = BTreeMap::from([(MAIN.to_owned(), CapsuleRefHead::clone(&shown.heads()[0]))]);

    assert!(matches!(
        prepare_logged(
            &owner.layout,
            &owner.root,
            &transaction,
            capsule(&transaction),
            &current,
            &BTreeMap::new(),
        )
        .await,
        Err(WriteError::RefChanged { .. })
    ));
}
