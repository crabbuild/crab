use crate::cells::repository::dataset_exports::{Field as Column, Schema as ExportSchema};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{BufRead, Write},
    path::PathBuf,
    sync::Arc,
};

use arrow_array::RecordBatch;
use arrow_json::writer::{JsonArray, WriterBuilder};
use arrow_schema::{DataType, Field, Schema};
use parquet::{
    arrow::{ArrowWriter, arrow_writer::ArrowWriterOptions},
    basic::{self, LogicalType, Repetition, Type as Physical},
    file::{metadata::KeyValue, properties::WriterProperties},
    schema::types::{SchemaDescriptor, Type},
};
use rusqlite::Connection;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::{ClassNames, Compression, Error, Feature, Features, Format, Options, PARQUET_BYTES};
use crab_server_dataset_conversion::{self as conversion, Budget, open};

pub(super) fn read(
    input: impl BufRead,
    format: Format,
    options: &Options,
    mut add: impl FnMut(Value) -> Result<(), Error>,
) -> Result<(), Error> {
    if format == Format::Arrow {
        for batch in arrow_ipc::reader::StreamReader::try_new(input, None)? {
            index_batch(&batch?, &mut add)?;
        }
        return Ok(());
    }
    conversion::read(input, format, options, add).map_err(|error| match error {
        conversion::Error::Input(message) => Error::Input(message),
        conversion::Error::Io(error) => Error::Io(error),
        conversion::Error::Csv(error) => Error::Csv(error),
        conversion::Error::Json(error) => Error::Json(error),
        conversion::Error::Sink(error) => error,
    })
}

impl Column {
    pub(super) fn of(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(_) => Self::Bool,
            Value::Number(number) if number.is_i64() => Self::Int,
            Value::Number(number) if number.is_u64() => Self::UInt,
            Value::Number(_) => Self::Double,
            Value::String(_) => Self::Text,
            Value::Array(_) | Value::Object(_) => Self::Json,
        }
    }

    pub(super) fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Null, value) | (value, Self::Null) => value,
            (left, right) if left == right => left,
            _ => Self::Json,
        }
    }

    fn arrow(self) -> DataType {
        match self {
            Self::Bool => DataType::Boolean,
            Self::Int => DataType::Int64,
            Self::UInt => DataType::UInt64,
            Self::Double => DataType::Float64,
            Self::Text | Self::Json | Self::Null => DataType::Utf8,
        }
    }

    fn schema(self, name: &str) -> Result<Arc<Type>, Error> {
        let (physical, logical) = match self {
            Self::Bool => (Physical::BOOLEAN, None),
            Self::Int => (Physical::INT64, None),
            Self::UInt => (Physical::INT64, Some(LogicalType::integer(64, false))),
            Self::Double => (Physical::DOUBLE, None),
            Self::Text => (Physical::BYTE_ARRAY, Some(LogicalType::String)),
            Self::Json | Self::Null => (Physical::BYTE_ARRAY, Some(LogicalType::Json)),
        };
        Ok(Arc::new(
            Type::primitive_type_builder(name, physical)
                .with_logical_type(logical)
                .with_repetition(Repetition::OPTIONAL)
                .build()?,
        ))
    }
}

fn columns(
    source: impl Iterator<Item = Result<impl AsRef<str>, Error>>,
    cancel: &CancellationToken,
) -> Result<BTreeMap<String, Column>, Error> {
    let mut columns = BTreeMap::<String, Column>::new();
    for row in source {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for (name, value) in serde_json::from_str::<Map<String, Value>>(row?.as_ref())? {
            if name.is_empty() || name.contains('\0') || name.len() > 256 {
                return Err(Error::Input(
                    "Parquet conversion requires nonempty column names",
                ));
            }
            let next = Column::of(&value);
            columns
                .entry(name)
                .and_modify(|column| *column = column.merge(next))
                .or_insert(next);
        }
        if columns.len() > 1024 {
            return Err(Error::Input("Dataset exceeds the Parquet column limit"));
        }
    }
    if columns.is_empty() {
        return Err(Error::Input("Dataset has no columns to convert"));
    }
    Ok(columns)
}

/// Arrow schema, writer options and the columns stored as JSON text.
type Plan = (Arc<Schema>, ArrowWriterOptions, Vec<String>);

fn plan(columns: BTreeMap<String, Column>) -> Result<Plan, Error> {
    let schema = Schema::new(
        columns
            .iter()
            .map(|(name, column)| Field::new(name, column.arrow(), true))
            .collect::<Vec<_>>(),
    );
    // The derived Parquet schema would annotate mixed and nested columns as
    // plain strings. Keep their JSON logical type so readers can decode them.
    let fields = columns
        .iter()
        .map(|(name, column)| column.schema(name))
        .collect::<Result<_, _>>()?;
    let root = Type::group_type_builder("dataset")
        .with_fields(fields)
        .build()?;
    let options =
        ArrowWriterOptions::new().with_parquet_schema(SchemaDescriptor::new(Arc::new(root)));
    let json = columns
        .into_iter()
        .filter(|(_, column)| matches!(column, Column::Json | Column::Null))
        .map(|(name, _)| name)
        .collect();
    Ok((Arc::new(schema), options, json))
}

struct Output<W = std::fs::File>(W, u64);

impl<W: Write> Write for Output<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        if buffer.len() as u64 > self.1 {
            return Err(std::io::Error::other(
                "Dataset output exceeds its staging limit",
            ));
        }
        let written = self.0.write(buffer)?;
        self.1 -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

// Both index engines must use the same representation, especially hex
// for binary media. The Parquet record API would encode it as base64.
pub(super) fn json_rows(batch: &RecordBatch) -> Result<Vec<Value>, Error> {
    let mut buf = Vec::new();
    let mut writer = WriterBuilder::new()
        .with_explicit_nulls(true)
        .build::<_, JsonArray>(&mut buf);
    writer.write(batch)?;
    writer.finish()?;
    drop(writer);
    Ok(serde_json::from_slice(&buf)?)
}

pub(super) fn index_batch(
    batch: &RecordBatch,
    mut add: impl FnMut(Value) -> Result<(), Error>,
) -> Result<(), Error> {
    for offset in (0..batch.num_rows()).step_by(512) {
        let slice = batch.slice(offset, (batch.num_rows() - offset).min(512));
        for row in json_rows(&slice)? {
            add(row)?;
        }
    }
    Ok(())
}

fn writer(
    path: PathBuf,
    schema: Arc<Schema>,
    options: ArrowWriterOptions,
) -> Result<ArrowWriter<Output>, Error> {
    parquet_writer(
        Output(std::fs::File::create(path)?, PARQUET_BYTES),
        schema,
        options,
    )
}

fn parquet_writer<W: Write + Send>(
    output: Output<W>,
    schema: Arc<Schema>,
    options: ArrowWriterOptions,
) -> Result<ArrowWriter<Output<W>>, Error> {
    // `datasets` reads the `huggingface` key from the file metadata as well as
    // from the embedded Arrow schema.
    let metadata = schema
        .metadata()
        .iter()
        .map(|(key, value)| KeyValue::new(key.clone(), value.clone()))
        .collect::<Vec<_>>();
    let properties = WriterProperties::builder()
        .set_compression(basic::Compression::ZSTD(Default::default()))
        .set_key_value_metadata((!metadata.is_empty()).then_some(metadata))
        .build();
    Ok(ArrowWriter::try_new_with_options(
        output,
        schema,
        options.with_properties(properties),
    )?)
}

// Only keep paths to labels. Build the name lookup once per split, since
// ClassLabel columns can have thousands of names and millions of rows.
enum Labels<'a> {
    Names(HashMap<&'a str, i64>),
    Fields(Vec<(&'a str, Self)>),
}

impl<'a> Labels<'a> {
    fn fields(columns: &'a [(String, Feature)]) -> Option<Self> {
        let mut fields = Vec::new();
        for (name, column) in columns {
            let mut feature = column;
            while let Feature::List(item, _) | Feature::Sequence(item, _) = feature {
                feature = item;
            }
            let labels = match feature {
                Feature::ClassLabel(names) => Self::Names(
                    names
                        .iter()
                        .enumerate()
                        .map(|(id, name)| (name.as_str(), id as i64))
                        .collect(),
                ),
                Feature::Struct(children) => {
                    let Some(labels) = Self::fields(children) else {
                        continue;
                    };
                    labels
                }
                _ => continue,
            };
            fields.push((name.as_str(), labels));
        }
        (!fields.is_empty()).then_some(Self::Fields(fields))
    }

    fn encode(&self, value: &mut Value) -> Result<(), Error> {
        // Sequence of structs is stored as a struct of lists. Recurse through
        // arrays on either side of the field lookup to handle both layouts.
        if let Value::Array(items) = value {
            return items.iter_mut().try_for_each(|item| self.encode(item));
        }
        match self {
            Self::Fields(fields) => {
                for (name, labels) in fields {
                    if let Some(child) = value.get_mut(*name) {
                        labels.encode(child)?;
                    }
                }
            }
            Self::Names(names) if !value.is_null() => {
                // datasets.ClassLabel resolves an exact name before trimming
                // whitespace or interpreting a numeric string as an ID.
                let id = match value.as_str() {
                    Some(text) => names
                        .get(text)
                        .or_else(|| names.get(text.trim()))
                        .copied()
                        .or_else(|| text.trim().parse().ok()),
                    None => value.as_i64(),
                };
                let id = id
                    .filter(|id| (-1..names.len() as i64).contains(id))
                    .ok_or(Error::Input("Invalid ClassLabel name or ID"))?;
                *value = Value::from(id);
            }
            Self::Names(_) => {}
        }
        Ok(())
    }
}

/// Write typed batches directly so the index, profile and export agree.
/// IPC carries its own schema, including nested types and HF metadata.
pub(super) fn typed(
    paths: &[PathBuf],
    output: PathBuf,
    format: Format,
    compression: Compression,
    options: &Options,
    budget: &mut Budget,
    mut add: impl FnMut(Value) -> Result<(), Error>,
) -> Result<ClassNames, Error> {
    if let Some(features) = &options.features {
        let labels = Labels::fields(features.columns());
        let schema = Arc::new(features.to_arrow());
        let mut output = writer(output, schema.clone(), ArrowWriterOptions::new())?;
        let mut decoder = arrow_json::ReaderBuilder::new(schema)
            .with_strict_mode(true)
            .build_decoder()?;
        let mut flush = |decoder: &mut arrow_json::reader::Decoder| -> Result<(), Error> {
            if let Some(batch) = decoder.flush()? {
                index_batch(&batch, &mut add)?;
                output.write(&batch)?;
                output.flush()?;
            }
            Ok(())
        };
        for path in paths {
            let input = open(std::fs::File::open(path)?, compression, budget)?;
            let mut count = 0;
            let mut bytes = 0;
            read(input, format, options, |mut row| {
                if let Some(labels) = &labels {
                    labels.encode(&mut row)?;
                }
                bytes += serde_json::to_vec(&row)?.len();
                decoder.serialize(&[row])?;
                count += 1;
                if count == 4096 || bytes >= 8 << 20 {
                    flush(&mut decoder)?;
                    count = 0;
                    bytes = 0;
                }
                Ok(())
            })?;
            flush(&mut decoder)?;
        }
        output.close()?;
        return Ok(features.class_names());
    }
    let mut stream = None;
    for path in paths {
        let input = open(std::fs::File::open(path)?, compression, budget)?;
        let reader = arrow_ipc::reader::StreamReader::try_new(input, None)?;
        let schema = reader.schema();
        if stream.is_none() {
            let sink = writer(output.clone(), schema.clone(), ArrowWriterOptions::new())?;
            stream = Some((schema.clone(), sink));
        }
        let (expected, sink) = stream.as_mut().ok_or(Error::Invalid)?;
        if *expected != schema {
            return Err(Error::Input(
                "Arrow files in this split have different schemas",
            ));
        }
        for batch in reader {
            let batch = batch?;
            index_batch(&batch, &mut add)?;
            sink.write(&batch)?;
            sink.flush()?;
        }
    }
    let (schema, sink) = stream.ok_or(Error::Invalid)?;
    sink.close()?;
    Ok(Features::arrow_class_names(&schema))
}

pub(super) fn write(
    db: &Connection,
    path: PathBuf,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let mut statement = db.prepare("SELECT json FROM rows ORDER BY ordinal")?;
    let read = |row: &rusqlite::Row<'_>| row.get::<_, String>(0);
    let columns = columns(
        statement
            .query_map([], read)?
            .map(|r| r.map_err(Error::from)),
        cancel,
    )?;
    let source = statement
        .query_map([], read)?
        .map(|r| r.map_err(Error::from));
    write_rows(
        source,
        columns,
        Output(std::fs::File::create(path)?, PARQUET_BYTES),
        cancel,
    )
}

pub(in crate::api::datasets) fn export_csv(
    text: &str,
    limit: u64,
    cancel: &CancellationToken,
    schema: Option<&ExportSchema>,
) -> Result<Vec<u8>, Error> {
    let mut fields = BTreeSet::new();
    if let Some(schema) = schema {
        fields.extend(schema.keys().cloned());
    }
    let rows = || text.lines().map(serde_json::from_str::<Map<String, Value>>);
    if schema.is_none() {
        for row in rows() {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            fields.extend(row?.into_iter().map(|(key, _)| key));
            if fields.len() > 1024 {
                return Err(Error::Input("Too many CSV columns"));
            }
        }
    }
    if fields.is_empty() || fields.len().saturating_mul(text.lines().count()) > 8_000_000 {
        return Err(Error::Input("Select a nonempty, narrower view"));
    }
    // Match the local CSV download for spreadsheet-sensitive strings,
    // including untrusted column headers. Negative numbers remain numbers.
    let escape = |s: &str| {
        if s.trim_start().starts_with(['=', '+', '@', '-']) || s.starts_with(['\t', '\r', '\n']) {
            format!("'{s}")
        } else {
            s.to_owned()
        }
    };
    let mut bytes = Vec::new();
    let mut writer = csv::Writer::from_writer(Output(&mut bytes, limit));
    writer.write_record(fields.iter().map(|name| escape(name)))?;
    for row in rows() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let row = row?;
        if row.keys().any(|name| !fields.contains(name)) {
            return Err(Error::Invalid);
        }
        for field in &fields {
            let value = match row.get(field) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => escape(s),
                Some(value) => value.to_string(),
            };
            writer.write_field(value)?;
        }
        writer.write_record(None::<&[u8]>)?;
    }
    writer.flush()?;
    drop(writer);
    Ok(bytes)
}

// Use the index conversion schema, including JSON annotations and exact
// integer types, for a filtered stream in its selected order.
pub(in crate::api::datasets) fn export_parquet(
    text: &str,
    limit: u64,
    cancel: &CancellationToken,
    schema: Option<&ExportSchema>,
) -> Result<Vec<u8>, Error> {
    let columns = match schema {
        None => columns(text.lines().map(Ok), cancel)?,
        Some(schema) => schema.clone(),
    };
    if columns.len().saturating_mul(text.lines().count()) > 8_000_000 {
        return Err(Error::Input("Too many projected cells"));
    }
    let mut out = Vec::new();
    write_rows(
        text.lines().map(Ok),
        columns,
        Output(&mut out, limit),
        cancel,
    )?;
    Ok(out)
}

fn write_rows(
    mut source: impl Iterator<Item = Result<impl AsRef<str>, Error>>,
    columns: BTreeMap<String, Column>,
    output: Output<impl Write + Send>,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let (schema, options, json) = plan(columns)?;
    let mut output = parquet_writer(output, schema.clone(), options)?;
    let mut decoder = arrow_json::ReaderBuilder::new(schema)
        .with_strict_mode(true)
        .build_decoder()?;
    loop {
        let mut batch = Vec::new();
        let mut bytes = 0;
        while batch.len() < 4096 && bytes < 8 * 1024 * 1024 {
            let Some(row) = source.next() else { break };
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let text = row?;
            bytes += text.as_ref().len();
            let mut row = serde_json::from_str::<Map<String, Value>>(text.as_ref())?;
            for name in &json {
                if let Some(value) = row.get_mut(name).filter(|value| !value.is_null()) {
                    *value = Value::String(value.to_string());
                }
            }
            batch.push(row);
        }
        if batch.is_empty() {
            break;
        }
        decoder.serialize(&batch)?;
        let records = decoder.flush()?.ok_or(Error::Invalid)?;
        output.write(&records)?;
        // One row group per bounded batch keeps writer memory within the batch budget.
        output.flush()?;
    }
    output.close()?;
    Ok(())
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod tests;
