#![expect(clippy::unwrap_used, reason = "test assertions")]
use std::{
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use crab_metadata::capsule_protocol::{
    CapsuleRefEdit, CapsuleRefState, RefHeadSnapshot as OriginHeads, capture_ref_head_snapshot,
    load_capsule_run_control,
};
use crab_storage::{PendingObjects, StorageObservation, StorageObserver, StorageOperation};
use futures_util::FutureExt;
use object_store::memory::InMemory;

use super::*;
use crate::capsule_protocol::{initialize, open_root, publish, tests::capsule};

struct Requests {
    finished: Mutex<Vec<StorageOperation>>,
    /// Writes that still succeed before the process ends.
    writes_left: AtomicUsize,
}

impl Default for Requests {
    fn default() -> Self {
        Self {
            finished: Mutex::default(),
            writes_left: AtomicUsize::new(usize::MAX),
        }
    }
}

impl StorageObserver for Requests {
    fn started(&self, operation: StorageOperation) {
        if operation == StorageOperation::Put {
            let left = self.writes_left.fetch_sub(1, Ordering::Relaxed);
            assert_ne!(left, 0, "the process ends before this write");
        }
    }

    fn finished(&self, observation: StorageObservation) {
        self.finished.lock().unwrap().push(observation.operation);
    }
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
}

/// A log owner's view: one origin capture and every entry the origin may lack.
struct Owner {
    origin: StoreLayout<Store>,
    layout: StoreLayout<Store>,
    pending: PendingObjects,
    root: RootSnapshot,
    base: OriginHeads,
    accepted: Vec<Vec<AcceptedRefHead>>,
    leaves: Vec<(String, Bytes)>,
    installed: InstalledHeads,
    requests: Arc<Requests>,
}

impl Owner {
    async fn new() -> Self {
        let requests = Arc::new(Requests::default());
        let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(requests.clone());
        let origin = StoreLayout::new(store.clone(), "repositories/test".to_owned());
        initialize(&origin, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let pending = PendingObjects::default();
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
            leaves: Vec::new(),
            installed: InstalledHeads::default(),
            requests,
        }
    }

    async fn shown(&self) -> OriginHeads {
        let root = self.root.record().root();
        self.base
            .with_accepted(root, self.accepted.iter().flatten())
            .unwrap()
            .resolve_history(&self.layout, root)
            .await
            .unwrap()
    }

    fn moves(&self, shown: &OriginHeads, refs: &[(&str, u64)]) -> CapsuleTransaction {
        let shown = states(shown);
        let edits = refs.iter().map(|(name, new)| {
            let old = shown.get(*name).and_then(CapsuleRefState::oid);
            CapsuleRefEdit::new(*name, old.map(str::to_owned), Some(oid(*new)), None)
        });
        CapsuleTransaction::new(self.root.record().digest(), edits.collect()).unwrap()
    }

    /// Accept one push exactly as the server does: prepare, log, then answer reads.
    async fn accept(&mut self, refs: &[(&str, u64)]) {
        let shown = self.shown().await;
        let transaction = self.moves(&shown, refs);
        let current = shown
            .heads()
            .iter()
            .map(|head| (head.ref_name().to_owned(), head.clone()))
            .collect();
        let logged = prepare_logged(
            &self.layout,
            &self.root,
            &transaction,
            capsule(&transaction),
            &current,
        )
        .await
        .unwrap();
        let hash = logged.publication.run_hash.clone();
        let path = self.layout.capsule_path(&hash);
        self.pending
            .insert(&path, logged.leaf.clone())
            .await
            .unwrap();
        self.accepted.push(logged.heads);
        self.leaves.push((hash, logged.leaf));
    }

    async fn store_leaves(&self) {
        for (hash, leaf) in &self.leaves {
            let path = self.origin.capsule_path(hash);
            let store = self.origin.store();
            store.put_direct_capsule(&path, leaf.clone()).await.unwrap();
            self.pending.remove(&path).await.unwrap();
        }
    }

    async fn install(&mut self) -> Result<()> {
        let root = self.root.record().root();
        let entries = self.accepted.iter().map(Vec::as_slice).collect::<Vec<_>>();
        install_logged(&self.origin, root, &entries, &mut self.installed).await
    }

    /// Install the whole log as an owner that knows nothing about the origin.
    async fn recover(&mut self) -> Result<()> {
        self.installed = InstalledHeads::default();
        self.install().await
    }

    async fn origin_heads(&self) -> OriginHeads {
        capture_ref_head_snapshot(&self.origin, self.root.record().root())
            .await
            .unwrap()
    }
}

fn oid(sequence: u64) -> String {
    format!("{sequence:040x}")
}

/// What a reader sees for each ref, however its head is stored.
fn states(heads: &OriginHeads) -> BTreeMap<String, CapsuleRefState> {
    let visible = heads.heads().iter().map(|head| {
        let state = head.visible(heads.active()).clone();
        (head.ref_name().to_owned(), state)
    });
    visible.collect()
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
    // Cross two history pages so later pushes depend on unsaved leaves.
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
    let shown = owner.shown().await;
    owner.store_leaves().await;
    owner.install().await.unwrap();

    let origin = owner.origin_heads().await;
    assert_eq!(states(&shown), states(&origin));
    for head in origin.heads() {
        for leaf in head.visible(origin.active()).frontier() {
            load_capsule_run_control(&owner.origin, leaf).await.unwrap();
        }
    }
}

#[tokio::test]
async fn one_conditional_write_installs_a_whole_chain() {
    let mut owner = Owner::new().await;
    for sequence in 1..=8 {
        owner.accept(&[(MAIN, sequence)]).await;
    }
    owner.store_leaves().await;
    owner.requests.take();
    owner.install().await.unwrap();
    assert_eq!(
        owner.requests.take(),
        vec![StorageOperation::Get, StorageOperation::Put]
    );

    owner.accepted.clear();
    owner.base = owner.origin_heads().await;
    owner.accept(&[(MAIN, 9)]).await;
    owner.store_leaves().await;
    owner.requests.take();
    owner.install().await.unwrap();
    assert_eq!(owner.requests.take(), vec![StorageOperation::Put]);
}

#[tokio::test]
async fn only_a_push_of_several_refs_takes_a_group_commit() {
    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1), (OTHER, 1)]).await;
    owner.store_leaves().await;
    owner.requests.take();
    owner.recover().await.unwrap();
    let group = owner.requests.puts();

    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1)]).await;
    owner.accept(&[(MAIN, 2), (OTHER, 2)]).await;
    for sequence in 3..=6 {
        owner.accept(&[(MAIN, sequence)]).await;
        owner.accept(&[(OTHER, sequence)]).await;
    }
    owner.store_leaves().await;
    owner.requests.take();
    owner.recover().await.unwrap();
    // The first push needs no write. Those after the group take one for each ref.
    assert_eq!(owner.requests.puts(), group + 2);
    let origin = owner.origin_heads().await;
    assert_eq!(tips(&origin), refs(&[(MAIN, 6), (OTHER, 6)]));
}

#[tokio::test]
async fn a_push_of_several_refs_is_never_half_visible() {
    let mut finished = false;
    let mut writes = 0;
    while !finished {
        let mut owner = Owner::new().await;
        owner.accept(&[(MAIN, 1), (OTHER, 1)]).await;
        owner.accept(&[(MAIN, 2)]).await;
        owner.accept(&[(MAIN, 3), (TAG, 3)]).await;
        owner.store_leaves().await;

        let requests = Arc::clone(&owner.requests);
        requests.writes_left.store(writes, Ordering::Relaxed);
        let install = AssertUnwindSafe(owner.install()).catch_unwind().await;
        finished = install.is_ok_and(|installed| installed.is_ok());
        requests.writes_left.store(usize::MAX, Ordering::Relaxed);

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
    assert!(writes > 8, "only {writes} writes");
}

#[tokio::test]
async fn replaying_a_partly_installed_chain_reaches_the_last_entry() {
    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1)]).await;
    owner.accept(&[(MAIN, 2)]).await;
    owner.store_leaves().await;
    owner.install().await.unwrap();

    owner.accept(&[(MAIN, 3)]).await;
    owner.store_leaves().await;
    // A new owner replays from the first unconfirmed entry, twice.
    owner.recover().await.unwrap();
    owner.recover().await.unwrap();

    let origin = owner.origin_heads().await;
    assert_eq!(tips(&origin), refs(&[(MAIN, 3)]));
    assert_eq!(states(&owner.shown().await), states(&origin));
}

#[tokio::test]
async fn a_displaced_owner_cannot_roll_back_a_later_publication() {
    let mut owner = Owner::new().await;
    owner.accept(&[(MAIN, 1)]).await;
    owner.store_leaves().await;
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
    let accepted = owner.accepted.iter().flatten();
    let layered = origin.with_accepted(owner.root.record().root(), accepted);
    assert!(layered.is_err());
}

#[tokio::test]
async fn a_stale_expected_old_value_is_rejected_before_logging() {
    let mut owner = Owner::new().await;
    let transaction = owner.moves(&owner.base, &[(MAIN, 5)]);
    owner.accept(&[(MAIN, 1)]).await;
    let shown = owner.shown().await;
    let current = BTreeMap::from([(MAIN.to_owned(), shown.heads()[0].clone())]);

    assert!(matches!(
        prepare_logged(
            &owner.layout,
            &owner.root,
            &transaction,
            capsule(&transaction),
            &current,
        )
        .await,
        Err(WriteError::RefChanged { .. })
    ));
}
