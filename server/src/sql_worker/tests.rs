use super::scan_plan::{Comparison, Literal, Predicate, ScanPlan};
use super::*;
use datafusion::{
    arrow::{
        array::{Decimal128Array, Int64Array},
        datatypes::{Field, Schema},
        ipc::reader::StreamReader,
        record_batch::RecordBatch,
    },
    parquet::arrow::{ArrowWriter, PARQUET_FIELD_ID_META_KEY},
};
use serde_json::json;

fn push(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
}

fn input(sql: &str, values: &[Option<i64>], deleted: &[u32]) -> Bytes {
    let mut input = Vec::new();
    push(&mut input, &serde_json::to_vec(&(sql, ["t"])).unwrap());
    let mut table = Vec::new();
    let schema = json!({"fields":[
        {"id":1, "name":"renamed", "type":"long", "required":false, "initial-default":"3"},
        {"id":2, "name":"reused", "type":"long", "required":false, "initial-default":"9007199254740993"}],
        "identity-ids":[]});
    push(&mut table, &serde_json::to_vec(&schema).unwrap());
    if !values.is_empty() {
        let field = Field::new("reused", DataType::Int64, true)
            .with_metadata([(PARQUET_FIELD_ID_META_KEY.to_string(), "1".into())].into());
        let schema = Arc::new(Schema::new(vec![field]));
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![Arc::new(Int64Array::from(values.to_vec()))],
        )
        .unwrap();
        let mut writer = ArrowWriter::try_new(Vec::new(), schema, None).unwrap();
        writer.write(&batch).unwrap();
        let parquet = writer.into_inner().unwrap();
        let end = parquet.len() - 8;
        let footer_len = u32::from_le_bytes(parquet[end..end + 4].try_into().unwrap()) as usize;
        let mut sparse = (parquet.len() as u64).to_le_bytes().to_vec();
        push(&mut sparse, &parquet[end - footer_len..end]);
        sparse.extend_from_slice(&0u32.to_le_bytes());
        sparse.extend_from_slice(&(deleted.len() as u32).to_le_bytes());
        for offset in deleted {
            sparse.extend_from_slice(&offset.to_le_bytes());
        }
        sparse.extend_from_slice(&0u64.to_le_bytes());
        push(&mut sparse, &parquet);
        table.extend_from_slice(&sparse);
    }
    push(&mut input, &table);
    input.into()
}

#[tokio::test]
async fn physical_plan_omits_literals_and_never_fetches_groups() {
    let sql = "SELECT sum(renamed) FROM t WHERE renamed > 12345";
    let mut bytes = input(sql, &[], &[]);
    frame(&mut bytes).unwrap();
    let schema = frame(&mut frame(&mut bytes).unwrap()).unwrap();
    let query = prepare(
        sql,
        &["t".to_owned()],
        &[schema],
        Arc::new(|_, _| panic!("unexpected scan")),
        InputKind::Iceberg,
    )
    .await
    .unwrap();
    let output = String::from_utf8(explain(query).await.unwrap()).unwrap();
    assert!(
        output.contains("AggregateExec")
            && output.contains("FilterExec")
            && !output.contains("12345"),
        "{output}"
    );
}

async fn prepared(mut bytes: Bytes) -> Result<Query> {
    use std::sync::atomic::{AtomicU8, Ordering};
    let (sql, aliases): (String, Vec<String>) = serde_json::from_slice(&frame(&mut bytes)?)?;
    let mut schemas = Vec::new();
    let mut groups = Vec::new();
    for _ in &aliases {
        let mut table = frame(&mut bytes)?;
        schemas.push(frame(&mut table)?);
        groups.push(table);
    }
    let seen = AtomicU8::new(0);
    let fetch: Fetch = Arc::new(move |request, _| {
        let bit = 1 << request;
        Ok(if seen.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
            groups[usize::from(request & 1)].clone()
        } else {
            Bytes::new()
        })
    });
    prepare(
        &sql,
        &aliases,
        &schemas,
        fetch,
        scan_plan::InputKind::Iceberg,
    )
    .await
}

async fn fixture(bytes: Bytes, planning: bool) -> Result<Vec<u8>> {
    let query = prepared(bytes).await?;
    if planning {
        return Ok(serde_json::to_vec(&query.plans)?);
    }
    execute(query).await
}

async fn first(bytes: Bytes) -> RecordBatch {
    let output = fixture(bytes, false).await.unwrap();
    StreamReader::try_new(output.as_slice(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn projection_distinguishes_nulls_from_absent_and_reused_fields() {
    let row = first(input(
        "select renamed, reused from t limit 1",
        &[Some(1), None],
        &[0],
    ))
    .await;
    assert!(row.column(0).is_null(0));
    assert_eq!(
        row.column(1)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        9_007_199_254_740_993
    );
}

#[tokio::test]
async fn sum_widens_before_aggregation_and_deletes_span_batches() {
    let values = vec![Some(i64::MAX); 1026];
    let row = first(input(
        "select sum(renamed), count(*) from t",
        &values,
        &[0, 1024],
    ))
    .await;
    assert_eq!(
        row.column(0)
            .as_any()
            .downcast_ref::<Decimal128Array>()
            .unwrap()
            .value(0),
        i128::from(i64::MAX) * 1024
    );
    assert_eq!(
        row.column(1)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        1024
    );
}

#[tokio::test]
async fn empty_table_has_schema_and_zero_rows() {
    let row = first(input("select count(renamed) from t", &[], &[])).await;
    assert_eq!(
        row.column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        0
    );
}

#[tokio::test]
async fn rejects_unbound_relations_mutations_and_incomplete_results() {
    for sql in [
        "drop table t",
        "delete from t",
        "select * from t; select * from t",
        "select * from unbound",
        "select * from generate_series(1, 2)",
        "select (select count(*) from t) from t",
    ] {
        assert!(
            fixture(input(sql, &[Some(1)], &[]), false).await.is_err(),
            "{sql}"
        );
    }
    assert!(
        fixture(input("select * from t", &vec![Some(1); 10_001], &[]), false)
            .await
            .is_err()
    );
    assert!(
        fixture(input("select count(*) from t", &[Some(1)], &[1]), false)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn planning_keeps_residual_columns_and_only_pushes_necessary_comparisons() {
    let plan = fixture(
        input(
            "select reused from t where 5 < renamed and (reused=2 or reused=3)",
            &[],
            &[],
        ),
        true,
    )
    .await
    .unwrap();
    let [plan]: [ScanPlan; 1] = serde_json::from_slice(&plan).unwrap();
    assert_eq!(
        plan.columns,
        ["renamed".to_owned(), "reused".to_owned()].into()
    );
    assert!(plan.filters.iter().any(|(name, p)| name == "renamed"
        && matches!(p, Predicate::Compare(Comparison::Gt, Literal::Integer(5)))));
    assert!(
        plan.filters
            .iter()
            .any(|(name, p)| name == "reused" && matches!(p,Predicate::In(v) if v.len()==2))
    );
    for sql in [
        "select * from t a join t b on a.renamed=b.reused where a.renamed=2",
        "select * from (select * from t limit 1) sub where renamed=2",
    ] {
        let plan = fixture(input(sql, &[], &[]), true).await.unwrap();
        let [plan]: [ScanPlan; 1] = serde_json::from_slice(&plan).unwrap();
        assert!(plan.filters.is_empty());
    }
}

#[tokio::test]
async fn count_only_preserves_the_row_count_and_masks_without_column_reads() {
    let mut raw = input("select count(*) from t", &[Some(7), Some(8), Some(9)], &[1]);
    let header = frame(&mut raw).unwrap();
    let mut table = frame(&mut raw).unwrap();
    let _schema = frame(&mut table).unwrap();
    let mut projected = Vec::new();
    push(&mut projected, br#"{"fields":[],"identity-ids":[]}"#);
    projected.extend_from_slice(&table);
    let mut query = Vec::new();
    push(&mut query, &header);
    push(&mut query, &projected);
    let count = first(query.into()).await;
    assert_eq!(
        count
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        2
    );
}

#[tokio::test]
async fn an_inner_join_infers_both_ranges_without_projecting_unrelated_fields() {
    let mut one = input("", &[], &[]);
    frame(&mut one).unwrap();
    let mut bytes = Vec::new();
    let sql =
        "select a.reused from a join b on a.renamed=b.renamed where a.renamed between 10 and 30";
    push(&mut bytes, &serde_json::to_vec(&(sql, ["a", "b"])).unwrap());
    bytes.extend_from_slice(&one);
    bytes.extend_from_slice(&one);
    let output = fixture(bytes.into(), true).await.unwrap();
    let plans: Vec<ScanPlan> = serde_json::from_slice(&output).unwrap();
    assert_eq!(plans.len(), 2);
    for (i, p) in plans.iter().enumerate() {
        assert_eq!(p.columns.contains("reused"), i == 0);
        assert!(p.columns.contains("renamed"));
        assert_eq!(p.filters.len(), 2);
    }
}

#[tokio::test]
async fn aggregate_pulls_batches_past_the_preview_row_limit() {
    let batch = first(input(
        "select count(*) from t",
        &vec![Some(1); 250_000],
        &[8191, 8192, 249999],
    ))
    .await;
    assert_eq!(
        batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        249997
    );
}

#[tokio::test]
async fn optimized_boolean_predicates_stay_typed() {
    for active in [false, true] {
        let sql = format!("select active from t where active={active}");
        let mut bytes = Vec::new();
        push(&mut bytes, &serde_json::to_vec(&(sql, ["t"])).unwrap());
        let mut table = Vec::new();
        push(&mut table, br#"{"fields":[{"id":1,"name":"active","type":"boolean","required":false}],"identity-ids":[]}"#);
        push(&mut bytes, &table);
        let output = fixture(bytes.into(), true).await.unwrap();
        let [plan]: [ScanPlan; 1] = serde_json::from_slice(&output).unwrap();
        assert!(
            matches!(plan.filters.as_slice(), [(name, Predicate::Compare(Comparison::Eq, Literal::Boolean(v)))] if name == "active" && *v == active)
        );
    }
}

#[tokio::test]
async fn shared_input_has_independent_cursors_for_a_self_join() {
    let batch = first(input(
        "select a.renamed from t a join t b on a.renamed=b.renamed where b.renamed>1",
        &[Some(1), Some(2), Some(3)],
        &[1],
    ))
    .await;
    let ids = batch
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(ids.values(), &[3]);
}

#[tokio::test]
async fn limit_ends_the_stream_before_a_second_group_is_requested() {
    let mut raw = input("", &[Some(7), Some(8)], &[0]);
    frame(&mut raw).unwrap();
    let mut table = frame(&mut raw).unwrap();
    let schema = frame(&mut table).unwrap();
    let seen = std::sync::atomic::AtomicBool::new(false);
    let fetch: Fetch = Arc::new(move |_, _| {
        if seen.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return Err("unexpected group request".into());
        }
        Ok(table.clone())
    });
    let query = prepare(
        "select renamed from t limit 1",
        &["t".into()],
        &[schema],
        fetch,
        scan_plan::InputKind::Iceberg,
    )
    .await
    .unwrap();
    let output = execute(query).await.unwrap();
    let batch = StreamReader::try_new(output.as_slice(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(
        batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        8
    );
}

#[tokio::test]
async fn late_storage_failure_discards_partial_output() {
    let mut raw = input("", &[Some(1)], &[]);
    frame(&mut raw).unwrap();
    let mut table = frame(&mut raw).unwrap();
    let schema = frame(&mut table).unwrap();
    let seen = std::sync::atomic::AtomicBool::new(false);
    let fetch: Fetch = Arc::new(move |_, _| {
        if seen.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return Err("storage unavailable".into());
        }
        Ok(table.clone())
    });
    let query = prepare(
        "select renamed from t",
        &["t".into()],
        &[schema],
        fetch,
        scan_plan::InputKind::Iceberg,
    )
    .await
    .unwrap();
    assert!(execute(query).await.is_err());
}

#[tokio::test]
async fn completed_join_side_supplies_only_live_integer_bounds() {
    use std::sync::{
        Mutex,
        atomic::{AtomicU8, Ordering},
    };
    let mut raw = input("", &[Some(-8), Some(4), None, Some(7), Some(90)], &[0, 4]);
    frame(&mut raw).unwrap();
    let mut table = frame(&mut raw).unwrap();
    let schema = frame(&mut table).unwrap();
    let seen = AtomicU8::new(0);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let sink = observed.clone();
    let fetch: Fetch = Arc::new(move |request, bounds| {
        if let Some(range) = bounds {
            sink.lock().unwrap().push(range);
        }
        let bit = 1 << request;
        Ok(if seen.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
            table.clone()
        } else {
            Bytes::new()
        })
    });
    let query = prepare(
        "select count(*) from a join b on a.renamed=b.renamed",
        &["a".into(), "b".into()],
        &[schema.clone(), schema],
        fetch,
        InputKind::Iceberg,
    )
    .await
    .unwrap();
    assert!(
        query
            .plans
            .iter()
            .all(|p| p.join_key.as_deref() == Some("renamed"))
    );
    execute(query).await.unwrap();
    assert_eq!(*observed.lock().unwrap(), vec![(4, 7)]);
}

#[tokio::test]
async fn integer_sum_preserves_null_and_widens_across_batches() {
    for values in [vec![], vec![None; 5]] {
        let row = first(input("select sum(renamed) from t", &values, &[])).await;
        assert!(row.column(0).is_null(0));
    }
    let mut values = vec![Some(i64::MIN); BATCH_SIZE + 5];
    values[0] = None;
    let row = first(input("select sum(renamed) from t", &values, &[1])).await;
    let sums = row
        .column(0)
        .as_any()
        .downcast_ref::<Decimal128Array>()
        .unwrap();
    assert_eq!(
        sums.value(0),
        i128::from(i64::MIN) * (BATCH_SIZE + 3) as i128
    );
}

#[tokio::test]
async fn distributed_reduction_only_accepts_independent_additive_rows() {
    for (sql, allowed) in [
        (
            "select count(*) as n, sum(renamed) as s from t where renamed > 0",
            true,
        ),
        ("select count(distinct renamed) from t", false),
        ("select sum(renamed) from t group by renamed", false),
        ("select sum(renamed) from t having count(*) > 1", false),
        ("select sum(renamed) from t limit 1", false),
        ("select min(renamed) from t", false),
        ("select count(*) > 1 from t", false),
    ] {
        let hints = fixture(input(sql, &[], &[]), true).await.unwrap();
        let plans: Vec<ScanPlan> = serde_json::from_slice(&hints).unwrap();
        assert_eq!(plans[0].additive, allowed, "{sql}");
    }
    let query = "select count(*) as n, sum(renamed) as s from t";
    let left = fixture(input(query, &[None], &[]), false).await.unwrap();
    let right = fixture(input(query, &[Some(4), Some(i64::MAX)], &[]), false)
        .await
        .unwrap();
    let actual = partial::merge(&left, &right).unwrap();
    let expected = first(input(query, &[None, Some(4), Some(i64::MAX)], &[])).await;
    let batch = StreamReader::try_new(actual.as_slice(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(batch, expected);
    assert!(partial::merge(&left, &right[..20]).is_err());
}

#[tokio::test]
async fn split_join_replays_odd_map_boundaries_and_keeps_the_helpers_cold_bucket() {
    let sql = "select count(*) from t join u on t.renamed=u.renamed";
    let names = ["t".to_owned(), "u".to_owned()];
    let make = async |n: usize| {
        let mut data = Vec::new();
        push(&mut data, &serde_json::to_vec(&(sql, &names)).unwrap());
        for count in [n, 3] {
            let mut values = vec![Some(0); count];
            values.extend([None, Some(1)]);
            let mut table = input(sql, &values, &[]);
            frame(&mut table).unwrap();
            data.extend_from_slice(&table);
        }
        prepared(data.into()).await.unwrap()
    };
    let mut buckets = [Vec::new(), Vec::new()];
    for n in [3, 2] {
        let operation = Operation::Map {
            partitions: 2,
            directory: std::env::temp_dir(),
        };
        let mut bytes = Bytes::from(
            exchange::run(make(n).await, sql, &names, operation, || unreachable!())
                .await
                .unwrap(),
        );
        for bucket in &mut buckets {
            bucket.push(frame(&mut bytes).unwrap());
        }
        assert_eq!(bytes.len(), 16);
    }
    for side in 0..2 {
        let mut counts = Vec::new();
        for bucket in [0, 1, 1] {
            let mut blocks = buckets[bucket].clone();
            if bucket == 1 {
                blocks.extend(buckets[0].clone());
            }
            let mut next = blocks.into_iter();
            let op = Operation::Reduce {
                split: Some(scan_plan::JoinSplit { hot: 0, side }),
                stream: false,
                partitions: 2,
                bucket,
            };
            let bytes = exchange::run(make(0).await, sql, &names, op, || Ok(next.next().unwrap()))
                .await
                .unwrap();
            assert!(next.next().is_none());
            let batch = StreamReader::try_new(bytes.as_slice(), None)
                .unwrap()
                .next()
                .unwrap()
                .unwrap();
            counts.push(
                batch
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .value(0),
            );
        }
        assert_eq!(counts[0] + counts[1], 5 * 6 + 2 * 2);
        assert!(counts[0] > 0 && counts[1] > 4);
        assert_eq!(counts[1], counts[2]);
    }
}

#[tokio::test]
async fn split_groups_combine_only_additive_outputs_after_filters_and_deletes() {
    let names = ["t".to_owned(), "u".to_owned()];
    let make = async |sql: &str| {
        let mut data = Vec::new();
        push(&mut data, &serde_json::to_vec(&(sql, &names)).unwrap());
        for _ in 0..2 {
            let mut table = input(
                sql,
                &[Some(0), Some(0), Some(1), None, Some(3), Some(3), Some(9)],
                &[4],
            );
            frame(&mut table).unwrap();
            data.extend_from_slice(&table);
        }
        prepared(data.into()).await.unwrap()
    };
    for expr in ["avg(t.renamed)", "count(distinct u.renamed)"] {
        let sql = format!(
            "select t.renamed, {expr} from t join u on t.renamed=u.renamed group by t.renamed"
        );
        let query = make(&sql).await;
        assert!(query.plans.iter().all(|p| p.grouped_key.is_none()));
    }
    let sql = "select count(*) as n, t.renamed as k, sum(u.renamed) as total from t join u on t.renamed=u.renamed where u.renamed < 9 group by t.renamed";
    let op = Operation::Map {
        partitions: 2,
        directory: std::env::temp_dir(),
    };
    let mut map = Bytes::from(
        exchange::run(make(sql).await, sql, &names, op, || unreachable!())
            .await
            .unwrap(),
    );
    let hot = frame(&mut map).unwrap();
    let cold = frame(&mut map).unwrap();
    let mut partials = Vec::new();
    for bucket in 0..2 {
        let mut blocks = Vec::new();
        if bucket == 1 {
            blocks.extend([cold.clone(), cold.clone()]);
        }
        blocks.extend([hot.clone(), hot.clone()]);
        let mut next = blocks.into_iter();
        let op = Operation::Reduce {
            partitions: 2,
            stream: false,
            bucket,
            split: Some(scan_plan::JoinSplit { hot: 0, side: 1 }),
        };
        partials.push(Bytes::from(
            exchange::run(make(sql).await, sql, &names, op, || {
                Ok(next.next().unwrap())
            })
            .await
            .unwrap(),
        ));
    }
    let mut inputs = partials.into_iter();
    let op = Operation::MergeGroups {
        partitions: 2,
        stream: false,
    };
    let result = exchange::run(make(sql).await, sql, &names, op, || {
        Ok(inputs.next().unwrap())
    })
    .await
    .unwrap();
    let mut actual = Vec::new();
    for batch in StreamReader::try_new(result.as_slice(), None).unwrap() {
        let batch = batch.unwrap();
        let values = |i| {
            batch
                .column(i)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
        };
        let sums = batch
            .column(2)
            .as_any()
            .downcast_ref::<Decimal128Array>()
            .unwrap();
        actual.extend(values(1).iter().zip(values(0)).zip(sums));
    }
    actual.sort();
    assert_eq!(
        actual,
        [
            ((Some(0), Some(16)), Some(0)),
            ((Some(1), Some(4)), Some(4)),
            ((Some(3), Some(4)), Some(12))
        ]
    );
}

#[tokio::test]
async fn exchange_colocates_null_groups_and_matches_keys_from_other_mappers() {
    use std::sync::atomic::{AtomicU8, Ordering};
    let parts = 3;
    let names = ["t".to_owned(), "u".to_owned()];
    let rows = [
        [Some(-2), None, Some(1)],
        [Some(1), Some(1), None],
        [Some(-2), Some(4), Some(5)],
    ];
    for (sql, n, partial_key, expected) in [
        (
            "select renamed, count(*) from t group by renamed",
            1,
            Some(0),
            vec![
                (None, 2),
                (Some(-2), 2),
                (Some(1), 3),
                (Some(4), 1),
                (Some(5), 1),
            ],
        ),
        (
            "select renamed as k, count(*) as n, sum(renamed) as total from t where renamed is null or renamed < 5 group by renamed",
            1,
            Some(0),
            vec![(None, 2), (Some(-2), 2), (Some(1), 3), (Some(4), 1)],
        ),
        (
            "select renamed, count(*), avg(renamed) from t where renamed is null or renamed < 5 group by renamed",
            1,
            None,
            vec![(None, 2), (Some(-2), 2), (Some(1), 3), (Some(4), 1)],
        ),
        (
            "select t.renamed, count(*) from t join u on t.renamed=u.renamed group by t.renamed",
            2,
            Some(0),
            vec![(Some(-2), 4), (Some(1), 9), (Some(4), 1), (Some(5), 1)],
        ),
    ] {
        let aliases = &names[..n];
        let make = async |i: usize| {
            let mut schemas = Vec::new();
            let mut sources = Vec::new();
            for j in 0..n {
                let mut data = input(sql, &rows[(i + j) % parts], &[]);
                frame(&mut data).unwrap();
                let mut table = frame(&mut data).unwrap();
                schemas.push(frame(&mut table).unwrap());
                sources.push(table);
            }
            let seen = AtomicU8::new(0);
            let fetch: Fetch = Arc::new(move |index, _| {
                let flag = 1 << index;
                Ok(if seen.fetch_or(flag, Ordering::Relaxed) & flag == 0 {
                    sources[usize::from(index)].clone()
                } else {
                    Bytes::new()
                })
            });
            prepare(sql, aliases, &schemas, fetch, InputKind::Iceberg)
                .await
                .unwrap()
        };
        let mut maps = Vec::new();
        for i in 0..parts {
            let query = make(i).await;
            assert_eq!(query.plans[0].grouped_key, partial_key);
            let bytes = exchange::run(
                query,
                sql,
                aliases,
                Operation::Map {
                    partitions: parts,
                    directory: std::env::temp_dir(),
                },
                || Err("unexpected read".into()),
            )
            .await
            .unwrap();
            maps.push(Bytes::from(bytes));
        }
        let mut out = Vec::new();
        for bucket in 0..parts {
            let mut queue = maps.iter_mut().map(|map| frame(map).unwrap());
            let bytes = exchange::run(
                make(0).await,
                sql,
                aliases,
                Operation::Reduce {
                    split: None,
                    stream: false,
                    partitions: parts,
                    bucket,
                },
                || Ok(queue.next().unwrap()),
            )
            .await
            .unwrap();
            out.push(Bytes::from(bytes));
        }
        let trailer = if n == 2 && partial_key.is_some() {
            parts * 8
        } else {
            0
        };
        assert!(maps.iter().all(|map| map.len() == trailer));
        let mut queue = out.into_iter();
        let result = exchange::run(
            make(0).await,
            sql,
            aliases,
            Operation::Merge { partitions: parts },
            || Ok(queue.next().unwrap()),
        )
        .await
        .unwrap();
        let mut actual = Vec::new();
        for row in StreamReader::try_new(result.as_slice(), None).unwrap() {
            let row = row.unwrap();
            let values = |i| row.column(i).as_any().downcast_ref::<Int64Array>().unwrap();
            if row.num_columns() == 3 && partial_key.is_none() {
                let averages = row
                    .column(2)
                    .as_any()
                    .downcast_ref::<datafusion::arrow::array::Float64Array>()
                    .unwrap();
                for (key, avg) in values(0).iter().zip(averages) {
                    assert_eq!(avg, key.map(|v| v as f64));
                }
            } else if row.num_columns() == 3 {
                let sums = row
                    .column(2)
                    .as_any()
                    .downcast_ref::<Decimal128Array>()
                    .unwrap();
                for ((key, n), sum) in values(0).iter().zip(values(1)).zip(sums) {
                    assert_eq!(sum, key.map(|v| i128::from(v) * i128::from(n.unwrap())));
                }
            }
            actual.extend(values(0).iter().zip(values(1).iter().map(Option::unwrap)));
        }
        actual.sort();
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn streaming_aggregate_counts_live_rows_across_many_files() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let sql = "select count(*) as n, sum(renamed) as total from t";
    let mut bytes = input(sql, &vec![Some(2); 65_536], &[0, 8192, 65535]);
    frame(&mut bytes).unwrap();
    let mut group = frame(&mut bytes).unwrap();
    let schema = frame(&mut group).unwrap();
    let remaining = AtomicUsize::new(0);
    let fetch: Fetch = Arc::new(move |_, _| {
        Ok(if remaining.fetch_add(1, Ordering::Relaxed) < 20 {
            group.clone()
        } else {
            Bytes::new()
        })
    });
    let query = prepare(
        sql,
        &["t".into()],
        &[schema],
        fetch,
        scan_plan::InputKind::Iceberg,
    )
    .await
    .unwrap();
    let output = execute(query).await.unwrap();
    let batch = StreamReader::try_new(output.as_slice(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let count = batch
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap()
        .value(0);
    let total = batch
        .column(1)
        .as_any()
        .downcast_ref::<Decimal128Array>()
        .unwrap()
        .value(0);
    assert_eq!((count, total), (20 * 65_533, 40 * 65_533));
}

#[tokio::test]
async fn lineage_resolves_join_aliases_and_keeps_row_controls_separate() {
    let sql = "SELECT count(*) AS n, sum(a.renamed) AS total FROM t a JOIN t b ON a.renamed=b.renamed WHERE b.reused > 0";
    let output = fixture(input(sql, &[Some(1), Some(2)], &[]), false)
        .await
        .unwrap();
    let rows = StreamReader::try_new(output.as_slice(), None).unwrap();
    let graph: serde_json::Value =
        serde_json::from_str(&rows.schema().metadata()["crab.lineage"]).unwrap();
    assert_eq!(
        graph,
        json!({"outputs":[[],[["t","renamed"]]],"controls":[["t","renamed"],["t","reused"]]})
    );
}

#[tokio::test]
async fn column_profile_counts_live_repetitions_and_excludes_nulls_from_frequencies() {
    let data = &[Some(1), Some(2), Some(2), None, Some(3)];
    let summary = first(input("SELECT count(*) AS total_rows, count(renamed) AS present_rows, count(DISTINCT renamed) AS distinct_values, min(renamed) AS low_value, max(renamed) AS high_value FROM t", data,&[4])).await;
    let counts = summary
        .columns()
        .iter()
        .map(|c| c.as_any().downcast_ref::<Int64Array>().unwrap().value(0))
        .collect::<Vec<_>>();
    assert_eq!(counts, [4, 3, 2, 1, 2]);
    let distribution = first(input("SELECT renamed AS field_value, count(*) AS frequency FROM t WHERE renamed IS NOT NULL GROUP BY renamed ORDER BY frequency DESC, field_value LIMIT 8", data,&[4])).await;
    assert_eq!(
        distribution
            .column(1)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .values(),
        &[2, 1]
    );
}

#[tokio::test]
async fn integer_average_preserves_cancellation_nulls_and_delete_masks() {
    use datafusion::arrow::array::Float64Array;
    let sql = "select avg(renamed) from t";
    for values in [vec![], vec![None; 3]] {
        assert!(first(input(sql, &values, &[])).await.column(0).is_null(0));
    }
    let values = [Some(i64::MAX), Some(6), None, Some(-i64::MAX), Some(100)];
    for query in [sql, "select avg(renamed) from t group by reused"] {
        let batch = first(input(query, &values, &[4])).await;
        let result = batch
            .column(0)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap();
        assert_eq!(result.value(0), 2.0);
        let hints = fixture(input(query, &[], &[]), true).await.unwrap();
        let scans: Vec<ScanPlan> = serde_json::from_slice(&hints).unwrap();
        assert!(!scans[0].additive && scans[0].grouped_key.is_none());
    }
}

#[tokio::test]
async fn diagnostics_distinguish_rejected_plans_and_result_limits() {
    for sql in [
        "select secret_literal from t",
        "select avg(distinct renamed) from t",
        "select avg(1) from t",
    ] {
        let error = fixture(input(sql, &[], &[]), true).await.unwrap_err();
        assert_eq!(classify(error.as_ref()), WorkerFailure::UnsupportedSql);
    }
    let error = fixture(input("select * from t", &vec![Some(1); 10_001], &[]), false)
        .await
        .unwrap_err();
    assert_eq!(classify(error.as_ref()), WorkerFailure::ResultLimit);
}

#[tokio::test]
async fn arrow_encoding_preserves_the_byte_limit_reason_below_the_row_limit() {
    let columns = (0..72)
        .map(|i| format!("renamed AS c{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {columns} FROM t");
    let error = fixture(input(&sql, &vec![Some(1); 8192], &[]), false)
        .await
        .unwrap_err();
    assert_eq!(classify(error.as_ref()), WorkerFailure::ResultLimit);
}

#[tokio::test]
async fn external_merge_matches_local_order_with_nulls_duplicates_and_empty_runs() {
    let dir = tempfile::tempdir().unwrap();
    let parts = [
        vec![Some(2), None, Some(7)],
        vec![],
        vec![Some(3), None, Some(2)],
    ];
    for sql in [
        "select renamed from t order by renamed desc nulls last",
        "select renamed as x, reused from t order by reused desc, x nulls first",
        "select renamed from t where renamed > 10 order by renamed",
    ] {
        for (slot, values) in parts.iter().enumerate() {
            let bytes = fixture(input(sql, values, &[]), false).await.unwrap();
            std::fs::write(dir.path().join(scan_plan::run_name(slot)), bytes).unwrap();
        }
        let query = prepared(input(sql, &[], &[])).await.unwrap();
        let stream = ordered::merge(&query, parts.len(), dir.path(), 0, || Ok(()))
            .await
            .unwrap();
        let merged = encode(stream, lineage::metadata(&query.plan))
            .await
            .unwrap();
        let local = fixture(input(sql, &parts.concat(), &[]), false)
            .await
            .unwrap();
        let read = |bytes: &[u8]| {
            let reader = StreamReader::try_new(bytes, None).unwrap();
            let schema = reader.schema();
            let batches = reader.collect::<std::result::Result<Vec<_>, _>>().unwrap();
            datafusion::arrow::compute::concat_batches(&schema, &batches).unwrap()
        };
        assert_eq!(read(&merged), read(&local), "{sql}");
    }
}

#[tokio::test]
#[ignore = "sorts 160 MiB through the production worker memory pool"]
async fn ordered_scan_spills_and_reclaims_disk_after_streaming_all_rows() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let sql = "select renamed, reused from t order by renamed";
    let values = (0..BATCH_SIZE as i64).rev().map(Some).collect::<Vec<_>>();
    let mut data = input(sql, &values, &[]);
    frame(&mut data).unwrap();
    let mut group = frame(&mut data).unwrap();
    let mut schema: serde_json::Value =
        serde_json::from_slice(&frame(&mut group).unwrap()).unwrap();
    // The missing column expands on read. Reuse one small physical group
    // while making the projected payload exceed the worker's 128 MiB pool.
    schema["fields"][1]["type"] = json!("string");
    schema["fields"][1]["initial-default"] = json!("x".repeat(512));
    let schema = Bytes::from(serde_json::to_vec(&schema).unwrap());
    let seen = AtomicUsize::new(0);
    let fetch: Fetch = Arc::new(move |_, _| {
        Ok(if seen.fetch_add(1, Ordering::Relaxed) < 40 {
            group.clone()
        } else {
            Bytes::new()
        })
    });
    let query = prepare(sql, &["t".into()], &[schema], fetch, InputKind::Iceberg)
        .await
        .unwrap();
    assert!(query.plans[0].ordered);
    let runtime = query.ctx.runtime_env().clone();
    let physical = query
        .ctx
        .state()
        .create_physical_plan(&query.plan)
        .await
        .unwrap();
    let mut batches =
        datafusion::physical_plan::execute_stream(physical.clone(), query.ctx.task_ctx()).unwrap();
    let mut n = 0;
    while let Some(batch) = batches.try_next().await.unwrap() {
        let ids = batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        for id in ids.iter() {
            assert_eq!(id, Some(n / 40));
            n += 1;
        }
    }
    drop(batches);
    assert_eq!(n as usize, BATCH_SIZE * 40);
    let metrics = physical.metrics().unwrap();
    assert!(metrics.spilled_bytes().unwrap() > 0, "{metrics}");
    assert_eq!(runtime.disk_manager.used_disk_space(), 0);
}

#[test]
fn ordered_merge_carries_large_runs_without_rewriting_them() {
    use scan_plan::{MAX_SLOTS, MERGE_FAN_IN, intermediate_runs};
    for width in 2..=MAX_SLOTS {
        let rewrite = intermediate_runs(width);
        let final_width = |n: usize| width - n + n.div_ceil(MERGE_FAN_IN);
        assert!(final_width(rewrite) <= MERGE_FAN_IN);
        assert!(rewrite == 0 || final_width(rewrite - 1) > MERGE_FAN_IN);
        assert_ne!(rewrite % MERGE_FAN_IN, 1);
    }
}

#[tokio::test]
async fn five_runs_fit_scratch_for_only_two_small_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let sql = "select renamed from t order by renamed";
    for (slot, count) in [1, 1, 500, 500, 500].into_iter().enumerate() {
        let values = vec![Some(slot as i64); count];
        let bytes = fixture(input(sql, &values, &[]), false).await.unwrap();
        std::fs::write(dir.path().join(scan_plan::run_name(slot)), bytes).unwrap();
    }
    let query = prepared(input(sql, &[], &[])).await.unwrap();
    // Rewriting four runs would require over 8 KiB for the values alone.
    let mut stream = ordered::merge(&query, 5, dir.path(), 4096, || Ok(()))
        .await
        .unwrap();
    let mut actual = Vec::new();
    while let Some(batch) = stream.try_next().await.unwrap() {
        actual.extend(
            batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .iter(),
        );
    }
    let expected = [Some(0), Some(1)]
        .into_iter()
        .chain((2..5).flat_map(|key| std::iter::repeat_n(Some(key), 500)));
    assert!(actual.into_iter().eq(expected));
}

#[tokio::test]
async fn multiple_passes_bound_scratch_and_preserve_null_order_across_all_slots() {
    let dir = tempfile::tempdir().unwrap();
    let sql = "select renamed from t order by renamed nulls last";
    let n = scan_plan::MAX_SLOTS;
    for slot in 0..n {
        let values = [None, Some(slot as i64), Some(-3)];
        let bytes = fixture(input(sql, &values, &[]), false).await.unwrap();
        std::fs::write(dir.path().join(scan_plan::run_name(slot)), bytes).unwrap();
    }
    let query = prepared(input(sql, &[], &[])).await.unwrap();
    assert!(
        ordered::merge(&query, n, dir.path(), 1, || Ok(()))
            .await
            .is_err()
    );
    for fail in 1..=4 {
        let mut groups = 0;
        let interrupted = ordered::merge(&query, n, dir.path(), 1 << 20, || {
            groups += 1;
            if groups == fail {
                return Err("interrupted".into());
            }
            Ok(())
        })
        .await;
        assert!(interrupted.is_err());
        assert_eq!(groups, fail);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), n);
    }
    let mut stream = ordered::merge(&query, n, dir.path(), 1 << 20, || Ok(()))
        .await
        .unwrap();
    let mut actual = Vec::new();
    while let Some(batch) = stream.try_next().await.unwrap() {
        actual.extend(
            batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .iter(),
        );
    }
    let expected = std::iter::repeat_n(Some(-3), n)
        .chain((0..n as i64).map(Some))
        .chain(std::iter::repeat_n(None, n));
    assert!(actual.into_iter().eq(expected));
}

#[tokio::test]
async fn external_merge_requires_complete_runs_and_projected_sort_keys() {
    let dir = tempfile::tempdir().unwrap();
    let sql = "select renamed from t order by renamed";
    let query = prepared(input(sql, &[], &[])).await.unwrap();
    assert!(
        ordered::merge(&query, 2, dir.path(), 0, || Ok(()))
            .await
            .is_err()
    );
    let wrong = fixture(input("select reused from t", &[Some(1)], &[]), false)
        .await
        .unwrap();
    for slot in 0..2 {
        std::fs::write(dir.path().join(scan_plan::run_name(slot)), &wrong).unwrap();
    }
    assert!(
        ordered::merge(&query, 2, dir.path(), 0, || Ok(()))
            .await
            .is_err()
    );
    for sql in [
        "select renamed from t order by reused",
        "select renamed from t order by renamed limit 5",
        "select renamed from t order by renamed offset 2",
        "select renamed from t group by renamed order by renamed",
    ] {
        let query = prepared(input(sql, &[], &[])).await.unwrap();
        assert!(!query.plans[0].ordered, "{sql}");
    }
}

#[tokio::test]
async fn ordered_candidates_match_one_scan_including_nulls_deletes_and_ties() {
    for sql in [
        "select renamed from t order by renamed desc nulls last limit 3",
        "select renamed as x, reused from t order by reused, x asc nulls first limit 3",
        "select renamed from t where renamed > 1 order by renamed limit 3",
    ] {
        let rows = [
            vec![None, Some(3), Some(9), Some(1), Some(8)],
            vec![],
            vec![Some(7), Some(9)],
        ];
        let mut parts = Vec::new();
        for mut values in rows.clone() {
            let deleted = values.len() as u32;
            values.push(Some(101));
            let query = prepared(input(sql, &values, &[deleted])).await.unwrap();
            assert_eq!(
                query.plans[0].top_n,
                Some(3),
                "{}",
                query.plan.display_indent()
            );
            parts.push(Bytes::from(execute(query).await.unwrap()));
        }
        let expected = first(input(sql, &rows.concat(), &[])).await;
        let bytes = exchange::run(
            prepared(input(sql, &[], &[])).await.unwrap(),
            sql,
            &["t".into()],
            Operation::Merge {
                partitions: parts.len(),
            },
            || Ok(parts.pop().unwrap()),
        )
        .await
        .unwrap();
        let mut result = StreamReader::try_new(bytes.as_slice(), None).unwrap();
        assert_eq!(result.next().unwrap().unwrap(), expected, "{sql}");
        assert!(result.next().is_none());
    }
}

#[tokio::test]
async fn ordered_merge_rejects_excess_candidates_and_keeps_global_operators_local() {
    for sql in [
        "select renamed from t limit 1",
        "select renamed from t order by renamed",
        "select renamed from t order by renamed limit 1 offset 1",
        "select renamed from t order by renamed limit 1001",
        "select renamed from t order by reused limit 2",
        "select renamed, count(*) from t group by renamed order by renamed limit 1",
    ] {
        let query = prepared(input(sql, &[], &[])).await.unwrap();
        assert!(query.plans[0].top_n.is_none(), "{sql}");
    }
    let sql = "select renamed from t order by renamed limit 1";
    let bytes = fixture(
        input("select renamed from t", &[Some(1), Some(2)], &[]),
        false,
    )
    .await
    .unwrap();
    let query = prepared(input(sql, &[], &[])).await.unwrap();
    assert!(
        top_n::merge(query, 2, || Ok(Bytes::copy_from_slice(&bytes)))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn uneven_partitions_merge_exact_average_states_with_counts_sums_and_lineage() {
    for sql in [
        "select avg(renamed) from t",
        "select count(*) as n, avg(renamed) as a, sum(renamed) as total, avg(reused) as b from t",
        "select avg(renamed) as a, avg(renamed) as b from t where renamed > 2",
    ] {
        for rows in [
            vec![vec![], vec![None, None], vec![None]],
            vec![
                vec![Some(i64::MAX)],
                vec![None],
                vec![Some(9), Some(-i64::MAX), Some(3)],
            ],
        ] {
            let mut states = Vec::new();
            for values in &rows {
                let mut physical = values.clone();
                physical.push(Some(100));
                let query = prepared(input(sql, &physical, &[values.len() as u32]))
                    .await
                    .unwrap();
                assert!(query.plans[0].scalar() && !query.plans[0].additive);
                states.push(Bytes::from(partial::execute(query).await.unwrap()));
            }
            let expected = first(input(sql, &rows.concat(), &[])).await;
            let query = prepared(input(sql, &[], &[])).await.unwrap();
            let mut queue = states.into_iter().rev();
            let bytes = exchange::run(
                query,
                sql,
                &["t".into()],
                Operation::Merge {
                    partitions: rows.len(),
                },
                || Ok(queue.next().unwrap()),
            )
            .await
            .unwrap();
            let mut result = StreamReader::try_new(bytes.as_slice(), None).unwrap();
            assert_eq!(result.next().unwrap().unwrap(), expected, "{sql}");
            assert!(result.next().is_none());
        }
    }
}

#[tokio::test]
async fn average_checkpoint_rejects_final_rows_and_non_partitionable_plans() {
    for sql in [
        "select avg(renamed) from t limit 1",
        "select avg(renamed) from t group by reused",
        "select avg(renamed) from t having count(*) > 0",
        "select min(renamed), avg(renamed) from t",
    ] {
        let query = prepared(input(sql, &[], &[])).await.unwrap();
        assert!(!query.plans[0].scalar(), "{sql}");
        assert!(partial::execute(query).await.is_err());
    }
    let sql = "select avg(renamed) from t";
    let final_row = fixture(input(sql, &[Some(1)], &[]), false).await.unwrap();
    let query = prepared(input(sql, &[], &[])).await.unwrap();
    assert!(partial::finalize(query, &final_row).await.is_err());
}
