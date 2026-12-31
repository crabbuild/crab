use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::{
    Store,
    test_support::{CountingObjectStore, ObjectReadKind},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::tests::{
    git,
    http::{Harness, rustfs_store},
    xet::publish_history,
};

mod lance;
mod physical;
mod pilot;
mod taxi;

const ROWS: u64 = 32_768;
const SERIAL: u64 = 9_007_199_254_740_993;
const ROOT: &str = "/api/repos/team/private/datasets";
const WIDTH: u64 = 512;
const FIXTURE: &str = "nested-jsonl-v1";
const MANIFEST: &[u8] = br#"{"version":1,"configurations":[{"name":"default","splits":[{"name":"train","files":["train.jsonl"]}]}]}"#;

fn expected_row(id: u64) -> Value {
    let samples: Vec<_> = (0..WIDTH)
        .map(|column| 100_000 + (id * 257 + column * 739) % 900_000)
        .collect();
    let mut row = json!({
        "id": id,
        "serial": SERIAL + id,
        "label": if id.is_multiple_of(3) { "alpha" } else { "beta" },
        "description": if id == ROWS - 1 { "rare-needle" } else { "common" },
        "samples": samples,
    });
    if id.is_multiple_of(2) {
        row["optional"] = Value::Null;
    }
    row
}

fn write_fixture(path: &Path) -> ([u8; 32], u64) {
    let mut output = BufWriter::new(File::create(path).unwrap());
    for id in 0..ROWS {
        serde_json::to_writer(&mut output, &expected_row(id)).unwrap();
        output.write_all(b"\n").unwrap();
    }
    output.flush().unwrap();
    let size = output.get_ref().metadata().unwrap().len();
    let mut source = BufReader::new(File::open(path).unwrap());
    let mut hash = Sha256::new();
    assert_eq!(std::io::copy(&mut source, &mut hash).unwrap(), size);
    (hash.finalize().into(), size)
}

fn shard_reads(store: &CountingObjectStore, start: Instant) -> Value {
    let mut result = observation(store, start.elapsed());
    let requests = store.requests();
    let source = |kind| {
        requests
            .iter()
            .filter(|request| request.location.contains("lfs/objects/") && request.kind == kind)
            .count()
    };
    assert_eq!(
        source(ObjectReadKind::Full),
        0,
        "a verified shard was downloaded"
    );
    result["source_ranges"] = json!(source(ObjectReadKind::Range));
    result["source_heads"] = json!(source(ObjectReadKind::Head));
    result["source_bytes"] = json!(store.metered_response_bytes());
    result["dataset_reads"] = json!(
        requests
            .iter()
            .filter(|request| {
                request.location.contains("lfs/") || request.location.contains("dataset-shards-v1/")
            })
            .count()
    );
    result
}

fn observation(store: &CountingObjectStore, elapsed: Duration) -> Value {
    let reads = store.counts();
    json!({
        "duration_ns": elapsed.as_nanos(),
        "metadata_requests": reads.heads,
        "body_requests": reads.body_requests(),
        "range_requests": reads.ranges,
        "object_response_bytes": store.response_bytes(),
    })
}

async fn page(
    h: &Harness,
    store: &CountingObjectStore,
    cookie: &str,
    route: &str,
    query: &str,
    commit: &str,
    expected: &[u64],
    continuation: Option<u64>,
) -> Value {
    store.reset();
    let start = Instant::now();
    let response = h.json(&format!("{ROOT}/{route}?{query}"), cookie).await;
    let evidence = observation(store, start.elapsed());
    assert_eq!(response["commit"], commit);
    assert_eq!(response["config"], "default");
    assert_eq!(response["split"], "train");
    assert_eq!(response["next_offset"], json!(continuation));
    assert_eq!(
        response["rows"],
        json!(
            expected
                .iter()
                .map(|&id| json!({"row_idx": id, "row": expected_row(id)}))
                .collect::<Vec<_>>()
        )
    );
    evidence
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "100 MiB RustFS dataset baseline, invoked by the dataset qualification runner"]
async fn rustfs_dataset_baseline() {
    let workspace = PathBuf::from(std::env::var_os("CRAB_DATASET_QUALIFICATION_DIR").unwrap());
    assert!(workspace.is_absolute() && workspace.is_dir());
    let counter = Arc::new(CountingObjectStore::new(Arc::clone(
        rustfs_store("dataset-scale").inner(),
    )));
    let h = Harness::new_with_store(false, false, Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let source = workspace.join("train.jsonl");
    let (digest, size) = write_fixture(&source);
    assert!((100 * 1024 * 1024..=384 * 1024 * 1024).contains(&size));
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix)
        .put_stream_with_size(&digest, Some(size), &source)
        .await
        .unwrap();
    let pointer = crab_git::LfsPointer {
        oid: digest,
        size,
        extensions: Vec::new(),
    }
    .serialize();
    let history = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, MANIFEST),
        (".gitattributes", 0o100644, b"train.jsonl filter=lfs\n"),
        ("train.jsonl", 0o100644, &pointer),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let selectors = format!("rev={commit}&config=default&split=train");
    counter.reset();
    let started = Instant::now();
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    super::tests::request_preparation(&h, ROOT, &selectors, &cookie)
        .await
        .error_for_status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(310), async {
        loop {
            let response = h
                .http
                .get(format!("{}{ROOT}/index?{selectors}", h.origin))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap();
            if response.status() == reqwest::StatusCode::ACCEPTED {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            let status: Value = response.error_for_status().unwrap().json().await.unwrap();
            let bytes = status["converted_bytes"].as_u64().unwrap();
            assert!(bytes > 0);
            assert_eq!(
                status,
                json!({"state": "ready", "commit": commit, "rows": ROWS,
                       "converted_parquet": true, "converted_bytes": bytes})
            );
            break;
        }
    })
    .await
    .unwrap();
    let build = observation(&counter, started.elapsed());

    let first = format!("{selectors}&length=2");
    let cold_first = page(
        &h,
        &counter,
        &cookie,
        "rows",
        &first,
        &commit,
        &[0, 1],
        Some(2),
    )
    .await;
    let warm_first = page(
        &h,
        &counter,
        &cookie,
        "rows",
        &first,
        &commit,
        &[0, 1],
        Some(2),
    )
    .await;
    let deep = format!("{selectors}&offset={}&length=2", ROWS - 2);
    let warm_deep = page(
        &h,
        &counter,
        &cookie,
        "rows",
        &deep,
        &commit,
        &[ROWS - 2, ROWS - 1],
        None,
    )
    .await;
    let filter = format!("{selectors}&column=id&op=eq&value={}&length=2", ROWS / 2);
    let warm_filter = page(
        &h,
        &counter,
        &cookie,
        "filter",
        &filter,
        &commit,
        &[ROWS / 2],
        None,
    )
    .await;
    let search = format!("{selectors}&column=description&query=rare-needle&length=2");
    let warm_search = page(
        &h,
        &counter,
        &cookie,
        "search",
        &search,
        &commit,
        &[ROWS - 1],
        None,
    )
    .await;
    counter.reset();
    let started = Instant::now();
    let profile = h
        .json(&format!("{ROOT}/profile?{selectors}"), &cookie)
        .await;
    let profile_io = observation(&counter, started.elapsed());
    assert_eq!(profile["rows"], ROWS);
    let columns = profile["columns"].as_array().unwrap();
    let find = |name: &str| {
        columns
            .iter()
            .find(|column| column["name"] == name)
            .unwrap()
    };
    assert_eq!(
        find("serial")["numeric"]["max"],
        (SERIAL + ROWS - 1).to_string()
    );
    assert_eq!(find("optional")["nulls"], ROWS / 2);
    assert_eq!(find("optional")["absent"], ROWS / 2);
    assert_eq!(find("samples")["types"]["array"], ROWS);
    assert_eq!(find("label")["categories"][1]["count"], ROWS.div_ceil(3));

    h.close().await;
    worker.await.unwrap().unwrap();
    let report = json!({
        "fixture": FIXTURE,
        "stored_source_bytes": size,
        "decoded_fixture_bytes": size,
        "source_sha256": super::representation::encode_hex(&digest),
        "ordered_expected_rows_sha256": super::representation::encode_hex(&Sha256::digest(serde_json::to_vec(&[expected_row(0), expected_row(1), expected_row(ROWS / 2), expected_row(ROWS - 2), expected_row(ROWS - 1)]).unwrap())),
        "rows": ROWS,
        "commit": commit,
        "shards": [size],
        "operations": {
            "build": build, "cold_first": cold_first, "warm_first": warm_first, "warm_deep": warm_deep,
            "warm_filter": warm_filter, "warm_search": warm_search, "profile": profile_io,
        }
    });
    serde_json::to_writer(
        File::create(workspace.join("observations.json")).unwrap(),
        &report,
    )
    .unwrap();
}
