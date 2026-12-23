#![expect(clippy::unwrap_used, reason = "test assertions")]
use std::sync::{Arc, Mutex};

use crab_metadata::capsule_protocol::{
    CapsuleRefEdit, RefHeadSnapshot as OriginHeads, capture_ref_head_snapshot,
    load_capsule_run_control,
};
use crab_storage::{PendingObjects, StorageObservation, StorageObserver, StorageOperation};
use object_store::memory::InMemory;

use super::*;
use crate::capsule_protocol::{initialize, open_root, publish, tests::capsule};

#[derive(Default)]
struct Requests(Mutex<Vec<StorageOperation>>);

impl StorageObserver for Requests {
    fn started(&self, _operation: StorageOperation) {}

    fn finished(&self, observation: StorageObservation) {
        self.0.lock().unwrap().push(observation.operation);
    }
}

impl Requests {
    fn take(&self) -> Vec<StorageOperation> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// A log owner's view: one origin capture and every entry the origin may lack.
struct Owner {
    origin: StoreLayout<Store>,
    layout: StoreLayout<Store>,
    pending: PendingObjects,
    root: RootSnapshot,
    base: OriginHeads,
    accepted: Vec<AcceptedRefHead>,
    leaves: Vec<(String, Bytes)>,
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
            requests,
        }
    }

    async fn shown(&self) -> OriginHeads {
        let root = self.root.record().root();
        self.base
            .with_accepted(root, &self.accepted)
            .unwrap()
            .resolve_history(&self.layout, root)
            .await
            .unwrap()
    }

    fn move_ref(&self, shown: &OriginHeads, name: &str, new: &str) -> CapsuleTransaction {
        let old = shown
            .heads()
            .iter()
            .find(|head| head.ref_name() == name)
            .and_then(|head| head.visible(shown.active()).oid())
            .map(str::to_owned);
        CapsuleTransaction::new(
            self.root.record().digest(),
            vec![CapsuleRefEdit::new(name, old, Some(new.to_owned()), None)],
        )
        .unwrap()
    }

    /// Accept one push exactly as the server does: prepare, log, then answer reads.
    async fn accept(&mut self, name: &str, new: &str) {
        let shown = self.shown().await;
        let transaction = self.move_ref(&shown, name, new);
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
        self.accepted.extend(logged.heads);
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

    fn chain(&self, name: &str) -> Vec<AcceptedRefHead> {
        self.accepted
            .iter()
            .filter(|entry| entry.head.ref_name() == name)
            .cloned()
            .collect()
    }

    async fn install(&self, name: &str) -> Result<InstalledHead> {
        let root = self.root.record().root();
        install_logged_head(&self.origin, root, &self.chain(name), None).await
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

const MAIN: &str = "refs/heads/main";
const OTHER: &str = "refs/heads/other";

#[tokio::test]
async fn accepting_a_push_makes_no_origin_request() {
    let mut owner = Owner::new().await;
    owner.requests.take();
    // Cross two history pages so later pushes depend on unsaved leaves.
    for sequence in 1..=8 {
        owner.accept(MAIN, &oid(sequence)).await;
    }
    assert_eq!(owner.requests.take(), Vec::<StorageOperation>::new());
}

#[tokio::test]
async fn accepted_heads_equal_the_origin_after_installation() {
    let mut owner = Owner::new().await;
    for sequence in 1..=8 {
        owner.accept(MAIN, &oid(sequence)).await;
        if sequence % 2 == 0 {
            owner.accept(OTHER, &oid(100 + sequence)).await;
        }
    }
    let shown = owner.shown().await;
    owner.store_leaves().await;
    owner.install(MAIN).await.unwrap();
    owner.install(OTHER).await.unwrap();

    let origin = owner.origin_heads().await;
    assert_eq!(shown.heads(), origin.heads());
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
        owner.accept(MAIN, &oid(sequence)).await;
    }
    owner.store_leaves().await;
    owner.requests.take();
    let installed = owner.install(MAIN).await.unwrap();
    assert_eq!(
        owner.requests.take(),
        vec![StorageOperation::Get, StorageOperation::Put]
    );

    owner.accepted.clear();
    owner.base = owner.origin_heads().await;
    owner.accept(MAIN, &oid(9)).await;
    owner.store_leaves().await;
    owner.requests.take();
    let root = owner.root.record().root();
    install_logged_head(&owner.origin, root, &owner.chain(MAIN), Some(installed))
        .await
        .unwrap();
    assert_eq!(owner.requests.take(), vec![StorageOperation::Put]);
}

#[tokio::test]
async fn replaying_a_partly_installed_chain_reaches_the_last_entry() {
    let mut owner = Owner::new().await;
    owner.accept(MAIN, &oid(1)).await;
    owner.accept(MAIN, &oid(2)).await;
    owner.store_leaves().await;
    owner.install(MAIN).await.unwrap();

    owner.accept(MAIN, &oid(3)).await;
    owner.store_leaves().await;
    // A new owner replays from the first unconfirmed entry, twice.
    owner.install(MAIN).await.unwrap();
    owner.install(MAIN).await.unwrap();

    let origin = owner.origin_heads().await;
    let head = &origin.heads()[0];
    assert_eq!(head.visible(origin.active()).oid(), Some(&*oid(3)));
    assert_eq!(owner.shown().await.heads(), origin.heads());
}

#[tokio::test]
async fn a_displaced_owner_cannot_roll_back_a_later_publication() {
    let mut owner = Owner::new().await;
    owner.accept(MAIN, &oid(1)).await;
    owner.store_leaves().await;
    owner.install(MAIN).await.unwrap();
    let transaction = owner.move_ref(&owner.origin_heads().await, MAIN, &oid(2));
    publish(
        &owner.origin,
        owner.root.clone(),
        &transaction,
        capsule(&transaction),
    )
    .await
    .unwrap();

    assert!(matches!(
        owner.install(MAIN).await,
        Err(WriteError::RefChanged { .. })
    ));
    let origin = owner.origin_heads().await;
    let head = &origin.heads()[0];
    assert_eq!(head.visible(origin.active()).oid(), Some(&*oid(2)));
}

#[tokio::test]
async fn a_foreign_origin_head_is_not_hidden_by_accepted_heads() {
    let mut owner = Owner::new().await;
    let transaction = owner.move_ref(&owner.base, MAIN, &oid(7));
    owner.accept(MAIN, &oid(1)).await;
    publish(
        &owner.origin,
        owner.root.clone(),
        &transaction,
        capsule(&transaction),
    )
    .await
    .unwrap();

    let origin = owner.origin_heads().await;
    let layered = origin.with_accepted(owner.root.record().root(), &owner.accepted);
    assert!(layered.is_err());
}

#[tokio::test]
async fn a_stale_expected_old_value_is_rejected_before_logging() {
    let mut owner = Owner::new().await;
    let transaction = owner.move_ref(&owner.base, MAIN, &oid(5));
    owner.accept(MAIN, &oid(1)).await;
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
