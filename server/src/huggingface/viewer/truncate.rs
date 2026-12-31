//! `/first-rows` size truncation, as the Reference_Viewer applies it in
//! `libcommon/viewer_utils/rows.py` (`create_first_rows_response`) and
//! `libcommon/viewer_utils/truncate_rows.py` with its default limits.
//!
//! Rows are kept while their serialized size fits the bytes left after the
//! rest of the body. The first `MIN_ROWS` rows are always kept; when they
//! alone pass the limit, cells longer than `MIN_CELL_BYTES` become string
//! prefixes of their JSON, last row first, and are named in
//! `truncated_cells`. Like the Reference_Viewer, this can still exceed the
//! limit when a row has very many columns.
use std::io;

use crab_server_dataset_schema::{Feature, Features};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{
    error::ViewerError,
    wire::{FirstRowsResponse, RowItem},
};
use crate::api::datasets::Problem;

/// `FIRST_ROWS_MAX_BYTES`: the bound on the serialized `/first-rows` body.
const MAX_BYTES: usize = 1_000_000;
/// `FIRST_ROWS_MIN_NUMBER`: rows kept before any cell is truncated.
const MIN_ROWS: usize = 10;
/// `FIRST_ROWS_MIN_CELL_BYTES`: the JSON size a cell keeps when truncated.
const MIN_CELL_BYTES: usize = 100;
/// The `,` between serialized row items.
const COMMA: usize = 1;

/// Fills `response.rows` from `rows`, encoded cells in Split order from row
/// 0, and sets `truncated`. `complete` is whether `rows` holds every row of
/// the Split.
///
/// Fails with `Problem::Budget` when the body without rows already passes
/// the limit, as the Reference_Viewer's `TooBigContentError` does.
pub(super) fn first_rows(
    mut response: FirstRowsResponse,
    features: &Features,
    rows: Vec<Map<String, Value>>,
    complete: bool,
) -> Result<FirstRowsResponse, ViewerError> {
    response.rows.clear();
    let surrounding = size(&response);
    if surrounding > MAX_BYTES {
        return Err(Problem::Budget.into());
    }
    let columns = columns(features);
    let limits = Limits {
        rows_bytes: MAX_BYTES - surrounding,
        min_rows: MIN_ROWS,
        cell_bytes: MIN_CELL_BYTES,
    };
    let (items, dropped) = items(rows, &columns, limits);
    response.rows = items;
    response.truncated = !complete || dropped;
    Ok(response)
}

#[derive(Clone, Copy)]
struct Limits {
    /// Bytes left for the row items and their separators.
    rows_bytes: usize,
    min_rows: usize,
    cell_bytes: usize,
}

/// Columns in feature order, and whether each may be truncated. `Image` and
/// `Audio` columns hold asset URLs, which a prefix would break, so the
/// Reference_Viewer keeps them whole.
fn columns(features: &Features) -> Vec<(&str, bool)> {
    features
        .columns()
        .iter()
        .map(|(name, feature)| {
            let whole = matches!(feature, Feature::Image | Feature::Audio(_));
            (name.as_str(), !whole)
        })
        .collect()
}

/// `create_truncated_row_items`: the kept row items, and whether any row was
/// dropped.
fn items(
    rows: Vec<Map<String, Value>>,
    columns: &[(&str, bool)],
    limits: Limits,
) -> (Vec<RowItem>, bool) {
    let total = rows.len();
    let mut rows = (0u64..).zip(rows).map(|(row_idx, row)| RowItem {
        row_idx,
        row,
        truncated_cells: Vec::new(),
    });
    let mut items: Vec<RowItem> = rows.by_ref().take(limits.min_rows).collect();
    let mut bytes = items.iter().map(item_size).fold(0, usize::saturating_add);
    if bytes >= limits.rows_bytes {
        // `truncate_row_items_cells`: the last rows lose their cells first.
        for item in items.iter_mut().rev() {
            if bytes < limits.rows_bytes {
                break;
            }
            let before = item_size(item);
            truncate_cells(item, columns, limits.cell_bytes);
            bytes = bytes.saturating_sub(before).saturating_add(item_size(item));
        }
    } else {
        for item in rows {
            bytes = bytes.saturating_add(item_size(&item));
            if bytes >= limits.rows_bytes {
                break;
            }
            items.push(item);
        }
    }
    let dropped = items.len() < total;
    (items, dropped)
}

/// `truncate_row_item`: replaces each truncatable cell whose JSON is longer
/// than `cell_bytes` with a string of that JSON's first `cell_bytes` bytes,
/// less any split UTF-8 character, as Python's `decode("utf8", "ignore")`.
fn truncate_cells(item: &mut RowItem, columns: &[(&str, bool)], cell_bytes: usize) {
    for (name, truncatable) in columns {
        if !truncatable {
            continue;
        }
        let Some(cell) = item.row.get_mut(*name) else {
            continue;
        };
        let mut json = cell.to_string();
        if json.len() <= cell_bytes {
            continue;
        }
        let mut end = cell_bytes;
        while !json.is_char_boundary(end) {
            end -= 1;
        }
        json.truncate(end);
        *cell = Value::String(json);
        item.truncated_cells.push((*name).to_owned());
    }
}

fn item_size(item: &RowItem) -> usize {
    size(item).saturating_add(COMMA)
}

/// The compact JSON size of `value`, as the Reference_Viewer's
/// `get_json_size` measures it.
fn size(value: &impl Serialize) -> usize {
    let mut count = Count(0);
    // String-keyed JSON cannot fail to serialize. Counting an impossible
    // failure as oversized truncates instead of passing the limit.
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0,
        Err(_) => usize::MAX,
    }
}

struct Count(usize);

impl io::Write for Count {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "truncate_tests.rs"]
mod tests;
