use crab_server_dataset_schema::Features;
use serde_json::{Map, Value, json};

use super::{Limits, first_rows, items};
use crate::huggingface::viewer::wire::{FirstRowsResponse, RowItem};

const TEXT: &[(&str, bool)] = &[("text", true)];

fn rows(cells: &[Value]) -> Vec<Map<String, Value>> {
    cells
        .iter()
        .map(|cell| Map::from_iter([("text".to_owned(), cell.clone())]))
        .collect()
}

fn texts(length: usize, count: usize) -> Vec<Map<String, Value>> {
    rows(&vec![Value::from("x".repeat(length)); count])
}

fn limits(rows_bytes: usize, min_rows: usize) -> Limits {
    Limits {
        rows_bytes,
        min_rows,
        cell_bytes: 10,
    }
}

fn truncated(items: &[RowItem]) -> Vec<Vec<String>> {
    items
        .iter()
        .map(|item| item.truncated_cells.clone())
        .collect()
}

fn response() -> FirstRowsResponse {
    FirstRowsResponse {
        dataset: "org/data".to_owned(),
        config: "default".to_owned(),
        split: "train".to_owned(),
        features: Vec::new(),
        rows: Vec::new(),
        truncated: false,
    }
}

#[test]
fn rows_under_the_limit_are_kept_whole() {
    let (kept, dropped) = items(texts(50, 20), TEXT, limits(100_000, 2));
    assert_eq!(
        (kept.len(), dropped, truncated(&kept).concat().len()),
        (20, false, 0)
    );
}

#[test]
fn rows_past_the_minimum_are_dropped_before_cells_are_truncated() {
    // Each item is `{"row_idx":N,"row":{"text":"x…"},"truncated_cells":[]}`
    // plus a comma: 73 bytes for a 20-byte text and a one-digit index.
    let (kept, dropped) = items(texts(20, 10), TEXT, limits(310, 2));
    assert_eq!(
        (kept.len(), dropped, truncated(&kept).concat().len()),
        (4, true, 0)
    );
}

#[test]
fn row_indexes_follow_split_order() {
    let (kept, _) = items(texts(1, 3), TEXT, limits(100_000, 1));
    let indexes: Vec<u64> = kept.iter().map(|item| item.row_idx).collect();
    assert_eq!(indexes, [0, 1, 2]);
}

#[test]
fn minimum_rows_over_the_limit_truncate_cells_from_the_last_row() {
    // Three 532-byte items; truncating the last two leaves 672 bytes.
    let (kept, dropped) = items(texts(480, 3), TEXT, limits(1_100, 3));
    assert_eq!(
        (dropped, truncated(&kept)),
        (
            false,
            vec![vec![], vec!["text".to_owned()], vec!["text".to_owned()]]
        )
    );
}

#[test]
fn minimum_rows_bound_the_kept_rows_when_cells_are_truncated() {
    let (kept, dropped) = items(texts(480, 5), TEXT, limits(100, 2));
    assert_eq!((kept.len(), dropped), (2, true));
}

#[test]
fn truncated_cell_is_a_prefix_of_its_json() {
    let (kept, _) = items(rows(&[json!({"a": "bcdefghijk"})]), TEXT, limits(1, 1));
    assert_eq!(kept[0].row["text"], json!(r#"{"a":"bcde"#));
}

#[test]
fn truncation_drops_a_split_utf8_character() {
    // `"` is one byte and `é` two, so ten bytes end inside the fifth `é`.
    let (kept, _) = items(rows(&[json!("ééééééé")]), TEXT, limits(1, 1));
    assert_eq!(kept[0].row["text"], json!("\"éééé"));
}

#[test]
fn short_cells_are_not_truncated() {
    let (kept, _) = items(rows(&[json!("short")]), TEXT, limits(1, 1));
    assert_eq!(truncated(&kept), [Vec::<String>::new()]);
}

#[test]
fn asset_columns_are_never_truncated() {
    let columns = [("image", false), ("text", true)];
    let row = Map::from_iter([
        ("image".to_owned(), json!({"src": "x".repeat(200)})),
        ("text".to_owned(), json!("y".repeat(200))),
    ]);
    let (kept, _) = items(vec![row], &columns, limits(1, 1));
    assert_eq!(truncated(&kept), [vec!["text".to_owned()]]);
}

#[test]
fn first_rows_keeps_image_columns_whole() {
    let features = Features::from_json(r#"{"image": {"_type": "Image"}}"#).expect("features");
    let row = Map::from_iter([("image".to_owned(), json!({"src": "x".repeat(1_100_000)}))]);
    let body = first_rows(response(), &features, vec![row], true).expect("first rows");
    assert_eq!(truncated(&body.rows), [Vec::<String>::new()]);
}

#[test]
fn first_rows_reports_rows_missing_from_the_input() {
    let features = Features::from_json(r#"{"text": {"dtype": "string", "_type": "Value"}}"#)
        .expect("features");
    let body = first_rows(response(), &features, texts(1, 3), false).expect("first rows");
    assert!(body.truncated);
}

#[test]
fn first_rows_rejects_a_body_too_large_without_rows() {
    let features = Features::from_json(r#"{"text": {"dtype": "string", "_type": "Value"}}"#)
        .expect("features");
    let mut response = response();
    response.dataset = "d".repeat(1_000_001);
    assert!(first_rows(response, &features, Vec::new(), true).is_err());
}
