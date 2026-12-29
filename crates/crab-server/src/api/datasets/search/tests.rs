use super::*;
use arrow_array::{ArrayRef, Int64Array, types::Float32Type};

fn ranked(keys: &[Option<i64>], require_key: bool) -> Result<Vec<u8>, Problem> {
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
    rank(uuid::Uuid::nil(), request, spec, batches)
}

#[test]
fn exact_retrieval_preserves_adjacent_large_keys() {
    let keys = [Some(9_007_199_254_740_993), Some(9_007_199_254_740_992)];
    let result: Value = serde_json::from_slice(&ranked(&keys, true).unwrap()).unwrap();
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

#[test]
fn judgments_reject_ambiguous_keys_outside_top_k_only_when_requested() {
    for last in [Some(1), None] {
        let keys = [Some(1), last];
        assert!(ranked(&keys, false).is_ok());
        assert!(ranked(&keys, true).is_err());
    }
}
