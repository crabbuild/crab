use super::*;
use datafusion::arrow::array::{ArrayRef, Int64Array};
use datafusion::physical_plan::memory::MemoryStream;

fn cursor(rows: &[(Option<i64>, Option<i64>)]) -> Cursor {
    let batch = RecordBatch::try_from_iter([
        (
            "id",
            Arc::new(Int64Array::from_iter(rows.iter().map(|r| r.0))) as ArrayRef,
        ),
        (
            "value",
            Arc::new(Int64Array::from_iter(rows.iter().map(|r| r.1))) as ArrayRef,
        ),
    ])
    .unwrap();
    let stream = MemoryStream::try_new(
        (0..rows.len()).map(|i| batch.slice(i, 1)).collect(),
        batch.schema(),
        None,
    )
    .unwrap();
    Cursor {
        stream: Box::pin(stream),
        keys: vec![0],
        batch: None,
        row: 0,
        previous: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn merges_across_batches_and_preserves_nulls_and_large_integers() {
    let left = cursor(&[(Some(1), None), (Some(3), Some(9)), (Some(4), None)]);
    let right = cursor(&[
        (Some(1), None),
        (Some(2), Some(7)),
        (Some(4), Some(9_007_199_254_740_993)),
    ]);
    let fields = Fields::from([(1, [Some(0); 2]), (2, [Some(1); 2])]);
    let rows = merge(left, right, fields).await.unwrap();
    assert_eq!(
        String::from_utf8(rows).unwrap(),
        concat!(
            "[0,[\"2\"],[[1,null,\"2\"],[2,null,\"7\"]]]\n",
            "[1,[\"3\"],[[1,\"3\",null],[2,\"9\",null]]]\n",
            "[2,[\"4\"],[[2,null,\"9007199254740993\"]]]\n1"
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_null_or_duplicate_keys_across_batches() {
    for id in [Some(7), None] {
        let left = cursor(&[(Some(7), None), (id, None)]);
        let result = merge(left, cursor(&[]), Fields::from([(1, [Some(0); 2])])).await;
        assert!(result.unwrap_err().is::<InvalidKey>());
    }
}
