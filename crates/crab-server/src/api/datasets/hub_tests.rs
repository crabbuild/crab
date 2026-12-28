use std::{collections::BTreeMap, sync::Arc};

use axum::response::IntoResponse;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_metadata::{
    capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        CapsuleVisibilityDelta,
    },
    git_visibility::GitVisibilityEdit,
};
use crab_storage::{
    Store, StoreLayout,
    test_support::{CountingObjectStore, ObjectReadKind},
};
use sha2::{Digest as _, Sha256};

use datafusion::logical_expr::{SortExpr, col, lit};
use serde_json::{Value, json};

use super::{Capabilities, FileSource, Filter, Page, Problem, Snapshot, SplitState, Window, open};
use crate::{
    auth::Principal,
    repository::Repository,
    tests::{git, http::Harness, xet::publish_history},
};

/// Moves `name` from `old` to a new one-file dataset commit and returns its ID.
async fn publish(
    layout: &StoreLayout<Store>,
    name: &str,
    old: Option<&str>,
    body: &[u8],
) -> String {
    let history = git::history_with_entries(&[("train.csv", 0o100644, body)]);
    let head = history.oids[0].clone();
    let base = crab_metadata::capsule_protocol::load_root(layout)
        .await
        .unwrap();
    let old = old.map(str::to_owned);
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            name,
            old.clone(),
            Some(head.clone()),
            None,
        )],
    )
    .unwrap();
    let visible = CapsuleVisibilityDelta::new(BTreeMap::from([(
        name.to_owned(),
        GitVisibilityEdit::from_replacement_objects(old, head.clone(), history.object_ids),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![history.pack],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visible.encode().unwrap(),
        )],
    )
    .unwrap();
    crab_write::capsule_protocol::publish(layout, base, &transaction, capsule)
        .await
        .unwrap();
    head
}

async fn harness() -> (Harness, StoreLayout<Store>) {
    let h = Harness::new(false).await;
    let layout = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .layout
        .clone();
    (h, layout)
}

async fn commit(h: &Harness, revision: Option<&str>) -> String {
    open(&h.server, &Principal::local(), "team", "private", revision)
        .await
        .unwrap()
        .commit()
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_keeps_its_commit_after_the_branch_moves() {
    let (h, layout) = harness().await;
    let first = publish(&layout, "refs/heads/main", None, b"id\n1\n").await;
    let snapshot = open(&h.server, &Principal::local(), "team", "private", None)
        .await
        .unwrap();
    let second = publish(&layout, "refs/heads/main", Some(&first), b"id\n2\n").await;
    assert_eq!(
        (snapshot.commit().to_string(), commit(&h, None).await),
        (first, second)
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revision_resolves_branches_tags_and_full_commit_ids() {
    let (h, layout) = harness().await;
    let head = publish(&layout, "refs/heads/main", None, b"id\n1\n").await;
    let tagged = publish(&layout, "refs/tags/v1", None, b"id\n2\n").await;
    let resolved = [
        commit(&h, Some("main")).await,
        commit(&h, Some("v1")).await,
        commit(&h, Some("refs/tags/v1")).await,
        commit(&h, Some(&head)).await,
    ];
    assert_eq!(resolved, [head.clone(), tagged.clone(), tagged, head]);
    h.close().await;
}

async fn failure(h: &Harness, name: &str) -> (axum::http::StatusCode, bytes::Bytes) {
    let Err(problem) = open(&h.server, &Principal::anonymous(), "team", name, None).await else {
        panic!("{name} opened for an anonymous caller");
    };
    let response = problem.into_response();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_dataset_fails_exactly_like_a_missing_one() {
    let (h, layout) = harness().await;
    publish(&layout, "refs/heads/main", None, b"id\n1\n").await;
    let unreadable = failure(&h, "private").await;
    let missing = failure(&h, "missing").await;
    assert_eq!(
        (unreadable.0, unreadable),
        (axum::http::StatusCode::NOT_FOUND, missing)
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn exhausted_read_capacity_is_busy() {
    let (h, layout) = harness().await;
    publish(&layout, "refs/heads/main", None, b"id\n1\n").await;
    let available = u32::try_from(h.server.admission.available_permits()).unwrap();
    let held = h
        .server
        .admission
        .clone()
        .try_acquire_many_owned(available)
        .unwrap();
    let result = open(&h.server, &Principal::local(), "team", "private", None).await;
    drop(held);
    assert!(matches!(result, Err(Problem::Busy)));
    h.close().await;
}

const SPLITS: &[u8] = br#"{"version":1,"configurations":[{"name":"default","splits":[
    {"name":"train","files":["train.jsonl"]},
    {"name":"native","files":["first.parquet","last.parquet"]},
    {"name":"broken","files":["broken.jsonl"]},
    {"name":"pending","files":["pending.csv"]},
    {"name":"metadata","files":["store.sqlite"]}
]}]}"#;

fn parquet(ids: &[i64]) -> Vec<u8> {
    parquet_with_text_column(ids, "text")
}

fn parquet_with_text_column(ids: &[i64], column: &str) -> Vec<u8> {
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    let text: Vec<_> = ids.iter().map(|id| format!("row {id}")).collect();
    let batch = RecordBatch::try_from_iter([
        ("id", Arc::new(Int64Array::from(ids.to_vec())) as ArrayRef),
        (column, Arc::new(StringArray::from(text)) as ArrayRef),
    ])
    .unwrap();
    let mut writer =
        parquet::arrow::ArrowWriter::try_new(Vec::new(), batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    writer.into_inner().unwrap()
}

struct Fixture {
    h: Harness,
    counter: Arc<CountingObjectStore>,
    repo: Arc<Repository>,
    ordinary: Vec<u8>,
    stored: Vec<u8>,
    lfs: object_store::path::Path,
}

/// A harness whose repository store counts object reads.
async fn counted() -> (Harness, Arc<CountingObjectStore>, Arc<Repository>) {
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let store = Store::new(counter.clone()).with_target_identity([7; 32]);
    let h = Harness::new_with_store(false, false, store).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    (h, counter, repo)
}

impl Fixture {
    /// Publishes one split of every state: converted, Parquet-native with a
    /// Git and an LFS file, failing, never queued, and unsupported.
    async fn new() -> Self {
        // An integer outside the f64-exact range proves values stay exact.
        Self::with_last_shard(parquet(&[3, i64::MAX])).await
    }

    async fn with_last_shard(stored: Vec<u8>) -> Self {
        let (h, counter, repo) = counted().await;
        let ordinary = parquet(&[1, 2]);
        let oid: [u8; 32] = Sha256::digest(&stored).into();
        let size = stored.len() as u64;
        let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
        lfs.put(&oid, bytes::Bytes::from(stored.clone()))
            .await
            .unwrap();
        lfs.verify_size(&oid, size).await.unwrap();
        let pointer = crab_git::LfsPointer {
            oid,
            size,
            extensions: vec![],
        }
        .serialize();
        let history = git::history_with_entries(&[
            (super::super::MANIFEST, 0o100644, SPLITS),
            (".gitattributes", 0o100644, b"last.parquet filter=lfs\n"),
            ("train.jsonl", 0o100644, b"{\"id\":1}\n{\"id\":2}\n"),
            ("first.parquet", 0o100644, &ordinary),
            ("last.parquet", 0o100644, &pointer),
            ("broken.jsonl", 0o100644, b"not json\n"),
            ("pending.csv", 0o100644, b"id\n1\n"),
            ("store.sqlite", 0o100644, b"SQLite"),
        ]);
        publish_history(
            &repo.layout,
            "refs/heads/main",
            history,
            PointerCatalog::new(),
        )
        .await;
        Self {
            lfs: lfs.object_path_for(&oid),
            h,
            counter,
            repo,
            ordinary,
            stored,
        }
    }

    async fn snapshot(&self) -> Snapshot {
        open(&self.h.server, &Principal::local(), "team", "private", None)
            .await
            .unwrap()
    }

    /// Queues and prepares the converted, native and failing splits.
    async fn prepare(&self) -> Snapshot {
        let snapshot = self.snapshot().await;
        for split in ["train", "native", "broken"] {
            snapshot
                .queue(&self.h.server, "default", split)
                .await
                .unwrap();
        }
        while super::super::index::prepare_due(&self.h.server, &self.repo)
            .await
            .unwrap()
        {}
        snapshot
    }

    /// Reads since the last reset whose path contains `fragment`.
    fn reads(&self, fragment: &str) -> Vec<ObjectReadKind> {
        self.counter
            .requests()
            .into_iter()
            .filter(|request| request.location.contains(fragment))
            .map(|request| request.kind)
            .collect()
    }
}

const ALL: Capabilities = Capabilities {
    page: true,
    search: true,
    filter: true,
    statistics: true,
};

#[tokio::test(flavor = "multi_thread")]
async fn state_reports_ready_pending_failed_and_unsupported_splits_without_data_reads() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    f.counter.reset();
    let states = snapshot.state(&f.h.server, None, None).await.unwrap();
    let names: Vec<_> = snapshot.layout()[0]
        .splits
        .iter()
        .map(|split| split.name.as_str())
        .collect();
    assert_eq!(names, ["train", "native", "broken", "pending", "metadata"]);
    assert!(
        matches!(
            states.iter().map(|entry| &entry.state).collect::<Vec<_>>().as_slice(),
            [
                SplitState::Ready(ALL),
                SplitState::Ready(ALL),
                SplitState::Failed(message),
                SplitState::Pending,
                SplitState::Unsupported(Problem::Unsupported),
            ] if message.starts_with("Invalid JSON")
        ),
        "{states:?}"
    );
    // Only the never-queued split looks for a legacy ready receipt.
    assert_eq!(
        (
            f.reads("lfs/").len(),
            f.reads("dataset-index-v2/").len(),
            f.reads("ready.json").len()
        ),
        (0, 1, 1)
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversion_maps_parquet_native_splits_to_their_data_files_in_order() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    f.counter.reset();
    let conversion = snapshot
        .conversion(&f.h.server, "default", "native")
        .await
        .unwrap();
    let files: Vec<_> = conversion
        .files
        .iter()
        .map(|file| {
            let FileSource::Data(path) = &file.source else {
                panic!("{} is not a Data_File", file.name);
            };
            (
                file.name.as_str(),
                path.as_bytes().to_vec(),
                file.sha256,
                file.bytes,
            )
        })
        .collect();
    let digest = |bytes: &[u8]| <[u8; 32]>::from(Sha256::digest(bytes));
    assert_eq!(
        files,
        [
            (
                "default/native/0000.parquet",
                b"first.parquet".to_vec(),
                digest(&f.ordinary),
                f.ordinary.len() as u64
            ),
            (
                "default/native/0001.parquet",
                b"last.parquet".to_vec(),
                digest(&f.stored),
                f.stored.len() as u64
            ),
        ]
    );
    let columns: Vec<_> = conversion
        .schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect();
    assert_eq!((conversion.rows, columns), (4, vec!["id", "text"]));
    // The LFS file costs its verified-range size check and one footer range.
    // The Git file comes from its pack.
    assert_eq!(
        f.reads(f.lfs.as_ref()),
        [ObjectReadKind::Head, ObjectReadKind::Range]
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_rejects_incompatible_shards_without_reading_rows_or_omitting_downloads() {
    let f = Fixture::with_last_shard(parquet_with_text_column(&[3], "later")).await;
    let snapshot = f.prepare().await;
    f.counter.reset();
    let server = &f.h.server;
    for result in [
        snapshot
            .page(server, "default", "native", window(2, 1))
            .await,
        snapshot.preview(server, ("default", "native")).await,
        snapshot
            .search(server, "default", "native", "row", window(0, 1))
            .await,
    ] {
        assert!(matches!(result, Err(Problem::Conversion(_))));
    }
    assert_eq!(
        snapshot
            .files(server, "default", "native")
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(f.reads("lfs/").is_empty());
    assert!(f.reads("dataset-index-v2/").is_empty());
    let states = snapshot.state(server, None, None).await.unwrap();
    assert!(matches!(
        states[1].state,
        SplitState::Ready(Capabilities {
            page: false,
            search: false,
            filter: false,
            statistics: true
        })
    ));
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversion_names_the_converted_file_with_its_recorded_sha256_and_size() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    f.counter.reset();
    let conversion = snapshot
        .conversion(&f.h.server, "default", "train")
        .await
        .unwrap();
    let footer_reads = f.reads("dataset-index-v2/");
    let [file] = conversion.files.as_slice() else {
        panic!("a converted split has one file");
    };
    let FileSource::Derived(path) = &file.source else {
        panic!("a converted split names its derived file");
    };
    let body = f.repo.store.get_with_etag(path).await.unwrap().0;
    assert_eq!(
        (
            file.name.as_str(),
            file.sha256,
            file.bytes,
            conversion.rows,
            footer_reads
        ),
        (
            "default/train/0000.parquet",
            <[u8; 32]>::from(Sha256::digest(&body)),
            body.len() as u64,
            2,
            vec![ObjectReadKind::Range]
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversion_of_an_unprepared_or_failed_split_names_its_state() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    let pending = snapshot.conversion(&f.h.server, "default", "pending").await;
    let failed = snapshot.conversion(&f.h.server, "default", "broken").await;
    assert!(
        matches!(
            (pending, failed),
            (Err(Problem::ParquetPending), Err(Problem::Conversion(message)))
                if message.starts_with("Invalid JSON")
        ),
        "unexpected conversion states"
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_admits_one_preparation_however_often_it_is_called() {
    let f = Fixture::new().await;
    let snapshot = f.snapshot().await;
    for _ in 0..2 {
        snapshot
            .queue(&f.h.server, "default", "pending")
            .await
            .unwrap();
    }
    let index = super::super::index::prepare_due;
    let runs = [
        index(&f.h.server, &f.repo).await.unwrap(),
        index(&f.h.server, &f.repo).await.unwrap(),
    ];
    snapshot
        .queue(&f.h.server, "default", "pending")
        .await
        .unwrap();
    let rerun = index(&f.h.server, &f.repo).await.unwrap();
    let unsupported = snapshot.queue(&f.h.server, "default", "metadata").await;
    let states = snapshot.state(&f.h.server, None, None).await.unwrap();
    assert!(
        matches!(
            (runs, rerun, unsupported, &states[3].state),
            (
                [true, false],
                false,
                Err(Problem::Unsupported),
                SplitState::Ready(ALL)
            )
        ),
        "{states:?}"
    );
    f.h.close().await;
}

const fn window(offset: u64, length: usize) -> Window {
    Window { offset, length }
}

/// Each result's Split row index and `id`, and the total.
fn hits(page: &Page) -> (Vec<(u64, Value)>, u64) {
    let rows = page
        .rows
        .iter()
        .map(|row| (row.row_idx, row.row["id"].clone()))
        .collect();
    (rows, page.total)
}

#[tokio::test(flavor = "multi_thread")]
async fn page_windows_tile_the_split_and_keep_64_bit_integers_exact() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    let mut pages = Vec::new();
    for w in [window(0, 3), window(3, 100), window(9, 1)] {
        let page = snapshot
            .page(&f.h.server, "default", "native", w)
            .await
            .unwrap();
        pages.push(hits(&page));
    }
    assert_eq!(
        pages,
        [
            (vec![(0, json!(1)), (1, json!(2)), (2, json!(3))], 4),
            (vec![(3, json!(i64::MAX))], 4),
            (vec![], 4),
        ]
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn converted_page_reads_one_footer_and_loads_the_page_index_once() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    let read = async || {
        f.counter.reset();
        let page = snapshot
            .page(&f.h.server, "default", "train", window(0, 100))
            .await
            .unwrap();
        (
            hits(&page),
            f.reads("dataset-index-v2/"),
            f.counter.counts(),
        )
    };
    let (first, first_reads, first_counts) = read().await;
    let (_, repeated_reads, _) = read().await;
    eprintln!("converted page object reads: {first_counts:?}");
    assert_eq!(
        (first, first_reads, repeated_reads),
        (
            (vec![(0, json!(1)), (1, json!(2))], 2),
            vec![ObjectReadKind::Range, ObjectReadKind::Full],
            vec![ObjectReadKind::Range]
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search_counts_every_match_and_windows_them_in_row_order() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    let search = async |query, w| {
        snapshot
            .search(&f.h.server, "default", "native", query, w)
            .await
            .map(|page| hits(&page))
    };
    let every = search("ROW", window(1, 2)).await.unwrap();
    let one = search("w 9223", window(0, 100)).await.unwrap();
    let short = search("ro", window(0, 1)).await;
    assert!(
        every == (vec![(1, json!(2)), (2, json!(3))], 4)
            && one == (vec![(3, json!(i64::MAX))], 1)
            && matches!(short, Err(Problem::Api(_))),
        "{every:?} {one:?}"
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn filter_applies_predicates_and_order_before_the_window() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    let filter = async |predicate, order, w| {
        let filter = Filter {
            predicate: Some(predicate),
            order,
        };
        snapshot
            .filter(&f.h.server, "default", "native", &filter, w)
            .await
            .map(|page| hits(&page))
    };
    let sorted = filter(
        lit(1i64)
            .lt(col("id"))
            .and(col("text").not_eq(lit("row 3"))),
        vec![SortExpr::new(col("id"), false, true)],
        window(0, 100),
    )
    .await
    .unwrap();
    let unsorted = filter(col("id").gt_eq(lit(2i64)), vec![], window(1, 2))
        .await
        .unwrap();
    let either = filter(
        col("id").eq(lit(1i64)).or(col("id").eq(lit(2i64))),
        vec![],
        window(0, 1),
    )
    .await
    .unwrap();
    let excluded = filter(
        col("id")
            .in_list(vec![lit(2i64), lit(i64::MAX)], true)
            .and(col("text").like(lit("row%"))),
        vec![SortExpr::new(col("text"), false, false)],
        window(0, 100),
    )
    .await
    .unwrap();
    assert!(
        sorted == (vec![(3, json!(i64::MAX)), (1, json!(2))], 2)
            && unsorted == (vec![(2, json!(3)), (3, json!(i64::MAX))], 3)
            && either == (vec![(0, json!(1))], 2)
            && excluded == (vec![(2, json!(3)), (0, json!(1))], 2),
        "{sorted:?} {unsorted:?} {either:?} {excluded:?}"
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn statistics_read_the_complete_profile_with_one_get() {
    let f = Fixture::new().await;
    let snapshot = f.prepare().await;
    f.counter.reset();
    let stats = snapshot
        .statistics(&f.h.server, "default", "native")
        .await
        .unwrap();
    let names: Vec<_> = stats.columns.iter().map(|c| c["name"].clone()).collect();
    let max = stats
        .columns
        .iter()
        .find(|c| c["name"] == "id")
        .map(|c| c["numeric"]["max"].clone());
    assert_eq!(
        (
            stats.rows,
            stats.partial,
            names,
            max,
            f.reads("dataset-index-v2/"),
            f.counter.counts().body_requests()
        ),
        (
            4,
            false,
            vec![json!("id"), json!("text")],
            Some(json!(i64::MAX.to_string())),
            vec![ObjectReadKind::Full],
            1
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn counting_scans_past_the_interactive_budget_fail_but_row_pages_do_not() {
    let (h, counter, repo) = counted().await;
    // 49 files of 2,100 rows exceed 100,000 rows, so the split gets a
    // columnar index with more file indexes than a counting scan may read.
    let files: Vec<_> = (0..49).map(|i| format!("part-{i:02}.parquet")).collect();
    let manifest = json!({"version": 1, "configurations": [
        {"name": "default", "splits": [{"name": "train", "files": files}]}
    ]})
    .to_string();
    let body = parquet(&(0..2100).collect::<Vec<_>>());
    let mut entries = vec![(super::super::MANIFEST, 0o100644, manifest.as_bytes())];
    entries.extend(
        files
            .iter()
            .map(|f| (f.as_str(), 0o100644, body.as_slice())),
    );
    let history = git::history_with_entries(&entries);
    publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let snapshot = open(&h.server, &Principal::local(), "team", "private", None)
        .await
        .unwrap();
    snapshot.queue(&h.server, "default", "train").await.unwrap();
    while super::super::index::prepare_due(&h.server, &repo)
        .await
        .unwrap()
    {}
    counter.reset();
    let filter = Filter {
        predicate: Some(col("id").gt_eq(lit(0i64))),
        order: vec![],
    };
    let refused = snapshot
        .filter(&h.server, "default", "train", &filter, window(0, 10))
        .await;
    let refused_reads = counter.counts();
    let states = snapshot.state(&h.server, None, None).await.unwrap();
    assert!(matches!(
        states
            .iter()
            .map(|entry| &entry.state)
            .collect::<Vec<_>>()
            .as_slice(),
        [SplitState::Ready(Capabilities {
            page: true,
            search: false,
            filter: false,
            ..
        })]
    ));
    counter.reset();
    let page = snapshot
        .page(&h.server, "default", "train", window(2099, 2))
        .await
        .map(|page| hits(&page));
    eprintln!(
        "refused filter reads: {refused_reads:?}, page reads: {:?}",
        counter.counts()
    );
    assert!(
        matches!(refused, Err(Problem::Budget))
            && matches!(&page, Ok(page) if *page == (vec![(2099, json!(2099)), (2100, json!(0))], 102_900)),
        "{page:?}"
    );
    h.close().await;
}
