use super::*;
use std::sync::Arc;

fn fixture() -> (StoreLayout<Store>, String, RootRecord) {
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "repo".to_owned(),
    );
    let root = RootRecord::encode(
        super::super::RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
    )
    .unwrap();
    (layout, "2".repeat(64), root)
}

fn pointer(index: usize) -> CapsulePointer {
    CapsulePointer::new(
        format!("{index:064x}"),
        20,
        10,
        10,
        "3".repeat(64),
        0,
        vec![format!("{index:064x}")],
        "4".repeat(64),
    )
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn descriptor_and_head_share_a_write_round_before_the_claim_can_open() {
    use object_store::throttle::{ThrottleConfig, ThrottledStore};
    use std::time::Duration;

    let (_, owner, root) = fixture();
    let origin = ThrottledStore::new(
        object_store::memory::InMemory::new(),
        ThrottleConfig {
            wait_put_per_call: Duration::from_secs(1),
            ..Default::default()
        },
    );
    let layout = StoreLayout::new(Store::new(Arc::new(origin)), "repo".to_owned());
    let catalog = PointerCatalogLookup::empty(super::super::MAX_CATALOG_BYTES);
    let started = tokio::time::Instant::now();
    let mut capture = open_capture(&layout, &owner, &root, &[pointer(1)], &catalog).await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(capture.next_runs().await.unwrap().unwrap(), [pointer(1)]);
}

#[tokio::test]
async fn capture_pages_preserve_exact_sources_without_reading_payloads() {
    let (layout, owner, root) = fixture();
    for count in [
        0,
        1,
        RUNS_PER_PAGE,
        RUNS_PER_PAGE + 1,
        RUNS_PER_PAGE * 2 + 7,
    ] {
        let runs = (1..=count).rev().map(pointer).collect::<Vec<_>>();
        let (hash, size) = store_read_capture(
            &layout,
            &owner,
            &root,
            &runs,
            &PointerCatalogLookup::empty(super::super::MAX_CATALOG_BYTES),
        )
        .await
        .unwrap();
        let mut capture = RetainedReadCapture::open(
            layout.clone(),
            &owner,
            root.root().repository_id(),
            &hash,
            size,
        )
        .await
        .unwrap();
        let mut observed = Vec::new();
        while let Some(runs) = capture.next_runs().await.unwrap() {
            observed.extend(runs);
        }
        assert_eq!(observed, (1..=count).map(pointer).collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn retained_capture_rejects_cross_repository_identity_and_missing_pages() {
    let (layout, owner, root) = fixture();
    let (hash, size) = store_read_capture(
        &layout,
        &owner,
        &root,
        &[pointer(1)],
        &PointerCatalogLookup::empty(super::super::MAX_CATALOG_BYTES),
    )
    .await
    .unwrap();
    assert!(
        RetainedReadCapture::open(layout.clone(), &owner, &"5".repeat(64), &hash, size)
            .await
            .is_err()
    );
    let mut capture = RetainedReadCapture::open(
        layout.clone(),
        &owner,
        root.root().repository_id(),
        &hash,
        size,
    )
    .await
    .unwrap();
    let page = capture.capture.first.as_ref().unwrap().hash.clone();
    layout
        .store()
        .delete(&layout.read_retention_object_path(&owner, &page))
        .await
        .unwrap();
    assert!(capture.next_runs().await.is_err());
}

fn catalog_capsule(index: usize, shard: &str, include_shard: bool) -> super::super::Capsule {
    use super::super::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        FileCatalogEntry, PointerCatalog, ShardCatalogEntry,
    };
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_file("a".repeat(64), FileCatalogEntry::new(7, shard))
        .unwrap();
    if include_shard {
        catalog
            .insert_shard(shard, ShardCatalogEntry::new(8, Vec::new()))
            .unwrap();
    }
    let transaction = CapsuleTransaction::new(
        &"b".repeat(64),
        vec![CapsuleRefEdit::new(
            format!("refs/tags/{index}"),
            None,
            Some("c".repeat(40)),
            None,
        )],
    )
    .unwrap();
    Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::CatalogDelta,
            catalog.encode_delta().unwrap(),
        )],
    )
    .unwrap()
}

async fn save_run(layout: &StoreLayout<Store>, run: &super::super::CapsuleRun) -> CapsulePointer {
    layout
        .store()
        .put_if_absent_verified(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap()
}

async fn open_capture(
    layout: &StoreLayout<Store>,
    owner: &str,
    root: &RootRecord,
    runs: &[CapsulePointer],
    catalog: &PointerCatalogLookup,
) -> RetainedReadCapture {
    let (hash, size) = store_read_capture(layout, owner, root, runs, catalog)
        .await
        .unwrap();
    RetainedReadCapture::open(
        layout.clone(),
        owner,
        root.root().repository_id(),
        &hash,
        size,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn retained_catalog_excludes_unselected_members_of_a_compacted_run() {
    use super::super::CapsuleRun;
    let (layout, owner, root) = fixture();
    let old = catalog_capsule(0, &"d".repeat(64), true);
    let selected = catalog_capsule(1, &"e".repeat(64), true);
    let order = vec![selected.hash().to_owned()];
    let run = CapsuleRun::compact(vec![
        CapsuleRun::leaf(old).unwrap(),
        CapsuleRun::leaf(selected).unwrap(),
    ])
    .unwrap();
    let pointer = save_run(&layout, &run).await;
    let catalog = PointerCatalogLookup::empty(super::super::MAX_CATALOG_BYTES)
        .with_run_sources(vec![run.catalog_source(&layout).unwrap().unwrap()], &order)
        .unwrap();
    let capture = open_capture(&layout, &owner, &root, &[pointer], &catalog).await;
    assert_eq!(
        capture.into_shard_hashes().await.unwrap(),
        vec!["e".repeat(64)]
    );
}

#[tokio::test]
async fn retained_catalog_uses_captured_precedence_and_requires_complete_selected_dependencies() {
    use super::super::CapsuleRun;
    let (layout, owner, root) = fixture();
    let old = CapsuleRun::leaf(catalog_capsule(0, &"d".repeat(64), false)).unwrap();
    let new = CapsuleRun::leaf(catalog_capsule(1, &"e".repeat(64), true)).unwrap();
    let pointers = vec![save_run(&layout, &new).await, save_run(&layout, &old).await];
    let sources = vec![
        old.catalog_source(&layout).unwrap().unwrap(),
        new.catalog_source(&layout).unwrap().unwrap(),
    ];
    for latest_is_complete in [true, false] {
        let mut order = vec![
            old.capsules()[0].hash().to_owned(),
            new.capsules()[0].hash().to_owned(),
        ];
        if !latest_is_complete {
            order.reverse();
        }
        let catalog = PointerCatalogLookup::empty(super::super::MAX_CATALOG_BYTES)
            .with_run_sources(sources.clone(), &order)
            .unwrap();
        let capture = open_capture(&layout, &owner, &root, &pointers, &catalog).await;
        let result = capture.into_shard_hashes().await;
        if latest_is_complete {
            assert_eq!(result.unwrap(), vec!["e".repeat(64)]);
        } else {
            assert!(
                result.is_err(),
                "a selected missing dependency became an empty root"
            );
        }
    }
}

#[tokio::test]
async fn capture_rejects_a_catalog_source_outside_its_physical_inventory() {
    use super::super::CapsuleRun;
    let (layout, owner, root) = fixture();
    let run = CapsuleRun::leaf(catalog_capsule(0, &"d".repeat(64), true)).unwrap();
    let catalog = PointerCatalogLookup::empty(super::super::MAX_CATALOG_BYTES)
        .with_run_sources(
            vec![run.catalog_source(&layout).unwrap().unwrap()],
            &[run.capsules()[0].hash().to_owned()],
        )
        .unwrap();
    assert!(
        store_read_capture(&layout, &owner, &root, &[], &catalog)
            .await
            .is_err()
    );
}
