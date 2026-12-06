use std::collections::{BTreeMap, HashSet};

use bytes::Bytes;
use crab_storage::StoreLayout;
use crab_storage::test_support::ObjectReadKind;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use parquet::{
    basic::Compression,
    data_type::{BoolType, ByteArray, ByteArrayType, Int64Type},
    file::{properties::WriterProperties, writer::SerializedFileWriter},
    schema::parser::parse_message_type,
};

use super::*;
use crate::{api::dataset_timing::ReadTiming, tests::xet::stage_native_file};

mod traffic;

const PILOT_MANIFEST: &[u8] = br#"{"version":2,"configurations":[{"name":"default","splits":[{"name":"train","format":"parquet","schema":"schema.json","inventory":"inventory.json"}]}]}"#;
const SCHEMA: &[u8] = br#"{"version":1,"equality":1,"fields":[{"id":1,"name":"key","type":"int64","nullable":false,"source":["key"]},{"id":2,"name":"label","type":"utf8","nullable":false,"source":["label"]},{"id":3,"name":"group","type":"int64","nullable":false,"source":["group"]},{"id":4,"name":"active","type":"boolean","nullable":false,"source":["active"]}]}"#;
const GROUP_ROWS: u64 = 1024;
const GROUPS: u64 = 4;
const SHARD_ROWS: u64 = GROUP_ROWS * GROUPS;
const FIXTURE_STAGING_WORKERS: usize = 3;
const READERS: usize = 32;
const PAGE_ROWS: u64 = 25;
const START_KEY: u64 = SERIAL;
const TIMED_PHASES: [&str; ReadTiming::NAMES.len()] = ReadTiming::NAMES;
const COLD_CACHE_POLICY: &str = "dataset metadata, retained projections, and verified range caches evicted before each cold solo request and wave; RustFS and Git caches retained";

struct Scale {
    shards: usize,
    payload: usize,
    name: &'static str,
}

impl Scale {
    fn current() -> Self {
        match std::env::var("CRAB_DATASET_QUALIFICATION_TIER")
            .unwrap()
            .as_str()
        {
            "gb" => Self {
                shards: 40,
                payload: 64 * 1024,
                name: "wide-parquet-v1-10gib",
            },
            "sharded-smoke" => Self {
                shards: 5,
                payload: 4096,
                name: "wide-parquet-v1-smoke",
            },
            _ => panic!("unknown sharded qualification tier"),
        }
    }

    fn rows(&self) -> u64 {
        self.shards as u64 * SHARD_ROWS
    }
}

fn key(row: u64) -> u64 {
    START_KEY + row - u64::from(row > 0 && row.is_multiple_of(GROUP_ROWS))
}

fn label(row: u64, version: u8) -> String {
    format!("shard-{}-v{version}", row / SHARD_ROWS)
}

fn oracle(rows: impl IntoIterator<Item = u64>, version: u8) -> Value {
    json!(
        rows.into_iter()
            .map(|row| json!({
                "row_idx": row,
                "row": {
                    "key": key(row).to_string(),
                    "label": label(row, version),
                    "group": (row / GROUP_ROWS).to_string(),
                    "active": row.is_multiple_of(2),
                }
            }))
            .collect::<Vec<_>>()
    )
}

fn fixture(path: &Path, shard: usize, payload: usize, version: u8) -> (u64, [u8; 32]) {
    let schema = parse_message_type(
        "message dataset { REQUIRED INT64 key; REQUIRED BINARY label (UTF8);
         REQUIRED INT64 group; REQUIRED BOOLEAN active; REQUIRED BINARY payload; }",
    )
    .unwrap();
    let properties = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .set_dictionary_enabled(false)
        .build();
    let output = BufWriter::new(File::create(path).unwrap());
    let mut writer =
        SerializedFileWriter::new(output, Arc::new(schema), Arc::new(properties)).unwrap();
    for group_idx in 0..GROUPS {
        let first = shard as u64 * SHARD_ROWS + group_idx * GROUP_ROWS;
        let ids = first..first + GROUP_ROWS;
        let keys = ids.clone().map(|row| key(row) as i64).collect::<Vec<_>>();
        let labels = vec![ByteArray::from(label(first, version).as_str()); GROUP_ROWS as usize];
        let groups = vec![(first / GROUP_ROWS) as i64; GROUP_ROWS as usize];
        let active = ids.map(|row| row.is_multiple_of(2)).collect::<Vec<_>>();
        let mut payload_data = vec![0; payload * GROUP_ROWS as usize];
        let mut seed = blake3::Hasher::new();
        seed.update(b"crab-wide-parquet-v1");
        seed.update(&first.to_le_bytes());
        seed.update(&[version]);
        seed.finalize_xof().fill(&mut payload_data);
        let bytes = Bytes::from(payload_data);
        let cells = (0..GROUP_ROWS as usize)
            .map(|row| ByteArray::from(bytes.slice(row * payload..(row + 1) * payload)))
            .collect::<Vec<_>>();

        let mut group = writer.next_row_group().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<Int64Type>()
            .write_batch(&keys, None, None)
            .unwrap();
        column.close().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<ByteArrayType>()
            .write_batch(&labels, None, None)
            .unwrap();
        column.close().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<Int64Type>()
            .write_batch(&groups, None, None)
            .unwrap();
        column.close().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<BoolType>()
            .write_batch(&active, None, None)
            .unwrap();
        column.close().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<ByteArrayType>()
            .write_batch(&cells, None, None)
            .unwrap();
        column.close().unwrap();
        group.close().unwrap();
    }
    let mut output = writer.into_inner().unwrap();
    output.flush().unwrap();
    let mut input = BufReader::new(File::open(path).unwrap());
    let mut digest = Sha256::new();
    let stored = std::io::copy(&mut input, &mut digest).unwrap();
    (stored, digest.finalize().into())
}

async fn stage_fixture(
    layout: &StoreLayout<Store>,
    workspace: &Path,
    shard: usize,
    payload: usize,
    version: u8,
) -> (u64, [u8; 32], Vec<u8>, PointerCatalog) {
    let workspace = workspace.to_owned();
    let (scratch, source, stored, sha) = tokio::task::spawn_blocking(move || {
        let scratch = tempfile::tempdir_in(workspace).unwrap();
        let source = scratch.path().join("source.parquet");
        let (stored, sha) = fixture(&source, shard, payload, version);
        (scratch, source, stored, sha)
    })
    .await
    .unwrap();
    let (pointer, catalog) = stage_native_file(layout, &source, scratch.path()).await;
    (stored, sha, pointer, catalog)
}

async fn publish(
    layout: &StoreLayout<Store>,
    pointers: &[Vec<u8>],
    catalog: PointerCatalog,
    reference: &str,
) -> String {
    // The two revisions retain their own refs. The second publication writes
    // a delta for the replaced shard and reuses the original native pointers.
    let files = (0..pointers.len())
        .map(|index| format!("shard-{index:04}.parquet"))
        .collect::<Vec<_>>();
    let inventory = files.chunks(5).map(|files| serde_json::to_vec(&json!({
        "version": 1, "shards": files.iter().map(|path| json!({ "path": path })).collect::<Vec<_>>(),
    })).unwrap()).collect::<Vec<_>>();
    let pages = (0..inventory.len())
        .map(|index| format!("inventory-{index}.json"))
        .collect::<Vec<_>>();
    let inventory_root = serde_json::to_vec(&json!({ "version": 1, "pages": pages })).unwrap();
    let mut entries = vec![
        (super::super::MANIFEST, 0o100644, PILOT_MANIFEST),
        ("schema.json", 0o100644, SCHEMA),
        ("inventory.json", 0o100644, inventory_root.as_slice()),
    ];
    entries.extend(
        pages
            .iter()
            .zip(&inventory)
            .map(|(path, body)| (path.as_str(), 0o100644, body.as_slice())),
    );
    entries.extend(
        files
            .iter()
            .zip(pointers)
            .map(|(path, pointer)| (path.as_str(), 0o100644, pointer.as_slice())),
    );
    publish_history(
        layout,
        reference,
        git::history_with_entries(&entries),
        catalog,
    )
    .await
}

struct Case {
    name: &'static str,
    path: String,
    rows: Value,
    next: Option<u64>,
}

impl Case {
    fn row_page(
        name: &'static str,
        selector: &str,
        start: u64,
        end: u64,
        next: Option<u64>,
        version: u8,
    ) -> Self {
        Self {
            name,
            path: format!(
                "{ROOT}/rows?{selector}&length={PAGE_ROWS}&columns=1,2,3,4&offset={start}"
            ),
            rows: oracle(start..end, version),
            next,
        }
    }

    fn filter(name: &'static str, selector: &str, key: u64, rows: Value) -> Self {
        Self {
            name,
            path: format!(
                "{ROOT}/filter?{selector}&length={PAGE_ROWS}&columns=1,2,3,4&op=eq&column=key&value={key}"
            ),
            rows,
            next: None,
        }
    }
}

async fn ready(h: &Harness, selector: &str, cookie: &str, rows: u64) {
    super::super::tests::request_preparation(h, ROOT, selector, cookie)
        .await
        .error_for_status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(310), async {
        loop {
            let response = h
                .http
                .get(format!("{}{ROOT}/index?{selector}", h.origin))
                .header("cookie", cookie)
                .send()
                .await
                .unwrap();
            if response.status() == reqwest::StatusCode::ACCEPTED {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            let status = response.status();
            let body: Value = response.json().await.unwrap();
            assert_eq!(status, reqwest::StatusCode::OK, "{body}");
            assert_eq!(body["rows"], rows);
            assert_eq!(body["sharded"], true);
            break;
        }
    })
    .await
    .unwrap();
}

struct Sample {
    duration_ns: u128,
    status: u16,
    correct: bool,
    failure: Option<&'static str>,
    phase_ms: [Option<f64>; TIMED_PHASES.len()],
}

async fn request(h: &Harness, cookie: &str, commit: &str, case: &Case) -> Sample {
    let start = Instant::now();
    let response = h
        .http
        .get(format!("{}{}", h.origin, case.path))
        .header("cookie", cookie)
        .timeout(Duration::from_secs(30))
        .send()
        .await;
    let mut phase_ms = [None; TIMED_PHASES.len()];
    let (status, correct, failure) = match response {
        Ok(response) => {
            let status = response.status().as_u16();
            for value in response.headers().get_all("server-timing") {
                let Ok(value) = value.to_str() else { continue };
                for entry in value.split(", ") {
                    if let Some((phase, time)) = entry.split_once(";dur=")
                        && let Some(index) = TIMED_PHASES.iter().position(|name| *name == phase)
                    {
                        phase_ms[index] = time.parse().ok();
                    }
                }
            }
            let private = response
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .is_some_and(|value| value == "no-store");
            let page = response.json::<Value>().await;
            let ok = status == 200
                && private
                && page.as_ref().is_ok_and(|page| {
                    page["commit"] == commit
                        && page["config"] == "default"
                        && page["split"] == "train"
                        && page["rows"] == case.rows
                        && page["next_offset"] == json!(case.next)
                        && page["next_cursor"].is_string() == case.next.is_some()
                });
            if ok {
                let has_rows = case.rows.as_array().is_some_and(|rows| !rows.is_empty());
                for name in ["dataset_range", "dataset_decode"] {
                    let index = TIMED_PHASES
                        .iter()
                        .position(|phase| *phase == name)
                        .unwrap();
                    let measured = phase_ms[index].unwrap();
                    assert_eq!(measured > 0.0, has_rows, "{name} for {}", case.name);
                }
            }
            let failure = (!ok).then(|| {
                match page
                    .as_ref()
                    .ok()
                    .and_then(|page| page["error"]["code"].as_str())
                {
                    Some("busy") => "page_admission",
                    Some("dataset_content_unavailable") if status == 429 => "transfer_admission",
                    Some("artifact_unavailable") => "storage_or_integrity",
                    Some("dataset_query_budget_exceeded") => "query_budget",
                    Some("dataset_timeout") => "query_timeout",
                    _ => "other",
                }
            });
            (status, ok, failure)
        }
        Err(_) => (0, false, Some("client_transport")),
    };
    Sample {
        duration_ns: start.elapsed().as_nanos(),
        status,
        correct,
        failure,
        phase_ms,
    }
}

fn measure_reads(counter: &CountingObjectStore) -> Value {
    let reads = counter.counts();
    json!({
        "metadata_requests": reads.heads,
        "body_requests": reads.body_requests(),
        "range_requests": reads.ranges,
        "object_response_bytes": counter.response_bytes(),
        "source_response_bytes": counter.metered_response_bytes(),
    })
}

async fn measure_case(
    h: &Harness,
    counter: &CountingObjectStore,
    cookie: &str,
    commit: &str,
    case: &Case,
    cold: bool,
) -> Value {
    if cold {
        evict_dataset_caches(h).await;
    }
    counter.reset();
    let solo = request(h, cookie, commit, case).await;
    let solo_reads = measure_reads(counter);
    if cold {
        evict_dataset_caches(h).await;
    }
    let wave = measure_wave(
        h,
        counter,
        cookie,
        commit,
        std::iter::repeat_n(case, READERS),
    )
    .await;
    json!({
        "solo": { "duration_ns": solo.duration_ns, "status": solo.status, "correct": solo.correct, "reads": solo_reads },
        "wave": wave,
    })
}

async fn evict_dataset_caches(h: &Harness) {
    h.server
        .dataset_indexes
        .sharded
        .evict_for_qualification()
        .await;
    h.server
        .dataset_indexes
        .projections
        .evict_for_qualification()
        .await;
}

async fn measure_wave<'a>(
    h: &Harness,
    counter: &CountingObjectStore,
    cookie: &str,
    commit: &str,
    cases: impl IntoIterator<Item = &'a Case>,
) -> Value {
    counter.reset();
    let start = Instant::now();
    let mut samples = join_all(
        cases
            .into_iter()
            .map(|case| request(h, cookie, commit, case)),
    )
    .await;
    let readers = samples.len();
    assert!(readers > 0);
    let wave_ns = start.elapsed().as_nanos();
    let wave_reads = measure_reads(counter);
    samples.sort_unstable_by_key(|sample| sample.duration_ns);
    let mut statuses = BTreeMap::new();
    let mut failures = BTreeMap::new();
    for sample in &samples {
        *statuses.entry(sample.status).or_insert(0u32) += 1;
        if sample.correct {
            assert!(sample.phase_ms.iter().all(Option::is_some));
        }
        if let Some(failure) = sample.failure {
            if matches!(failure, "page_admission" | "transfer_admission") {
                assert!(sample.phase_ms[0].is_some());
            }
            *failures.entry((sample.status, failure)).or_insert(0u32) += 1;
        }
    }
    let successful_phases: [_; TIMED_PHASES.len()] = std::array::from_fn(|index| {
        let mut times: Vec<_> = samples
            .iter()
            .filter(|sample| sample.correct)
            .filter_map(|sample| sample.phase_ms[index])
            .collect();
        times.sort_by(f64::total_cmp);
        (
            TIMED_PHASES[index],
            times.get(times.len() / 2).copied(),
            times.last().copied(),
        )
    });
    eprintln!("dataset-pilot-timing successful_median_max_ms={successful_phases:?}");
    if !failures.is_empty() {
        eprintln!("dataset-pilot-failures {failures:?}");
    }
    json!({
        "duration_ns": wave_ns, "readers": readers, "correct": samples.iter().filter(|sample| sample.correct).count(),
        "statuses": statuses, "durations_ns": samples.iter().map(|sample| sample.duration_ns).collect::<Vec<_>>(),
        "reads": wave_reads,
    })
}

fn selectors(commit: &str) -> String {
    format!("rev={commit}&config=default&split=train")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Native Parquet RustFS pilot, invoked by the dataset qualification runner"]
async fn rustfs_dataset_pilot() {
    let scale = Scale::current();
    let workspace = PathBuf::from(std::env::var_os("CRAB_DATASET_QUALIFICATION_DIR").unwrap());
    assert!(workspace.is_absolute() && workspace.is_dir());
    let counter = Arc::new(CountingObjectStore::new(Arc::clone(
        rustfs_store("dataset-scale").inner(),
    )));
    let h = Harness::new_with_store(false, false, Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    counter.meter_prefix(crab_storage::global_content_prefix(
        repo.layout.global_prefix(),
        "xorbs",
    ));

    let mut pointers = Vec::new();
    let mut shard_sizes = Vec::new();
    let mut digest = Sha256::new();
    let mut catalog = PointerCatalog::new();
    let mut unchanged_paths = HashSet::new();
    let ingest = Instant::now();
    // Keep one scratch directory per in-flight shard and fold the results in
    // manifest order so scheduling cannot change the digest or replacement.
    let staged = stream::iter(0..scale.shards)
        .map(|shard| stage_fixture(&repo.layout, &workspace, shard, scale.payload, 0))
        .buffered(FIXTURE_STAGING_WORKERS);
    tokio::pin!(staged);
    while let Some((stored, sha, pointer, next)) = staged.next().await {
        let completed = pointers.len() + 1;
        if completed != scale.shards {
            unchanged_paths.extend(
                next.xorbs()
                    .keys()
                    .map(|hash| repo.layout.xorb_path(hash).to_string()),
            );
        }
        catalog.apply(&next).unwrap();
        pointers.push(pointer);
        shard_sizes.push(stored);
        digest.update(sha);
        eprintln!("Staged fixture shard {completed}/{}", scale.shards);
    }
    let head = publish(&repo.layout, &pointers, catalog, "refs/heads/main").await;
    let ingest_ns = ingest.elapsed().as_nanos();
    let source_sha = digest.finalize();
    let selected = selectors(&head);
    counter.reset();
    let started = Instant::now();
    let worker = tokio::spawn(super::super::run(Arc::clone(&h.server)));
    ready(&h, &selected, &cookie, scale.rows()).await;
    let build =
        json!({ "duration_ns": started.elapsed().as_nanos(), "reads": measure_reads(&counter) });

    let boundary = (scale.shards / 2) as u64 * SHARD_ROWS;
    let cases = [
        Case::row_page("first", &selected, 0, PAGE_ROWS, Some(PAGE_ROWS), 0),
        Case::row_page(
            "deep",
            &selected,
            boundary - 12,
            boundary + 13,
            Some(boundary + 13),
            0,
        ),
        Case::filter(
            "equality",
            &selected,
            key(boundary),
            oracle(boundary - 1..=boundary, 0),
        ),
        Case::filter("miss", &selected, START_KEY - 1, json!([])),
    ];
    let mut answers = Sha256::new();
    let mut operations = serde_json::Map::new();
    for case in &cases {
        answers.update(serde_json::to_vec(&case.rows).unwrap());
        eprintln!(
            "Measuring {} with cold and warm dataset metadata",
            case.name
        );
        for (condition, cold) in [("cold", true), ("warm", false)] {
            let name = format!("{condition}_{}", case.name);
            let sample = measure_case(&h, &counter, &cookie, &head, case, cold).await;
            // Preserve completed wave measurements if later source setup or
            // provider shutdown prevents the final qualification report.
            eprintln!("dataset-pilot-case {name} {sample}");
            operations.insert(name, sample);
        }
    }

    let group_count = scale.shards as u64 * GROUPS;
    let spread: Vec<_> = (0..READERS)
        .map(|reader| {
            let first = reader as u64 * group_count / READERS as u64 * GROUP_ROWS;
            Case::row_page(
                "spread",
                &selected,
                first,
                first + PAGE_ROWS,
                Some(first + PAGE_ROWS),
                0,
            )
        })
        .collect();
    let spread_answers = spread
        .iter()
        .fold(Sha256::new(), |mut digest, case| {
            digest.update(serde_json::to_vec(&case.rows).unwrap());
            digest
        })
        .finalize();
    let mut spread_waves = serde_json::Map::new();
    evict_dataset_caches(&h).await;
    for condition in ["cold", "warm"] {
        eprintln!("Measuring {condition} pages across {group_count} available row groups");
        let wave = measure_wave(&h, &counter, &cookie, &head, &spread).await;
        eprintln!("dataset-pilot-spread {condition} {wave}");
        spread_waves.insert(condition.to_string(), wave);
    }
    let first = h.json(&cases[0].path, &cookie).await;
    let token = first["next_cursor"].as_str().unwrap();
    let continued = h
        .json(
            &format!(
                "{}&cursor={token}",
                cases[0].path.strip_suffix("&offset=0").unwrap()
            ),
            &cookie,
        )
        .await;
    assert_eq!(continued["rows"], oracle(PAGE_ROWS..2 * PAGE_ROWS, 0));
    assert_eq!(continued["next_offset"], 2 * PAGE_ROWS);

    let (replacement_size, _, pointer, delta) =
        stage_fixture(&repo.layout, &workspace, scale.shards - 1, scale.payload, 1).await;
    *pointers.last_mut().unwrap() = pointer;
    let updated = publish(&repo.layout, &pointers, delta, "refs/heads/updated").await;
    counter.reset();
    let started = Instant::now();
    ready(&h, &selectors(&updated), &cookie, scale.rows()).await;
    let update = json!({
        "duration_ns": started.elapsed().as_nanos(),
        "commit": updated,
        "stored_replacement_bytes": replacement_size,
        "reads": measure_reads(&counter),
        "unchanged_source_body_requests": counter.requests().iter()
            .filter(|request| request.kind != ObjectReadKind::Head && unchanged_paths.contains(&request.location)).count(),
    });
    let last = scale.rows() - 1;
    let old_case = Case::row_page("old", &selected, last, last + 1, None, 0);
    let new_case = Case::row_page("updated", &selectors(&updated), last, last + 1, None, 1);
    assert!(request(&h, &cookie, &head, &old_case).await.correct);
    assert!(request(&h, &cookie, &updated, &new_case).await.correct);
    let mixed = traffic::measure(&h, &counter, &cookie, &head, &cases[1], &spread).await;
    h.close().await;
    worker.await.unwrap().unwrap();

    let observations = json!({
        "cold_cache_policy": COLD_CACHE_POLICY,
        "fixture": scale.name, "commit": head, "rows": scale.rows(),
        "shards": shard_sizes, "stored_source_bytes": shard_sizes.iter().sum::<u64>(),
        "decoded_payload_bytes": scale.rows() * scale.payload as u64,
        "source_sha256": super::super::representation::encode_hex(&source_sha),
        "ordered_expected_rows_sha256": super::super::representation::encode_hex(&answers.finalize()),
        "ingest_ns": ingest_ns, "build": build, "operations": operations, "update": update,
        "spread": { "ordered_expected_rows_sha256": super::super::representation::encode_hex(&spread_answers), "waves": spread_waves },
        "mixed": mixed,
    });
    serde_json::to_writer(
        File::create(workspace.join("observations.json")).unwrap(),
        &observations,
    )
    .unwrap();
}
