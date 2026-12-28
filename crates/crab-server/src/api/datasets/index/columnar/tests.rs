use super::*;
use arrow_array::{ArrayRef, Int64Array};

#[test]
fn columnar_profiles_only_label_ids_with_a_consistent_mapping() {
    let class = |names: [&str; 2]| Stats {
        rows: 1,
        class_names: BTreeMap::from([("label".into(), names.map(String::from).to_vec())]),
        ..Stats::default()
    };
    let mut merged = Stats::default();
    merged.merge(class(["a", "b"])).unwrap();
    merged.merge(class(["a", "b"])).unwrap();
    assert_eq!(merged.class_names["label"], ["a", "b"]);
    merged.merge(class(["b", "a"])).unwrap();
    merged.merge(class(["a", "b"])).unwrap();
    assert!(merged.class_names.is_empty());
}

#[test]
fn explicit_nulls_and_missing_fields_merge_without_partial_frequency_tables() {
    let mut stats = Stats::default();
    let first = RecordBatch::try_from_iter(vec![(
        "id",
        Arc::new(Int64Array::from(vec![Some(1), None, Some(1)])) as ArrayRef,
    )])
    .unwrap();
    stats.observe(&first).unwrap();
    let second = RecordBatch::try_from_iter(vec![(
        "extra",
        Arc::new(Int64Array::from(vec![2, 3])) as ArrayRef,
    )])
    .unwrap();
    let mut next = Stats::default();
    next.observe(&second).unwrap();
    stats.merge(next).unwrap();
    let profile = stats.profile();
    assert_eq!(profile[1]["absent"], 2);
    assert_eq!(profile[1]["nulls"], 1);
    assert_eq!(profile[1]["numeric"]["bins"][0]["count"], 2);
    let high = RecordBatch::try_from_iter(vec![(
        "id",
        Arc::new(Int64Array::from(vec![512])) as ArrayRef,
    )])
    .unwrap();
    stats.observe(&high).unwrap();
    assert!(stats.fields["id"].counts.is_none());
}

#[test]
#[ignore = "requires the original January 2016 yellow taxi Parquet file in CRAB_TEST_TAXI_FILE"]
fn taxi_month_roundtrips_every_block_and_matches_reference_counts() {
    use sha2::{Digest, Sha256};
    let path = PathBuf::from(std::env::var_os("CRAB_TEST_TAXI_FILE").unwrap());
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(&path).unwrap(), &mut hash).unwrap();
    assert_eq!(
        format!("{:x}", hash.finalize()),
        "ce6e01b31ec0bae7514e47058e85933ecaf7d75030b024bb368a82f1ebdb2544"
    );
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    let start = std::time::Instant::now();
    let worker = std::thread::spawn(move || encode(&path, sender, &CancellationToken::new()));
    let mut bytes = 0;
    let mut blocks = 0;
    let mut rows = 0;
    let mut counts = [0u64; 6];
    while let Some(block) = receiver.blocking_recv() {
        assert!(block.body.len() as u64 <= BLOCK_BYTES);
        blocks += 1;
        bytes += block.body.len();
        let builder = Reader::try_new(block.body).unwrap();
        let payment = builder.schema().index_of("payment_type").unwrap();
        let mask = parquet::arrow::ProjectionMask::roots(builder.parquet_schema(), [payment]);
        for batch in builder.with_projection(mask).build().unwrap() {
            let batch = batch.unwrap();
            rows += batch.num_rows();
            let payments = batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            for value in payments.iter() {
                counts[value.unwrap() as usize] += 1;
            }
        }
    }
    let stats = worker.join().unwrap().unwrap();
    assert_eq!(rows, 10_905_067);
    assert_eq!(stats.rows, rows as u64);
    assert_eq!(stats.fields.len(), 19);
    assert_eq!(counts, [0, 7_180_903, 3_672_469, 38_285, 13_409, 1]);
    assert_eq!(
        stats.fields["payment_type"].counts.as_deref(),
        Some(counts.as_slice())
    );
    assert_eq!(stats.fields["airport_fee"].nulls, stats.rows);
    eprintln!(
        "{rows} rows, {blocks} blocks, {bytes} encoded bytes, {:?}",
        start.elapsed()
    );
}
