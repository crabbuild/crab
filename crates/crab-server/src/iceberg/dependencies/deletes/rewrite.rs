//! Prove data preservation on retained replace edges. Decode the changed
//! files only. Project primitives through the replacement schema and
//! compare nested values within a common physical shape.

mod avro;

use std::{collections::BTreeMap, ops::Range, sync::Arc};

use blake3::Hasher;
use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use crab_storage::Store;
use parquet::{
    basic::{ConvertedType, LogicalType, Repetition, Type as Physical},
    column::reader::{ColumnReader, ColumnReaderImpl, get_column_reader},
    data_type::{AsBytes, DataType},
    file::{
        metadata::{ColumnChunkMetaData, ParquetMetaDataReader},
        serialized_reader::SerializedPageReader,
    },
    schema::types::Type,
};
use rusqlite::Connection;

use super::super::{
    CatalogError, MAX_AVRO_BYTES, Partition, invalid, manifest_cache,
    physical::{self, Claim, Format, ROW_ID, UPDATED},
    scalar,
    source::Source,
};
use super::{Data, Snapshot, Verifier};

struct Input {
    path: String,
    source: Arc<Source>,
    claim: Claim,
    partition: [u8; 32],
    scope: Arc<Partition>,
    data: Data,
    before: bool,
}

// The physical verifier already observed every source on this walk. A
// receipt is valid only if those observations cover the exact same rows,
// including legacy position masks that live outside the physical cache.
fn receipt(inputs: &[Input], ids: bool, context: [u8; 32]) -> Option<[u8; 32]> {
    let mut hash = Hasher::new_derive_key("crab/iceberg/replace/v2");
    hash.update(&[u8::from(ids)]).update(&context);
    for file in inputs {
        let context = (
            file.before,
            file.source.binding()?,
            file.source.version()?,
            file.claim,
            file.partition,
            file.data.first,
        );
        hash.update(&manifest_cache::key(file.path.as_bytes(), context).ok()?);
        for mask in [&file.data.deleted, &file.data.rows.matches] {
            hash.update(&(mask.serialized_size() as u64).to_le_bytes());
            mask.serialize_into(&mut hash).ok()?;
        }
    }
    Some(*hash.finalize().as_bytes())
}

pub(super) async fn verify(
    store: &Store,
    verified: &Verifier<'_>,
    before: Vec<(&str, &Data)>,
    after: Vec<(&str, &Data)>,
    ids: bool,
    snapshot: &Snapshot,
) -> Result<(), CatalogError> {
    let mut inputs = Vec::new();
    for (before, files) in [(true, before), (false, after)] {
        for (path, data) in files {
            let (source, claim, scope) = verified.rewrite_source(path)?;
            let partition = manifest_cache::key(&[], &scope)
                .map_err(|_| invalid(path, "Invalid Iceberg rewrite partition"))?;
            inputs.push(Input {
                path: path.to_owned(),
                source,
                claim,
                partition,
                scope,
                data: data.clone(),
                before,
            });
        }
    }
    if inputs.is_empty() {
        return Ok(());
    }
    let cache = verified.index();
    let (schema, specs) = verified.rewrite_context(snapshot.schema_id)?;
    let context = cache
        .enabled()
        .then(|| manifest_cache::key(&[], (schema, specs, snapshot.sequence_number)).ok())
        .flatten();
    let (inputs, key) = tokio::task::spawn_blocking(move || {
        let key = context.and_then(|key| receipt(&inputs, ids, key));
        (inputs, key)
    })
    .await
    .map_err(|_| CatalogError::Internal("Iceberg rewrite digest failed".into()))?;
    if let Some(key) = key
        && let Ok(Some(true)) = cache
            .run(move |db| manifest_cache::lookup::<bool>(db?, &key))
            .await
    {
        return Ok(());
    }

    let schema = schema.clone();
    let (mut comparison, columns) = physical::decode("rewrite", move || {
        let mut columns = BTreeMap::new();
        for field in schema["fields"]
            .as_array()
            .ok_or("Missing Iceberg rewrite schema fields")?
        {
            let id = i32::try_from(
                field["id"]
                    .as_i64()
                    .ok_or("Missing Iceberg rewrite field ID")?,
            )?;
            if let Some(column) = scalar::Column::projected(id, field)?
                && columns.insert(id, column).is_some()
            {
                return Err("Duplicate Iceberg rewrite column".into());
            }
        }
        Ok((Comparison::new()?, columns))
    })
    .await?;
    for input in inputs {
        let path = input.path.clone();
        comparison.columns.clone_from(&columns);
        for column in comparison.columns.values_mut() {
            column
                .bind_identity(specs, &input.scope)
                .map_err(|e| invalid(&path, &format!("Invalid rewrite partition: {e}")))?;
        }
        comparison.new_file =
            !input.before && input.claim.file_sequence == snapshot.sequence_number;
        if input.claim.format == Format::Avro {
            let bytes = input.source.read(store, &path, 0..input.claim.size).await?;
            comparison = physical::decode(&path, move || {
                comparison.avro(&input, &bytes, ids)?;
                Ok(comparison)
            })
            .await?;
            continue;
        }
        let input = Arc::new(input);
        let (footer, end, tail) = physical::footer(store, &input.source, &path, None).await?;
        let start = input.claim.size - tail.len() as u64;
        let count = input.claim.rows;
        let (state, groups) = physical::decode(&path, move || {
            let groups = comparison.plan(&footer, end, count)?;
            Ok((comparison, groups))
        })
        .await?;
        comparison = state;
        for group in groups {
            let range = group.range.clone();
            let bytes = if range.start >= start {
                tail.slice((range.start - start) as usize..(range.end - start) as usize)
            } else {
                input.source.read(store, &path, range).await?
            };
            let file = input.clone();
            comparison = physical::decode(&path, move || {
                comparison.add(&file, group, bytes, ids)?;
                Ok(comparison)
            })
            .await?;
        }
    }
    physical::decode("rewrite", move || comparison.finish()).await?;
    if let Some(key) = key {
        let _ = cache
            .run(move |db| {
                if let Some(db) = db {
                    manifest_cache::save(db, &key, &true);
                }
            })
            .await;
    }
    Ok(())
}

struct Group {
    offset: u64,
    rows: usize,
    range: Range<u64>,
    columns: Vec<(ColumnChunkMetaData, Range<u64>)>,
    levels: Arc<Levels>,
}

#[derive(PartialEq)]
struct Field {
    id: Option<i32>,
    depth: u16,
    repeated: bool,
    logical: Option<LogicalType>,
    converted: ConvertedType,
    primitive: Option<(Physical, i32, i32, i32)>,
}

type Levels = BTreeMap<i32, Vec<u16>>;

// Writers can strengthen optional fields to required when there are no
// nulls. Translate physical definition levels to the depth of the first
// absent node, or the full path length for a present leaf.
fn describe(
    field: &Type,
    depth: u16,
    path: &mut Vec<u16>,
    fields: &mut Vec<Field>,
    levels: &mut Levels,
) -> ParseResult<()> {
    let info = field.get_basic_info();
    let id = info.has_id().then(|| info.id());
    let next = depth
        .checked_add(1)
        .ok_or("Iceberg rewrite path too deep")?;
    if info.repetition() != Repetition::REQUIRED {
        path.push(depth);
    }
    let primitive = match field {
        Type::PrimitiveType {
            physical_type,
            type_length,
            scale,
            precision,
            ..
        } => {
            let id = id.ok_or("Missing Iceberg rewrite leaf ID")?;
            let mut mapping = path.clone();
            mapping.push(next);
            if levels.insert(id, mapping).is_some() {
                return Err("Duplicate Iceberg rewrite column ID".into());
            }
            Some((*physical_type, *type_length, *scale, *precision))
        }
        Type::GroupType { .. } => None,
    };
    fields.push(Field {
        id,
        depth,
        repeated: info.repetition() == Repetition::REPEATED,
        logical: info.logical_type_ref().cloned(),
        converted: info.converted_type(),
        primitive,
    });
    if let Type::GroupType {
        fields: children, ..
    } = field
    {
        for child in children {
            describe(child, next, path, fields, levels)?;
        }
    }
    if info.repetition() != Repetition::REQUIRED {
        path.pop();
    }
    Ok(())
}

#[derive(PartialEq)]
enum Shape {
    Scalars,
    Parquet(Vec<Field>),
    Avro(Vec<u8>),
}

struct Comparison {
    db: Connection,
    schema: Option<Shape>,
    columns: BTreeMap<i32, scalar::Column>,
    new_file: bool,
}

impl Input {
    fn accept(
        &self,
        statement: &mut rusqlite::Statement<'_>,
        ids: bool,
        pos: u64,
        stored: Option<u64>,
        mut row: Hasher,
    ) -> ParseResult<()> {
        if self.data.deleted.contains(pos) || self.data.rows.matches.contains(pos) {
            return Ok(());
        }
        row.update(&self.partition);
        if ids {
            let first = self
                .data
                .first
                .ok_or("Missing Iceberg rewrite row allocation")?;
            row.update(&stored.unwrap_or(first + pos).to_le_bytes());
        }
        if statement.execute([row.finalize().as_bytes().as_slice()])? != 1 {
            return Err("Iceberg rewrite changed live row values or partitions".into());
        }

        Ok(())
    }
}

impl Comparison {
    fn require_shape(&mut self, schema: Shape) -> ParseResult<()> {
        // Do not silently equate a dropped field with a null or a default.
        if self.schema.as_ref().is_some_and(|prior| prior != &schema) {
            return Err("Cannot verify an Iceberg rewrite across physical schemas".into());
        }
        self.schema = Some(schema);
        Ok(())
    }

    fn statement(&self, before: bool) -> ParseResult<rusqlite::CachedStatement<'_>> {
        Ok(self.db.prepare_cached(if before {
            "INSERT INTO live VALUES (?1,1) ON CONFLICT(digest) DO UPDATE SET n=n+1"
        } else {
            "UPDATE live SET n=n-1 WHERE digest=?1 AND n>0"
        })?)
    }

    fn new() -> ParseResult<Self> {
        // A private SQLite temporary database can spill to disk. Keep only
        // fingerprints and multiplicities, never the original row contents.
        let db = Connection::open("")?;
        db.execute_batch(
            "PRAGMA cache_size=-8192;
             CREATE TABLE live(digest BLOB PRIMARY KEY, n INTEGER NOT NULL) WITHOUT ROWID;
             BEGIN;",
        )?;
        Ok(Self {
            db,
            schema: None,
            columns: BTreeMap::new(),
            new_file: false,
        })
    }

    fn plan(&mut self, footer: &[u8], end: u64, count: u64) -> ParseResult<Vec<Group>> {
        let metadata = ParquetMetaDataReader::decode_metadata(footer)?;
        let file = metadata.file_metadata();
        let mut schema = Vec::new();
        for field in file.schema().get_fields() {
            let info = field.get_basic_info();
            if !info.has_id() {
                return Err("Missing Iceberg rewrite field ID".into());
            }
            if matches!(info.id(), ROW_ID | UPDATED) {
                if !field.is_primitive() {
                    return Err("Invalid Iceberg lineage field".into());
                }
            } else {
                schema.push(field.clone());
            }
        }
        schema.sort_by_key(|field| field.get_basic_info().id());
        if schema.is_empty()
            || schema
                .windows(2)
                .any(|w| w[0].get_basic_info().id() == w[1].get_basic_info().id())
        {
            return Err("Invalid Iceberg rewrite schema".into());
        }
        let mut levels = Levels::new();
        let mut fields = Vec::new();
        for field in schema {
            if self.columns.contains_key(&field.get_basic_info().id()) {
                if !field.is_primitive()
                    || field.get_basic_info().repetition() == Repetition::REPEATED
                {
                    return Err("Expected a primitive Iceberg rewrite field".into());
                }
            } else {
                describe(&field, 0, &mut Vec::new(), &mut fields, &mut levels)?;
            }
        }
        self.require_shape(if fields.is_empty() {
            Shape::Scalars
        } else {
            Shape::Parquet(fields)
        })?;
        let levels = Arc::new(levels);
        let mut groups = Vec::new();
        let mut offset = 0_u64;
        for group in metadata.row_groups() {
            let rows = usize::try_from(group.num_rows())?;
            let mut range = end..0;
            let mut columns = Vec::new();
            let mut budget = 128_u64 << 20;
            for column in group.columns() {
                let part = physical::column_range(column, end, group.num_rows())?;
                let desc = column.column_descr();
                let info = desc.self_type().get_basic_info();
                if !info.has_id()
                    || (matches!(info.id(), ROW_ID | UPDATED) && desc.path().parts().len() != 1)
                {
                    return Err("Invalid Iceberg rewrite leaf ID".into());
                }
                if info.id() == UPDATED {
                    continue;
                }
                budget = budget
                    .checked_sub(
                        (part.end - part.start).max(u64::try_from(column.uncompressed_size())?),
                    )
                    .ok_or("Iceberg rewrite row group exceeds memory budget")?;
                if desc.max_rep_level() > 0 && column.num_values() > 2_000_000 {
                    return Err("Oversized repeated Iceberg rewrite column".into());
                }
                range.start = range.start.min(part.start);
                range.end = range.end.max(part.end);
                columns.push((physical::rebase(column, part.start)?, part));
            }
            columns.sort_by_key(|(col, _)| col.column_descr().self_type().get_basic_info().id());
            if columns.is_empty() || range.end - range.start > 128 << 20 {
                return Err("Invalid Iceberg rewrite column layout".into());
            }
            if rows != 0 {
                groups.push(Group {
                    offset,
                    rows,
                    range,
                    columns,
                    levels: levels.clone(),
                });
            }
            offset = offset
                .checked_add(rows as u64)
                .ok_or("Iceberg rewrite row count overflow")?;
        }
        if offset != count || u64::try_from(file.num_rows())? != count {
            return Err("Invalid Iceberg rewrite row count".into());
        }
        Ok(groups)
    }

    fn add(&mut self, file: &Input, group: Group, bytes: Bytes, ids: bool) -> ParseResult<()> {
        let mut readers = Vec::new();
        let mut scalar_readers = BTreeMap::new();
        for (column, part) in group.columns {
            let bytes = bytes.slice(
                (part.start - group.range.start) as usize..(part.end - group.range.start) as usize,
            );
            let desc = column.column_descr_ptr();
            let pages = SerializedPageReader::new(Arc::new(bytes), &column, group.rows, None)?;
            let reader = get_column_reader(desc.clone(), Box::new(pages));
            let id = desc.self_type().get_basic_info().id();
            if let Some(field) = self.columns.get(&id) {
                field.parquet(&desc)?;
                if desc.path().parts().len() != 1
                    || scalar_readers
                        .insert(id, (reader, desc.max_def_level()))
                        .is_some()
                {
                    return Err("Ambiguous scalar Iceberg rewrite column".into());
                }
            } else {
                readers.push((reader, desc));
            }
        }
        let mut statement = self.statement(file.before)?;
        let mut start = 0;
        loop {
            let len = (group.rows - start).min(1024);
            let offset = group.offset + start as u64;
            let mut batch = vec![Hasher::new(); len];
            let mut stored = vec![None; len];
            // Both encodings hash the requested scalars in field-ID order,
            // including fields that predate the physical file.
            for (&id, field) in &self.columns {
                if let Some((reader, level)) = scalar_readers.get_mut(&id) {
                    let mut budget = 32_u64 << 20;
                    let cells = scalar::read(reader, field, *level, len, &mut budget)?;
                    for (row, cell) in batch.iter_mut().zip(cells) {
                        field.digest(&cell, row)?;
                    }
                } else {
                    let value = field.missing_value(self.new_file)?;
                    for row in &mut batch {
                        field.digest(&value, row)?;
                    }
                }
            }
            for (reader, desc) in &mut readers {
                use ColumnReader::*;
                let id = desc.self_type().get_basic_info().id();
                let depths = if id == ROW_ID {
                    None
                } else {
                    Some(
                        group
                            .levels
                            .get(&id)
                            .ok_or("Unknown Iceberg rewrite leaf")?
                            .as_slice(),
                    )
                };
                let mut column = Column {
                    batch: &mut batch,
                    stored: &mut stored,
                    depths,
                    definition: desc.max_def_level(),
                    repetition: desc.max_rep_level(),
                };
                match reader {
                    BoolColumnReader(r) => column.read(r)?,
                    Int32ColumnReader(r) => column.read(r)?,
                    Int64ColumnReader(r) => column.read(r)?,
                    FloatColumnReader(r) => column.read(r)?,
                    DoubleColumnReader(r) => column.read(r)?,
                    ByteArrayColumnReader(r) => column.read(r)?,
                    FixedLenByteArrayColumnReader(r) => column.read(r)?,
                    Int96ColumnReader(_) => return Err("Unsupported INT96 rewrite column".into()),
                }
            }
            if len == 0 {
                break;
            }
            for (index, row) in batch.into_iter().enumerate() {
                let pos = offset + index as u64;
                file.accept(&mut statement, ids, pos, stored[index], row)?;
            }
            start += len;
        }
        Ok(())
    }

    fn finish(self) -> ParseResult<()> {
        if self
            .db
            .query_row("SELECT EXISTS(SELECT 1 FROM live WHERE n<>0)", [], |row| {
                row.get::<_, bool>(0)
            })?
        {
            return Err("Iceberg rewrite dropped live row values".into());
        }
        Ok(())
    }
}

struct Column<'a> {
    batch: &'a mut [Hasher],
    stored: &'a mut [Option<u64>],
    depths: Option<&'a [u16]>,
    definition: i16,
    repetition: i16,
}

impl Column<'_> {
    fn read<T: DataType>(&mut self, reader: &mut ColumnReaderImpl<T>) -> ParseResult<()> {
        let mut defs = Vec::new();
        let mut reps = Vec::new();
        let mut values = Vec::new();
        let (rows, _, levels) = reader.read_records(
            self.batch.len().max(1),
            Some(&mut defs),
            Some(&mut reps),
            &mut values,
        )?;
        if rows != self.batch.len()
            || (self.definition > 0 && defs.len() != levels)
            || (self.repetition > 0 && reps.len() != levels)
        {
            return Err("Invalid Iceberg rewrite column length".into());
        }
        let mut values = values.iter();
        let mut index = 0;
        for i in 0..levels {
            let def = defs.get(i).copied().unwrap_or(0);
            let rep = reps.get(i).copied().unwrap_or(0);
            if !(0..=self.definition).contains(&def)
                || !(0..=self.repetition).contains(&rep)
                || (i == 0 && rep != 0)
            {
                return Err("Invalid Iceberg rewrite levels".into());
            }
            if i > 0 && rep == 0 {
                index += 1;
            }
            let row = self
                .batch
                .get_mut(index)
                .ok_or("Excess Iceberg rewrite records")?;
            // Levels distinguish absent parents, explicit nulls, empty lists
            // and repeated elements. A zero repetition starts the next row.
            if let Some(depths) = self.depths {
                let depth = depths
                    .get(def as usize)
                    .ok_or("Invalid Iceberg rewrite definition")?;
                row.update(&rep.to_le_bytes()).update(&depth.to_le_bytes());
            }
            if def == self.definition {
                let bytes = values
                    .next()
                    .ok_or("Missing Iceberg rewrite value")?
                    .as_bytes();
                if self.depths.is_none() {
                    self.stored[index] = Some(u64::from_ne_bytes(bytes.try_into()?));
                } else {
                    row.update(&(bytes.len() as u64).to_le_bytes())
                        .update(bytes);
                }
            }
        }
        if index + usize::from(levels > 0) != rows || values.next().is_some() {
            return Err("Inconsistent Iceberg rewrite records".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parquet::schema::parser::parse_message_type;

    #[test]
    fn nested_definition_levels_track_which_node_is_absent_across_writers() {
        let paths = |parent: &str, child: &str| {
            let schema = parse_message_type(&format!(
                "message t {{ {parent} GROUP profile = 1 {{ {child} INT64 score = 2; }} }}"
            ))
            .unwrap();
            let mut fields = Vec::new();
            let mut levels = Levels::new();
            describe(
                &schema.get_fields()[0],
                0,
                &mut Vec::new(),
                &mut fields,
                &mut levels,
            )
            .unwrap();
            (fields, levels.remove(&2).unwrap())
        };
        let (optional, levels) = paths("OPTIONAL", "OPTIONAL");
        assert_eq!(levels, [0, 1, 2]);
        for (parent, child, expected) in [
            ("REQUIRED", "OPTIONAL", vec![1, 2]),
            ("OPTIONAL", "REQUIRED", vec![0, 2]),
            ("REQUIRED", "REQUIRED", vec![2]),
        ] {
            let (shape, levels) = paths(parent, child);
            assert!(shape == optional);
            assert_eq!(levels, expected);
        }
        assert!(paths("REPEATED", "OPTIONAL").0 != optional);
    }
}
