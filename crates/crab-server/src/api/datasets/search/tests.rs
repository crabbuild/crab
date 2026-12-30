use super::*;
use arrow_array::{ArrayRef, Int64Array, types::Float32Type};

async fn ranked(keys: &[Option<i64>], require_key: bool) -> Result<Vec<u8>, Problem> {
    let spec = serde_json::from_value(json!({
        "field":"vector", "dimension":1, "metric":"l2",
        "model":"survey", "revision":"r1", "columns":["id"]
    }))
    .unwrap();
    let request = serde_json::from_value(json!({
        "rev":"a".repeat(40), "config":"default", "split":"train", "spec":"b".repeat(64),
        "query":{"vector":[0.0],"model":"survey","revision":"r1"},
        "k":1, "unique_key":require_key.then_some("id")
    }))
    .unwrap();
    let batches = keys
        .iter()
        .enumerate()
        .map(|(i, &key)| {
            let vectors = FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
                [Some([Some(i as f32)])],
                1,
            );
            RecordBatch::try_from_iter([
                ("vector", Arc::new(vectors) as ArrayRef),
                ("id", Arc::new(Int64Array::from(vec![key])) as ArrayRef),
            ])
            .unwrap()
        })
        .collect();
    routed(request, &spec, batches).await
}

#[tokio::test]
async fn exact_retrieval_preserves_adjacent_large_keys() {
    let keys = [Some(9_007_199_254_740_993), Some(9_007_199_254_740_992)];
    let result: Value = serde_json::from_slice(&ranked(&keys, true).await.unwrap()).unwrap();
    assert_eq!(
        result["unique_key"],
        json!({"column":"id","rows":2,"repository":uuid::Uuid::nil()})
    );
    assert_eq!(result["rows"][0]["row"]["id"], 9_007_199_254_740_993_i64);
}

#[test]
fn text_judgments_require_distinct_nonempty_keys_of_one_type() {
    let first = json!({"id":"one"});
    assert!(unique_keys(&[first.clone(), json!({"id":"two"})], "id"));
    for other in [json!({}), json!({"id":""}), json!({"id":1}), first.clone()] {
        assert!(!unique_keys(&[first.clone(), other], "id"));
    }
    assert!(!unique_keys(&[json!({"id":1.5})], "id"));
}

#[tokio::test]
async fn judgments_reject_ambiguous_keys_outside_top_k_only_when_requested() {
    for last in [Some(1), None] {
        let keys = [Some(1), last];
        assert!(ranked(&keys, false).await.is_ok());
        assert!(ranked(&keys, true).await.is_err());
    }
}

#[tokio::test]
async fn full_probe_matches_exact_and_filtered_namespace_preserves_keys() {
    let spec: SearchSpec = serde_json::from_value(json!({
        "field":"vector", "dimension":1, "metric":"l2",
        "model":"survey", "revision":"r1", "columns":["id"]
    }))
    .unwrap();
    let start = 9_007_199_254_740_992_i64;
    let values: Vec<f32> = (0..64).map(|i| i as f32).collect();
    let vectors = FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
        values.into_iter().map(|x| Some([Some(x)])),
        1,
    );
    let batch = RecordBatch::try_from_iter([
        ("vector", Arc::new(vectors) as ArrayRef),
        (
            "id",
            Arc::new(Int64Array::from_iter_values(start..start + 64)) as ArrayRef,
        ),
    ])
    .unwrap();
    let make = |nprobes: Option<usize>| -> Request {
        serde_json::from_value(json!({
            "rev":"a".repeat(40), "config":"default", "split":"train", "spec":"b".repeat(64),
            "query":{"vector":[1.0],"model":"survey","revision":"r1"},
            "conditions":[{"column":"id","op":"gt","value":start}],
            "k":3, "nprobes":nprobes
        }))
        .unwrap()
    };
    let run = async |request| routed(request, &spec, vec![batch.clone()]).await.unwrap();
    let json = async |probes| serde_json::from_slice::<Value>(&run(make(probes)).await).unwrap();
    let exact = json(None).await;
    let indexed = json(Some(1)).await;
    assert_eq!(exact["rows"], json(Some(ivf::LIMIT)).await["rows"]);
    assert_eq!(indexed["lists_read"], 1);
    assert_eq!(indexed["rows"][0], exact["rows"][0]);
    assert!(indexed["candidates"].as_u64().unwrap() < 63);
    assert_eq!(indexed["indexed_rows"], 64);
    let mut request = make(Some(1));
    request.query = QueryInput::Namespace {
        vector: vec![1.0],
        column: None,
        metric: None,
        version: None,
        offset: 0,
    };
    let mut file =
        arrow_ipc::reader::FileReader::try_new(std::io::Cursor::new(run(request).await), None)
            .unwrap();
    let first = file.next().unwrap().unwrap();
    let ids = first
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(ids.value(0), start + 1);
    assert_eq!(first.schema().field(1).name(), "_distance");
}

#[test]
fn namespace_rejects_expressions_outside_the_scalar_subset() {
    assert!(remote::predicate("id >= 12").is_ok());
    for filter in ["id", "id = 2 OR id = 1", "x.y = 1", "id = null"] {
        assert!(remote::predicate(filter).is_err());
    }
}

async fn routed(
    mut request: Request,
    spec: &SearchSpec,
    batches: Vec<RecordBatch>,
) -> Result<Vec<u8>, Problem> {
    let mut partitions = Vec::new();
    let mut payloads = std::collections::HashMap::new();
    let mut count = 0;
    for batch in batches {
        count += batch.num_rows() as u64;
        let mut lists = Vec::new();
        let mut packed = Vec::new();
        for group in build::canonical(batch, spec)? {
            let block = Artifact {
                bytes: group.body.len() as u64,
                digest: *blake3::hash(&group.body).as_bytes(),
            };
            packed.extend_from_slice(&group.body);
            lists.push(ivf::Posting {
                fields: Default::default(),
                center: group.center,
                rows: group.rows,
                block,
                tuples: group.tuples,
            });
        }
        ivf::finish(&mut packed, &lists)?;
        let file = Artifact {
            bytes: packed.len() as u64,
            digest: *blake3::hash(&packed).as_bytes(),
        };
        partitions.push(ivf::restore(&packed, file.clone(), spec)?);
        payloads.insert(file.digest, packed);
    }
    let mut reads = 0;
    let selected = select(
        &mut request,
        spec,
        &partitions,
        count,
        Default::default(),
        |route| {
            reads += 1;
            let data = &payloads[&route.file.digest];
            let bytes =
                &data[route.offset as usize..(route.offset + route.list.block.bytes) as usize];
            assert_eq!(blake3::hash(bytes).as_bytes(), &route.list.block.digest);
            let mut stream = arrow_ipc::reader::StreamReader::try_new(bytes, None).unwrap();
            std::future::ready(Block::decode(stream.next().unwrap().unwrap(), spec))
        },
    )
    .await?;
    assert_eq!(reads, selected.lists_read);
    rank(uuid::Uuid::nil(), request, spec.clone(), selected, None)
}

#[tokio::test]
async fn probes_skip_unrelated_sources_and_keep_split_ordinals() {
    let spec: SearchSpec = serde_json::from_value(json!({
        "field":"vector","dimension":1,"metric":"l2","model":"survey","revision":"r1","columns":["id"]
    })).unwrap();
    let batches: Vec<_> = [100., 10., 11., 9., 60.]
        .into_iter()
        .enumerate()
        .map(|(i, x)| {
            let vectors =
                FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>([Some([Some(x)])], 1);
            RecordBatch::try_from_iter([
                ("vector", Arc::new(vectors) as ArrayRef),
                ("id", Arc::new(Int64Array::from(vec![i as i64])) as ArrayRef),
            ])
            .unwrap()
        })
        .collect();
    let run = async |query: Value, conditions: Value, nprobes: usize| {
        let request = serde_json::from_value(json!({
            "rev":"a".repeat(40), "config":"default","split":"train","spec":"b".repeat(64),
            "k":2, "query":query, "conditions":conditions,"nprobes":nprobes
        }))
        .unwrap();
        serde_json::from_slice::<Value>(&routed(request, &spec, batches.clone()).await.unwrap())
            .unwrap()
    };
    let vector = json!({"vector":[10.0],"model":"survey","revision":"r1"});
    let nearest = run(vector.clone(), json!([]), 1).await;
    assert_eq!(nearest["lists_read"], 1);
    assert_eq!(nearest["rows"][0]["row_idx"], 1);
    let filtered = run(vector, json!([{"column":"id","op":"gt","value":2}]), 1).await;
    assert_eq!(filtered["lists_read"], 1);
    assert_eq!(filtered["rows"][0]["row_idx"], 3);
    let row = run(json!({"row_idx":1}), json!([]), 2).await;
    assert_eq!(row["lists_read"], 3);
    assert_eq!(
        row["rows"],
        json!([
            {"row_idx":2,"distance":1.0,"row":{"id":2}},
            {"row_idx":3,"distance":1.0,"row":{"id":3}}
        ])
    );
}

#[test]
fn invalid_routing_fails_before_opening_vector_files() {
    let spec: SearchSpec = serde_json::from_value(json!({
        "field":"v", "dimension":1,"metric":"l2","model":"m","revision":"1","columns":[]
    }))
    .unwrap();
    let mut part = ivf::Partition {
        start: None,
        file: Artifact {
            bytes: 100,
            digest: [0; 32],
        },
        lists: vec![ivf::Posting {
            fields: Default::default(),
            center: vec![1.0],
            rows: vec![0, 1],
            tuples: None,
            block: Artifact {
                bytes: 50,
                digest: [1; 32],
            },
        }],
    };
    let valid = |p: &ivf::Partition| ivf::routes(std::slice::from_ref(p), &spec, 2).is_ok();
    assert!(valid(&part));
    for rows in [vec![0, 0], vec![1, 2], vec![0]] {
        part.lists[0].rows = rows;
        assert!(!valid(&part));
    }
    part.lists[0].rows = vec![0, 1];
    part.lists[0].block.bytes = u64::MAX;
    assert!(!valid(&part));
}

#[test]
fn checkpoint_restore_rejects_changed_blocks_or_truncated_directory() {
    let spec: SearchSpec = serde_json::from_value(json!({
        "field":"v", "dimension":1,"metric":"l2","model":"m","revision":"1","columns":[]
    }))
    .unwrap();
    let mut packed = b"sealed".to_vec();
    let artifact = |bytes: &[u8]| Artifact {
        bytes: bytes.len() as u64,
        digest: *blake3::hash(bytes).as_bytes(),
    };
    let list = ivf::Posting {
        fields: Default::default(),
        center: vec![1.0],
        rows: vec![0],
        tuples: None,
        block: artifact(&packed),
    };
    ivf::finish(&mut packed, &[list]).unwrap();
    let verify = |data: &[u8]| ivf::restore(data, artifact(data), &spec);
    assert!(verify(&packed).is_ok());
    assert!(verify(&packed[..packed.len() - 1]).is_err());
    packed[1] ^= 1;
    assert!(verify(&packed).is_err());
}
