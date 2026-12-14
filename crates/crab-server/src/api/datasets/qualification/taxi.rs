use super::*;
use crab_storage::test_support::ObjectReadKind;
use futures_util::future::join_all;

const ROW_COUNT: u64 = 432_101_963;
const COLUMN: &[u8] = br#"{"version":1,"equality":1,"fields":[
  {"id":1,"name":"payment_type","type":"int64","nullable":true,"source":["payment_type"]},
  {"id":2,"name":"distance","type":"float64","nullable":true,"source":["trip_distance"]}
]}"#;
const SHARDED: &[u8] = br#"{"version":2,"configurations":[{"name":"default","splits":[
  {"name":"train","format":"parquet","schema":"schema.json","inventory":"inventory.json"}
]}]}"#;

fn reads(store: &CountingObjectStore, start: Instant) -> Value {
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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the NYC yellow taxi Git LFS checkout and loopback dataset runner"]
async fn rustfs_taxi() {
    let workspace = PathBuf::from(std::env::var_os("CRAB_DATASET_QUALIFICATION_DIR").unwrap());
    let directory = PathBuf::from(std::env::var_os("CRAB_DATASET_TAXI_DIR").unwrap());
    let inventory: Value =
        serde_json::from_reader(File::open(directory.join("inventory.json")).unwrap()).unwrap();
    let sources = inventory["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 48);
    let counter = Arc::new(CountingObjectStore::new(Arc::clone(
        rustfs_store("taxi").inner(),
    )));
    let store = Store::new(counter.clone()).with_target_identity([7; 32]);
    let h = Harness::new_with_store(false, false, store).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
    let mut digest = Sha256::new();
    let mut files = Vec::new();
    let mut stored = 0u64;
    for (i, entry) in sources.iter().enumerate() {
        let name = format!(
            "yellow_tripdata_{}-{:02}.parquet",
            2016 + i / 12,
            i % 12 + 1
        );
        assert_eq!(entry["path"], format!("data/{name}"));
        let oid: [u8; 32] = crate::api::decode_hex(entry["sha256"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        digest.update(oid);
        let size = entry["bytes"].as_u64().unwrap();
        stored += size;
        let pointer = crab_git::LfsPointer {
            oid,
            size,
            extensions: vec![],
        }
        .serialize();
        files.push((name, oid, size, pointer));
    }
    let fingerprint = format!("{:x}", digest.finalize());
    assert_eq!(
        fingerprint,
        "35d4194d49b94cc6a84eb0b006f5474753879c52649a38c3123863b3902009d3"
    );
    assert_eq!(stored, 6_135_700_517);
    let started = Instant::now();
    for (name, oid, size, _) in &files {
        lfs.put_stream_with_size(oid, Some(*size), &directory.join("data").join(name))
            .await
            .unwrap();
        lfs.verify_size(oid, *size).await.unwrap();
        eprintln!("Verified {name}");
    }
    let ingest = started.elapsed();
    counter.meter_prefix(object_store::path::Path::from(format!(
        "{}/lfs/objects",
        repo.config.prefix.trim_matches('/')
    )));
    let page = serde_json::to_vec(&json!({
        "version":1,"shards":files.iter().map(|(path,..)| json!({"path":path})).collect::<Vec<_>>()
    }))
    .unwrap();
    let mut entries = vec![
        (super::super::MANIFEST, 0o100644, SHARDED),
        ("schema.json", 0o100644, COLUMN),
        (".gitattributes", 0o100644, b"*.parquet filter=lfs\n"),
        (
            "inventory.json",
            0o100644,
            br#"{"version":1,"pages":["page.json"]}"#,
        ),
        ("page.json", 0o100644, page.as_slice()),
    ];
    entries.extend(
        files
            .iter()
            .map(|(path, _, _, pointer)| (path.as_str(), 0o100644, pointer.as_slice())),
    );
    let mut evidence = json!({"fixture":"nyc-yellow-2016-2019","source_sha256":fingerprint,
        "stored_source_bytes":stored,"rows":ROW_COUNT,"shards":files.len(),"ingest_ns":ingest.as_nanos()});
    let counts = json!([
        {"payment_type":0,"n":502827},{"payment_type":1,"n":294424268},
        {"payment_type":2,"n":134348174},{"payment_type":3,"n":2130878},
        {"payment_type":4,"n":695766},{"payment_type":5,"n":50}
    ]);
    for (stage, reference) in [("build", "refs/heads/main"), ("reuse", "refs/heads/docs")] {
        let commit = publish_history(
            &repo.layout,
            reference,
            git::history_with_entries(&entries),
            PointerCatalog::new(),
        )
        .await;
        // Direct capsule publication bypasses receive-pack. Apply its normal
        // invalidation before asking the HTTP API for the newly reachable commit.
        repo.invalidate().await;
        let selector = format!("rev={commit}&config=default&split=train");
        super::super::tests::request_preparation(&h, ROOT, &selector, &cookie)
            .await
            .error_for_status()
            .unwrap();
        let cache = &h.server.dataset_indexes.sharded;
        cache.evict_for_qualification().await;
        counter.reset();
        let start = Instant::now();
        assert!(
            super::super::index::prepare_due(&h.server, &repo)
                .await
                .unwrap()
        );
        evidence[stage] = reads(&counter, start);
        evidence[stage]["commit"] = json!(commit);
        eprintln!("{stage} {}", evidence[stage]);
        let status = h.json(&format!("{ROOT}/index?{selector}"), &cookie).await;
        assert_eq!(status["rows"], ROW_COUNT, "{status}");
        counter.reset();
        let sql = format!(
            "{ROOT}/sql?{selector}&query=SELECT+payment_type,count(*)+AS+n+FROM+data+GROUP+BY+payment_type"
        );
        let result = h.json(&sql, &cookie).await;
        assert_eq!(result["rows"], counts);
        assert_eq!(counter.metered_response_bytes(), 0);
        evidence["counts"] = result["rows"].clone();
        if stage == "reuse" {
            assert_eq!(evidence[stage]["source_ranges"], 0);
            assert_eq!(evidence[stage]["source_heads"], 0);
            break;
        }
        assert_eq!(evidence[stage]["source_ranges"], 144);
        assert_eq!(evidence[stage]["source_heads"], 48);
        let url = format!(
            "{ROOT}/rows?{selector}&offset={}&length=1&columns=1",
            ROW_COUNT - 1
        );
        for (label, readers) in [("cold", 1), ("warm", 1), ("concurrent", 8)] {
            if label != "warm" {
                cache.evict_for_qualification().await;
            }
            counter.reset();
            let start = Instant::now();
            let pages = join_all((0..readers).map(|_| h.json(&url, &cookie))).await;
            evidence[label] = reads(&counter, start);
            evidence[label]["readers"] = json!(pages.len());
            eprintln!("{label} {}", evidence[label]);
            for response in pages {
                assert_eq!(response["commit"], commit);
                assert_eq!(
                    response["rows"],
                    json!([{"row_idx":ROW_COUNT-1,"row":{"payment_type":"0"}}])
                );
            }
            assert_eq!(
                evidence[label]["dataset_reads"],
                if label == "warm" { 0 } else { 7 }
            );
        }
        // A metadata-only Git change must not require any original object body.
        entries.push(("README.md", 0o100644, b"New revision"));
        for (_, oid, _, _) in &files {
            counter.block_body_reads_for(&lfs.object_path_for(oid));
        }
    }
    h.close().await;
    std::fs::write(
        workspace.join("observations.json"),
        serde_json::to_vec_pretty(&evidence).unwrap(),
    )
    .unwrap();
}
