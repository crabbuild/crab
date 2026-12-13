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
        sparse.extend_from_slice(&1u32.to_le_bytes());
        sparse.extend_from_slice(&0u32.to_le_bytes());
        sparse.extend_from_slice(&0u64.to_le_bytes());
        push(&mut sparse, &parquet);
        table.extend_from_slice(&(sparse.len() as u32).to_le_bytes());
        table.extend_from_slice(&(deleted.len() as u32).to_le_bytes());
        for offset in deleted {
            table.extend_from_slice(&offset.to_le_bytes());
        }
        table.extend_from_slice(&sparse);
    }
    push(&mut input, &table);
    input.into()
}

async fn first(bytes: Bytes) -> RecordBatch {
    let output = execute(bytes, false).await.unwrap();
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
            execute(input(sql, &[Some(1)], &[]), false).await.is_err(),
            "{sql}"
        );
    }
    assert!(
        execute(input("select * from t", &vec![Some(1); 10_001], &[]), false)
            .await
            .is_err()
    );
    assert!(
        execute(input("select count(*) from t", &[Some(1)], &[1]), false)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn planning_keeps_residual_columns_and_only_pushes_necessary_comparisons() {
    let plan = execute(
        input(
            "select reused from t where 5 < renamed and (reused=2 or reused=3)",
            &[],
            &[],
        ),
        true,
    )
    .await
    .unwrap();
    let plan: ScanPlan = serde_json::from_slice(&plan).unwrap();
    assert_eq!(
        plan.columns.unwrap(),
        ["renamed".to_owned(), "reused".to_owned()].into()
    );
    assert!(matches!(plan.filters.as_slice(), [(name,Comparison::Gt,5)] if name=="renamed"));
    for sql in [
        "select * from t a join t b on a.renamed=b.reused where a.renamed=2",
        "select * from (select * from t limit 1) sub where renamed=2",
    ] {
        let plan = execute(input(sql, &[], &[]), true).await.unwrap();
        let plan: ScanPlan = serde_json::from_slice(&plan).unwrap();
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
