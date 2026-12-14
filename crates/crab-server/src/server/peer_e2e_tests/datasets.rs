use super::*;
use crate::tests::auth_state::{DelayedAuth, PausedGet};
use crate::{
    api::datasets,
    cells::{
        Address,
        repository::dataset_jobs::{Admit, Due, Get, Receipt, Scope, Split, Status, Target},
    },
    tests::{git, xet::publish_history},
};
use arrow_array::{Int64Array, RecordBatch};
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::Store;
use parquet::{arrow::ArrowWriter, file::properties::WriterProperties};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

const FILES: i64 = 12;
const FILE_ROWS: i64 = 400_000;
const ROWS: i64 = FILES * FILE_ROWS;

async fn publish(repo: &crate::repository::Repository) -> (String, object_store::path::Path) {
    let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
    let mut first = None;
    let mut pointers = Vec::new();
    for i in 0..FILES {
        let start = i * FILE_ROWS;
        let batch = RecordBatch::try_from_iter([(
            "id",
            Arc::new(Int64Array::from_iter_values(start..start + FILE_ROWS))
                as arrow_array::ArrayRef,
        )])
        .unwrap();
        let props = WriterProperties::builder()
            .set_dictionary_enabled(false)
            .set_max_row_group_row_count(Some(20_000))
            .build();
        let mut writer = ArrowWriter::try_new(Vec::new(), batch.schema(), Some(props)).unwrap();
        writer.write(&batch).unwrap();
        let body = writer.into_inner().unwrap();
        let size = body.len() as u64;
        let oid = Sha256::digest(&body).into();
        first.get_or_insert_with(|| lfs.object_path_for(&oid));
        lfs.put(&oid, body.into()).await.unwrap();
        lfs.verify_size(&oid, size).await.unwrap();
        let pointer = crab_git::LfsPointer {
            oid,
            size,
            extensions: Vec::new(),
        }
        .serialize();
        pointers.push((format!("part-{i}.parquet"), pointer));
    }
    let shards = pointers
        .iter()
        .map(|(path, _)| json!({"path":path}))
        .collect::<Vec<_>>();
    let page = serde_json::to_vec(&json!({"version":1,"shards":shards})).unwrap();
    let manifest = br#"{"version":2,"configurations":[{"name":"default","splits":[
        {"name":"train","format":"parquet","schema":"schema.json","inventory":"inventory.json"}
    ]}]}"#;
    let schema = br#"{"version":1,"equality":1,"fields":[
        {"name":"id","id":1,"type":"int64","nullable":false,"source":["id"]}
    ]}"#;
    let mut files: Vec<(&str, u32, &[u8])> = vec![
        ("crab-datasets.json", 0o100644, manifest),
        ("schema.json", 0o100644, schema),
        (
            "inventory.json",
            0o100644,
            br#"{"version":1,"pages":["page.json"]}"#,
        ),
        ("page.json", 0o100644, &page),
        (".gitattributes", 0o100644, b"*.parquet filter=lfs\n"),
    ];
    files.extend(
        pointers
            .iter()
            .map(|(name, body)| (name.as_str(), 0o100644, body.as_slice())),
    );
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        git::history_with_entries(&files),
        PointerCatalog::new(),
    )
    .await;
    (commit, first.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
#[ignore = "three local Fleet nodes and the matching debug SQL worker"]
async fn three_replicas_prepare_and_scan_an_entire_split() {
    let local = tempfile::tempdir().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
    let files = crate::tests::tls::IdentityFiles::generate();
    let store = Arc::new(DelayedAuth::default());
    let root = crate::storage_root::StorageRoot::memory(
        Store::new(store.clone()).with_target_identity([7; 32]),
        "datasets",
    );
    let mut hosts = Vec::new();
    for name in ["dataset-one", "dataset-two", "dataset-three"] {
        hosts.push(
            Host::start_with_catalog(
                local.path(),
                name,
                &files,
                (bucket.clone(), bucket.clone()),
                crate::CellDurabilityMode::Fleet,
                Some(root.clone()),
            )
            .await,
        );
    }
    let servers: Vec<_> = hosts
        .iter()
        .map(|h| h.server.as_ref().unwrap().clone())
        .collect();
    let catalog = servers[0].catalog().unwrap();
    let record = catalog
        .create_repository(
            "team".into(),
            "trips".into(),
            "team/trips".into(),
            "main".into(),
            String::new(),
            Vec::new(),
        )
        .await
        .unwrap();
    catalog.initialize_repository(record.id).await.unwrap();
    hosts[0]
        .cells
        .client
        .initialize(Address::Directory)
        .await
        .unwrap();
    for server in &servers {
        server
            .install_catalog(catalog.load().await.unwrap().0)
            .await
            .unwrap();
    }
    let repo = servers[0].repositories.by_id(record.id).unwrap();
    let (commit, path) = publish(&repo).await;
    let scope = Scope {
        repository: repo.id,
        ownership_epoch: repo.ownership_epoch,
        placement_generation: repo.identity.placement_generation(),
    };
    let target = Target {
        scope,
        split: Split {
            commit: commit.clone(),
            config: "default".into(),
            split: "train".into(),
        },
    };
    let cell = hosts[0].cells.client.repository(record.id).unwrap();
    assert!(
        cell.client
            .command::<Admit>(
                cell.target,
                crate::app::mutation_identity().unwrap(),
                target.clone()
            )
            .await
            .unwrap()
            .output
    );
    // Hold the coordinator's first LFS read until both claims are durable.
    // A fast local store could otherwise finish before the dispatchers poll.
    let (entered, paused) = tokio::sync::oneshot::channel();
    let (resume, release) = tokio::sync::oneshot::channel();
    *store.next_get.lock().unwrap() = Some(PausedGet {
        path,
        entered,
        release,
    });
    let mut workers = vec![tokio::spawn(datasets::run(servers[0].clone()))];
    tokio::time::timeout(Duration::from_secs(30), paused)
        .await
        .unwrap()
        .unwrap();
    let due = || cell.client.query::<Due>(cell.target, None, scope);
    let offer = due().await.unwrap().output.unwrap().offer.unwrap();
    assert_eq!(offer.batches.len(), 2);
    workers.extend(
        servers[1..]
            .iter()
            .map(|s| tokio::spawn(datasets::run(s.clone()))),
    );
    tokio::time::timeout(Duration::from_secs(12), async {
        while due().await.unwrap().output.is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(Status::Complete(receipt)) = cell
                .client
                .query::<Get>(cell.target, None, target.clone())
                .await
                .unwrap()
                .output
            {
                assert!(
                    matches!(receipt, Receipt::Sharded { rows, .. } if rows == ROWS as u64),
                    "{}",
                    serde_json::to_string(&receipt).unwrap()
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    for (index, server) in servers.iter().enumerate() {
        let report = server.metrics.render(Default::default());
        for (method, expected) in [("head", 4), ("range", 88)] {
            let line = report
                .lines()
                .find(|line| {
                    line.starts_with("crab_dataset_storage_requests_total{")
                        && line.contains("stage=\"prepare\"")
                        && line.contains(&format!("method=\"{method}\""))
                })
                .unwrap();
            eprintln!("replica {index} {line}");
            assert_eq!(
                line.split_whitespace()
                    .nth(1)
                    .unwrap()
                    .parse::<u64>()
                    .unwrap(),
                expected
            );
        }
    }
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(90))
        .build()
        .unwrap();
    let base = format!("{}/api/repos/team/trips/datasets", hosts[2].origin);
    let selector = format!("rev={commit}&config=default&split=train");
    let query = "SELECT count(*) AS n, max(id) AS highest, sum(id) AS total FROM data";
    let url = format!("{base}/sql?{selector}&query={}", urlencoding::encode(query));
    let full = http.get(format!("{url}&scan=full")).send().await.unwrap();
    let status = full.status();
    let reads = full
        .headers()
        .get("crab-dataset-storage")
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = full.text().await.unwrap();
    assert!(status.is_success(), "{status} {body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    eprintln!("whole split status={status} {reads} result={result}");
    assert_eq!(
        result["rows"],
        json!([{"n":ROWS.to_string(),"highest":(ROWS-1).to_string(),"total":(ROWS*(ROWS-1)/2).to_string()}])
    );
    assert!(reads.contains("head=12, range=240,"));
    assert!(
        reads
            .split("bytes=")
            .nth(1)
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 32 << 20
    );
    let preview = http.get(url).send().await.unwrap();
    assert_eq!(preview.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let error: Value = preview.json().await.unwrap();
    assert!(error.get("rows").is_none());
    for offset in [4 * FILE_ROWS - 1, 8 * FILE_ROWS - 1] {
        let response = http
            .get(format!("{base}/rows?{selector}&offset={offset}&length=2"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let page: Value = response.json().await.unwrap();
        assert_eq!(page["rows"][0]["row"]["id"], offset.to_string());
        assert_eq!(page["rows"][1]["row"]["id"], (offset + 1).to_string());
    }
    // Restart the dispatchers together so every replica discovers the same
    // pending request. Each must acquire a distinct lane through its own Cell client.
    for worker in workers.drain(..) {
        worker.abort();
        let _ = worker.await;
    }
    let ranges = |server: &crate::server::Server| -> u64 {
        let metrics = server.metrics.render(Default::default());
        let line = metrics
            .lines()
            .find(|l| {
                l.starts_with("crab_dataset_storage_requests_total{")
                    && l.contains(r#"stage="page""#)
                    && l.contains(r#"method="range""#)
            })
            .unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    };
    for server in &servers {
        server.dataset_indexes.evict_for_qualification().await;
    }
    let before = servers.iter().map(|s| ranges(s)).collect::<Vec<_>>();
    let id = Uuid::now_v7();
    let request =
        json!({"request_id":id,"query":query,"rev":commit,"config":"default","split":"train"});
    let submit = || {
        http.post(format!("{base}/queries"))
            .header("x-crab-repository-id", record.id.to_string())
            .json(&request)
            .send()
    };
    let response = submit().await.unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::ACCEPTED, "{body}");
    let job = format!("{base}/queries/{id}");
    workers.extend(
        servers
            .iter()
            .map(|s| tokio::spawn(datasets::run(s.clone()))),
    );
    let answer = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let view: Value = http
                .get(&job)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            if view["state"] != "running" {
                break view;
            }
            assert!(view["rows"].is_null());
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    eprintln!("distributed query {answer}");
    assert_eq!(answer["rows"], result["rows"]);
    assert_eq!(answer["checkpoints"], 6);
    let deltas = servers
        .iter()
        .zip(before)
        .map(|(s, n)| ranges(s) - n)
        .collect::<Vec<_>>();
    eprintln!("distributed query range GETs {deltas:?}");
    // The dispatchers can steal the remaining 16 groups of another lane.
    assert!(deltas.iter().all(|n| *n >= 64));
    assert_eq!(deltas.iter().sum::<u64>(), 240);
    assert_eq!(
        submit().await.unwrap().status(),
        reqwest::StatusCode::ACCEPTED
    );
    let replay: Value = http.get(&job).send().await.unwrap().json().await.unwrap();
    assert_eq!(replay, answer);
    for server in &servers {
        server.cancellation.cancel();
    }
    for worker in workers {
        worker.await.unwrap().unwrap();
    }
    for host in hosts {
        host.stop(ShutdownMode::Preserve).await;
    }
}
