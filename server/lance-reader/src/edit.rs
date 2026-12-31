//! Build one uncommitted Git delta from edits to live rows of a pinned Lance table.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    sync::Arc,
};

use arrow_array::RecordBatch;
use arrow_json::{
    ReaderBuilder,
    writer::{JsonArray, WriterBuilder},
};
use arrow_schema::{DataType, Field, Schema};
use base64::{Engine, engine::general_purpose::STANDARD};
use lance::{
    Dataset,
    dataset::{CommitBuilder, InsertBuilder, WriteMode, WriteParams},
};
use lance_core::utils::deletion::OffsetMapper;
use lance_table::{
    io::deletion::relative_deletion_file_path,
    transaction::{Operation, Transaction, UpdateMode},
};
use object_store::{ObjectStore, ObjectStoreExt, memory::InMemory};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{GetOptions, Path, Result, WrappingObjectStore, open, read, transaction::introduced};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Change {
    Append { values: String },
    Update { row_idx: u64, values: String },
    Delete { row_idx: u64 },
}

#[derive(Debug)]
struct Scratch(Arc<InMemory>);

impl WrappingObjectStore for Scratch {
    fn wrap(&self, _: &str, _: Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore> {
        self.0.clone()
    }
}

fn supported(ty: &DataType) -> bool {
    use DataType::*;
    match ty {
        Utf8 | LargeUtf8 | Boolean | Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32
        | UInt64 | Float32 | Float64 => true,
        List(field) | LargeList(field) | FixedSizeList(field, _) => supported(field.data_type()),
        _ => false,
    }
}

fn valid(field: &Field, value: &Value) -> bool {
    use DataType::*;
    if value.is_null() {
        return field.is_nullable();
    }
    match field.data_type() {
        Boolean => value.is_boolean(),
        Utf8 | LargeUtf8 => value.is_string(),
        Int8 | Int16 | Int32 | Int64 => value.is_i64(),
        UInt8 | UInt16 | UInt32 | UInt64 => value.is_u64(),
        Float32 => value.as_f64().is_some_and(|n| (n as f32).is_finite()),
        Float64 => value.is_number(),
        List(item) | LargeList(item) | FixedSizeList(item, _) => value.as_array().is_some_and(|items| {
            !matches!(field.data_type(), FixedSizeList(_, size) if items.len() != *size as usize)
                && items.iter().all(|v| valid(item, v))
        }),
        _ => false,
    }
}

fn decode(schema: &Arc<Schema>, rows: &[Value]) -> Option<RecordBatch> {
    if !rows.iter().all(|row| {
        schema
            .fields()
            .iter()
            .all(|field| valid(field, &row[field.name()]))
    }) {
        return None;
    }
    let mut decoder = ReaderBuilder::new(schema.clone())
        .with_batch_size(100)
        .with_strict_mode(true)
        .build_decoder()
        .ok()?;
    decoder.serialize(rows).ok()?;
    decoder.flush().ok()?
}

fn encode(batch: &RecordBatch) -> Result<Vec<Value>> {
    let mut writer = WriterBuilder::new()
        .with_explicit_nulls(true)
        .build::<_, JsonArray>(Vec::new());
    writer.write(batch)?;
    writer.finish()?;
    Ok(serde_json::from_slice(&writer.into_inner())?)
}

fn invalid(reason: &str) -> Result<()> {
    writeln!(io::stdout().lock(), "{}", json!(["invalid", reason]))?;
    Ok(())
}

pub(super) async fn process(
    source: &Dataset,
    rows: usize,
    input: &[u8],
    writer: Arc<super::Session>,
) -> Result<()> {
    let schema = Arc::new(Schema::from(source.schema()));
    if source.manifest().version >= i64::MAX as u64
        || !schema.fields().iter().all(|f| supported(f.data_type()))
    {
        return invalid("schema");
    }
    if super::transaction::indices(source).await.is_err() {
        return invalid("schema");
    }
    let Ok(changes) = serde_json::from_slice::<Vec<Change>>(input) else {
        return invalid("values");
    };
    if !(1..=100).contains(&changes.len()) {
        return invalid("limit");
    }
    let mut indices = BTreeSet::new();
    for change in &changes {
        if let Change::Update { row_idx, .. } | Change::Delete { row_idx } = change
            && (*row_idx >= rows as u64 || !indices.insert(*row_idx))
        {
            return invalid("row");
        }
    }
    let mut originals = BTreeMap::new();
    if !indices.is_empty() {
        let ids = indices.iter().copied().collect::<Vec<_>>();
        let batch = source.take(&ids, source.schema().clone()).await?;
        let values = encode(&batch)?;
        // Refuse lossy JSON round trips (e.g. non-finite floats). Untouched
        // columns must retain their original values on a partial update.
        if values.len() != ids.len()
            || decode(&schema, &values).as_ref().map(RecordBatch::columns) != Some(batch.columns())
        {
            return invalid("schema");
        }
        originals.extend(ids.into_iter().zip(values));
    }
    let mut diff = Vec::new();
    let mut writes = Vec::new();
    let mut targets = Vec::new();
    for change in changes {
        let mut entry = json!({});
        let mut row = json!({});
        if let Change::Update { row_idx, .. } | Change::Delete { row_idx } = change {
            row = originals.remove(&row_idx).ok_or("missing row")?;
            entry = json!({"row_idx":row_idx,"before":serde_json::to_string(&row)?});
        }
        if let Change::Append { values } | Change::Update { values, .. } = change {
            let Ok(Value::Object(patch)) = serde_json::from_str(&values) else {
                return invalid("values");
            };
            row.as_object_mut().ok_or("invalid original")?.extend(patch);
            writes.push(row);
            targets.push(diff.len());
        }
        diff.push(entry);
    }
    let batch = if writes.is_empty() {
        None
    } else {
        let Some(batch) = decode(&schema, &writes) else {
            return invalid("values");
        };
        for (target, stored) in targets.into_iter().zip(encode(&batch)?) {
            let entry = &mut diff[target];
            entry["after"] = Value::String(serde_json::to_string(&stored)?);
            if entry["after"] == entry["before"] {
                return invalid("values");
            }
        }
        Some(batch)
    };
    let Some(files) = stage(source, &indices, batch, writer).await? else {
        return invalid("limit");
    };
    let body = serde_json::to_vec(&json!({"files":files,"diff":diff}))?;
    if body.len() > 16 << 20 {
        return invalid("limit");
    }
    let mut output = io::stdout().lock();
    writeln!(output, "{}", json!(["draft", body.len(), rows]))?;
    output.write_all(&body)?;
    Ok(())
}

async fn seed(store: &InMemory, path: &Path) -> Result<()> {
    let bytes = read(path.clone(), GetOptions::default())?.bytes().await?;
    store.put(path, bytes.into()).await?;
    Ok(())
}

async fn stage(
    source: &Dataset,
    indices: &BTreeSet<u64>,
    batch: Option<RecordBatch>,
    writer: Arc<super::Session>,
) -> Result<Option<BTreeMap<String, String>>> {
    // Keep writes in a separate session. Only the parent manifest and touched
    // deletion vectors are needed here. Data files remain in the pinned repo.
    let store = Arc::new(InMemory::new());
    seed(&store, &source.manifest_location().path).await?;
    let version = source.manifest().version;
    let local = Arc::new(open(Arc::new(Scratch(store.clone())), version, writer).await?);
    let mut removed_fragment_ids = Vec::new();
    let mut updated_fragments = Vec::new();
    let mut start = 0u64;
    for fragment in local.get_fragments() {
        let meta = fragment.metadata();
        let end = start + meta.num_rows().ok_or("missing row count")? as u64;
        let offsets = indices
            .range(start..end)
            .map(|i| u32::try_from(i - start))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        start = end;
        if offsets.is_empty() {
            continue;
        }
        let id = meta.id;
        if let Some(deletion) = &meta.deletion_file {
            let path = relative_deletion_file_path(id, deletion);
            seed(&store, &Path::from(format!("table/{path}"))).await?;
        }
        // UI offsets count live rows. Lance deletion vectors use physical
        // offsets, and OffsetMapper requires monotonically increasing input.
        let mut mapper = fragment.get_deletion_vector().await?.map(OffsetMapper::new);
        let physical = offsets
            .into_iter()
            .map(|i| mapper.as_mut().map_or(i, |m| m.map_offset(i)));
        if let Some(updated) = fragment.extend_deletions(physical).await? {
            updated_fragments.push(updated.metadata().clone());
        } else {
            removed_fragment_ids.push(id);
        }
    }
    let operation = if let Some(batch) = batch {
        let params = WriteParams {
            mode: WriteMode::Append,
            ..Default::default()
        };
        let insert = InsertBuilder::new(local.clone())
            .with_params(&params)
            .execute_uncommitted(vec![batch])
            .await?;
        let Operation::Append { fragments } = insert.operation else {
            return Err("expected append".into());
        };
        if indices.is_empty() {
            Operation::Append { fragments }
        } else {
            Operation::Update {
                removed_fragment_ids,
                updated_fragments,
                new_fragments: fragments,
                fields_modified: vec![],
                compacted_sstables: vec![],
                fields_for_preserving_frag_bitmap: vec![],
                update_mode: Some(UpdateMode::RewriteRows),
                inserted_rows_filter: None,
                updated_fragment_offsets: None,
            }
        }
    } else {
        Operation::Delete {
            updated_fragments,
            deleted_fragment_ids: removed_fragment_ids,
            predicate: String::new(),
        }
    };
    let next = CommitBuilder::new(local)
        .with_skip_auto_cleanup(true)
        .execute(Transaction::new(version, operation, None))
        .await?;
    let manifest = next.manifest();
    if manifest.version != version + 1 {
        return Err("unexpected version".into());
    }
    let added = introduced(source.manifest(), &next)?;
    if added.len() > 64 || manifest.fragments.len() > 1000 {
        return Ok(None);
    }
    let mut files = BTreeMap::new();
    let mut remaining = 4usize << 20;
    for path in added {
        let bytes = store
            .get(&Path::from(format!("table/{path}")))
            .await?
            .bytes()
            .await?;
        if bytes.is_empty()
            || (!path.starts_with("data/") && bytes.len() > 900 * 1024)
            || bytes.len() > remaining
        {
            return Ok(None);
        }
        remaining -= bytes.len();
        files.insert(path, STANDARD.encode(bytes));
    }
    Ok(Some(files))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_preserve_large_ids_and_normalize_vectors_to_the_stored_precision() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::UInt64, false),
            Field::new(
                "embedding",
                DataType::new_fixed_size_list(DataType::Float32, 2, false),
                true,
            ),
        ]));
        let rows = [
            json!({"id":u64::MAX, "embedding":[1.000000001, 0.5]}),
            json!({"id":1, "embedding":null}),
        ];
        let stored = encode(&decode(&schema, &rows).unwrap()).unwrap();
        assert_eq!(
            stored,
            [
                json!({"id":u64::MAX, "embedding":[1.0, 0.5]}),
                rows[1].clone(),
            ]
        );
    }

    #[test]
    fn edits_reject_coercion_unknown_columns_and_malformed_vectors() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int8, false),
            Field::new(
                "embedding",
                DataType::new_fixed_size_list(DataType::Float32, 2, false),
                true,
            ),
        ]));
        for row in [
            json!({"id":"1"}),
            json!({"id":1.5}),
            json!({"id":128}),
            json!({"id":null}),
            json!({"id":1, "unknown":true}),
            json!({"id":1, "embedding":[1]}),
            json!({"id":1, "embedding":[null, 2]}),
            json!({"id":1, "embedding":[1e100, 2]}),
        ] {
            assert!(
                decode(&schema, std::slice::from_ref(&row)).is_none(),
                "{row}"
            );
        }
    }
}
