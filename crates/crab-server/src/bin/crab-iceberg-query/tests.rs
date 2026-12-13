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
        table.extend_from_slice(&(parquet.len() as u32).to_le_bytes());
        table.extend_from_slice(&(deleted.len() as u32).to_le_bytes());
        for offset in deleted {
            table.extend_from_slice(&offset.to_le_bytes());
        }
        table.extend_from_slice(&parquet);
    }
    push(&mut input, &table);
    input.into()
}

async fn first(bytes: Bytes) -> RecordBatch {
    let output = execute(bytes).await.unwrap();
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
        assert!(execute(input(sql, &[Some(1)], &[])).await.is_err(), "{sql}");
    }
    assert!(
        execute(input("select * from t", &vec![Some(1); 10_001], &[]))
            .await
            .is_err()
    );
    assert!(
        execute(input("select count(*) from t", &[Some(1)], &[1]))
            .await
            .is_err()
    );
}
