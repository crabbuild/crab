use crate::cells::repository::dataset_exports::{Field as Column, Schema as ExportSchema};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{BufRead, BufReader, Read, Write},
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
use serde::de::{
    DeserializeSeed, Deserializer, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::{
    ClassNames, Compression, Error, Feature, Features, Format, PARQUET_BYTES, SOURCE_LIMIT,
    options::{Encoding, HeaderRow, Options},
};

/// Decompressed bytes left for one Split. Readers wrap the stop in their own
/// error types, so callers ask `check` for the cause after a read.
pub(super) struct Budget {
    remaining: u64,
    exceeded: bool,
}

impl Budget {
    pub(super) fn new(bytes: u64) -> Self {
        Self {
            remaining: bytes,
            exceeded: false,
        }
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        if self.exceeded {
            return Err(Error::Input(SOURCE_LIMIT));
        }
        Ok(())
    }
}

/// Opens one staged Data_File, decompressing it as its suffix declares and
/// charging the decompressed bytes to `budget`.
pub(super) fn open(
    file: std::fs::File,
    compression: Compression,
    budget: &mut Budget,
) -> Result<impl BufRead + '_, Error> {
    let file = BufReader::new(file);
    // Multi-member decoders match Python `gzip` and `bz2`, which read
    // concatenated streams; `zstd` decodes every frame by default.
    let inner: Box<dyn Read> = match compression {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(file)),
        Compression::Zstd => Box::new(zstd::Decoder::with_buffer(file)?),
        Compression::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(file)),
    };
    Ok(BufReader::new(Limited { inner, budget }))
}

struct Limited<'a> {
    inner: Box<dyn Read>,
    budget: &'a mut Budget,
}

impl Read for Limited<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        // Ask for at most one byte past the budget, so a decompression bomb
        // stops at the limit instead of expanding into memory or disk.
        let wanted = usize::try_from(self.budget.remaining.saturating_add(1))
            .map_or(buffer.len(), |limit| limit.min(buffer.len()));
        let read = self.inner.read(&mut buffer[..wanted])?;
        let Some(remaining) = self.budget.remaining.checked_sub(read as u64) else {
            self.budget.exceeded = true;
            return Err(std::io::Error::other(SOURCE_LIMIT));
        };
        self.budget.remaining = remaining;
        Ok(read)
    }
}

/// Reads one Data_File with the Builder_Options its format's `datasets`
/// builder accepts. `datasets` 5.2.0 drops card keys the builder config
/// lacks (for example `sep` on JSON) with a warning, so those keys are
/// ignored here too.
pub(super) fn read(
    input: impl BufRead,
    format: Format,
    options: &Options,
    add: impl FnMut(Value) -> Result<(), Error>,
) -> Result<(), Error> {
    // Parquet and Arrow builders have no `encoding`.
    let encoding = options
        .encoding
        .as_ref()
        .filter(|_| !matches!(format, Format::Parquet | Format::Arrow));
    match encoding {
        Some(Encoding::Latin1) => rows(
            std::io::BufReader::new(Decode::new(input, Unit::Latin1)),
            format,
            options,
            add,
        ),
        Some(Encoding::Utf16) => rows(
            std::io::BufReader::new(Decode::new(input, Unit::Utf16(Utf16::default()))),
            format,
            options,
            add,
        ),
        Some(Encoding::Utf8) | None => rows(input, format, options, add),
    }
}

fn rows(
    mut input: impl BufRead,
    format: Format,
    options: &Options,
    mut add: impl FnMut(Value) -> Result<(), Error>,
) -> Result<(), Error> {
    match (format, options.field.as_deref()) {
        (Format::Delimited(delimiter), _) => {
            let mut reader = csv::ReaderBuilder::new()
                .delimiter(options.delimiter.unwrap_or(delimiter))
                .quote(options.quote.unwrap_or(b'"'))
                .has_headers(false)
                .flexible(true)
                .from_reader(input);
            let mut records = reader.records();
            // pandas `header="infer"` reads line 0 unless `names` are given.
            // Lines before the header row are discarded.
            let header = match (&options.header, &options.column_names) {
                (Some(HeaderRow::Line(line)), _) => Some(*line as usize),
                (None, None) => Some(0),
                (Some(HeaderRow::Missing), _) | (None, Some(_)) => None,
            };
            let (header, first) = match header {
                Some(line) => (
                    Some(
                        records
                            .nth(line)
                            .transpose()?
                            .ok_or(Error::Input("CSV header row is missing"))?,
                    ),
                    None,
                ),
                None => (None, records.next().transpose()?),
            };
            // Without a header or `column_names`, pandas numbers the columns.
            let names = match (&options.column_names, &header, &first) {
                (Some(names), _, _) => names.clone(),
                (None, Some(header), _) => header.iter().map(str::to_owned).collect(),
                (None, None, Some(first)) => (0..first.len()).map(|n| n.to_string()).collect(),
                (None, None, None) => Vec::new(),
            };
            if names.is_empty()
                || names.len() > 1024
                || names.iter().collect::<BTreeSet<_>>().len() != names.len()
                || names.iter().any(|name| name.is_empty() || name.len() > 256)
            {
                return Err(Error::Input(
                    "CSV and TSV require unique, nonempty column names",
                ));
            }
            // pandas would turn the extra leading fields into an index.
            if header.is_some_and(|header| header.len() > names.len()) {
                return Err(Error::Input("CSV `column_names` are fewer than the header"));
            }
            for record in first.into_iter().map(Ok).chain(records) {
                let record = record?;
                // pandas fills short rows with nulls and rejects long ones.
                if record.len() > names.len() {
                    return Err(Error::Input("A CSV row has more fields than columns"));
                }
                let fields = names
                    .iter()
                    .enumerate()
                    .map(|(index, name)| {
                        let cell = record.get(index).map(|cell| Value::String(cell.to_owned()));
                        (name.clone(), cell.unwrap_or(Value::Null))
                    })
                    .collect::<Map<_, _>>();
                add(Value::Object(fields))?;
            }
        }
        // The `json` builder loads the whole file as one object for `field`,
        // whatever the extension.
        (Format::Json | Format::JsonLines, Some(field)) => {
            let mut problem = None;
            let mut json = serde_json::Deserializer::from_reader(input);
            let result = json.deserialize_map(Records(field, Array(&mut add, &mut problem)));
            if let Some(problem) = problem {
                return Err(problem);
            }
            result?;
            json.end()?;
        }
        (Format::JsonLines, _) => {
            let mut line = Vec::new();
            while (&mut input)
                .take(1024 * 1024 + 1)
                .read_until(b'\n', &mut line)?
                != 0
            {
                if line.len() > 1024 * 1024 {
                    return Err(Error::Input(
                        "A JSON Lines row exceeds the conversion limit",
                    ));
                }
                if !line.iter().all(u8::is_ascii_whitespace) {
                    add(serde_json::from_slice(&line)?)?;
                }
                line.clear();
            }
        }
        (Format::Json, _) => {
            let mut problem = None;
            let mut json = serde_json::Deserializer::from_reader(input);
            let result = json.deserialize_seq(Array(&mut add, &mut problem));
            if let Some(problem) = problem {
                return Err(problem);
            }
            result?;
            json.end()?;
        }
        (Format::Text, _) => {
            // `datasets` opens text with universal newlines and splits each
            // chunk with Python `str.splitlines`, so these all end a row.
            const BREAKS: [char; 10] = [
                '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}',
                '\u{2029}',
            ];
            let mut line = Vec::new();
            while (&mut input)
                .take(LINE_BYTES + 1)
                .read_until(b'\n', &mut line)?
                != 0
            {
                if line.len() as u64 > LINE_BYTES {
                    return Err(Error::Input("A text line exceeds the conversion limit"));
                }
                let text = std::str::from_utf8(&line)
                    .map_err(|_| Error::Input("Text files must be UTF-8"))?;
                let text = text
                    .strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix(BREAKS))
                    .unwrap_or(text);
                for part in text.split(BREAKS) {
                    add(serde_json::json!({ "text": part }))?;
                }
                line.clear();
            }
        }
        (Format::Arrow, _) => {
            for batch in arrow_ipc::reader::StreamReader::try_new(input, None)? {
                index_batch(&batch?, &mut add)?;
            }
        }
        (Format::Parquet, _) => return Err(Error::Input("Parquet shards are indexed directly")),
    }
    Ok(())
}

const LINE_BYTES: u64 = 1024 * 1024;

/// Decodes one array element at a time so the source stays on disk.
struct Array<'a, F>(&'a mut F, &'a mut Option<Error>);

impl<'de, F: FnMut(Value) -> Result<(), Error>> Visitor<'de> for Array<'_, F> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an array of dataset rows")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
        while let Some(value) = seq.next_element()? {
            if let Err(error) = (self.0)(value) {
                *self.1 = Some(error);
                return Err(S::Error::custom("dataset row rejected"));
            }
        }
        Ok(())
    }
}

impl<'de, F: FnMut(Value) -> Result<(), Error>> DeserializeSeed<'de> for Array<'_, F> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

/// Streams the rows under the JSON `field` key and skips other keys.
struct Records<'a, F>(&'a str, Array<'a, F>);

impl<'de, F: FnMut(Value) -> Result<(), Error>> Visitor<'de> for Records<'_, F> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an object holding dataset rows")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let Self(field, rows) = self;
        let mut found = false;
        while let Some(key) = map.next_key::<String>()? {
            if key != field {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            // Python keeps the last duplicate, after rows were already streamed.
            if found {
                *rows.1 = Some(Error::Input("The JSON `field` key appears twice"));
                return Err(M::Error::custom("duplicate field"));
            }
            found = true;
            map.next_value_seed(Array(&mut *rows.0, &mut *rows.1))?;
        }
        if !found {
            *rows.1 = Some(Error::Input("The JSON `field` key is missing"));
            return Err(M::Error::custom("missing field"));
        }
        Ok(())
    }
}

enum Unit {
    Latin1,
    Utf16(Utf16),
}

/// Python `utf-16` decoding: a leading BOM picks the byte order, otherwise
/// little-endian, and unpaired surrogates fail.
#[derive(Default)]
struct Utf16 {
    started: bool,
    big_endian: bool,
    odd: Option<u8>,
    high: Option<u16>,
}

impl Utf16 {
    fn decode(&mut self, bytes: &[u8], out: &mut String) -> std::io::Result<()> {
        for &byte in bytes {
            let Some(first) = self.odd.take() else {
                self.odd = Some(byte);
                continue;
            };
            let pair = [first, byte];
            if !self.started {
                self.started = true;
                match pair {
                    [0xFF, 0xFE] => continue,
                    [0xFE, 0xFF] => {
                        self.big_endian = true;
                        continue;
                    }
                    _ => {}
                }
            }
            let unit = if self.big_endian {
                u16::from_be_bytes(pair)
            } else {
                u16::from_le_bytes(pair)
            };
            let code = match (self.high.take(), unit) {
                (None, 0xD800..=0xDBFF) => {
                    self.high = Some(unit);
                    continue;
                }
                (Some(high), 0xDC00..=0xDFFF) => {
                    0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00)
                }
                (None, unit) => u32::from(unit),
                (Some(_), _) => return Err(invalid_utf16()),
            };
            out.push(char::from_u32(code).ok_or_else(invalid_utf16)?);
        }
        Ok(())
    }

    fn finish(&self) -> std::io::Result<()> {
        match (self.odd, self.high) {
            (None, None) => Ok(()),
            _ => Err(invalid_utf16()),
        }
    }
}

fn invalid_utf16() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "Invalid UTF-16 input")
}

/// Transcodes a `latin-1` or `utf-16` Data_File to UTF-8, as Python does
/// before `datasets` parses it.
struct Decode<R> {
    input: R,
    unit: Unit,
    out: String,
    at: usize,
}

impl<R: BufRead> Decode<R> {
    fn new(input: R, unit: Unit) -> Self {
        Self {
            input,
            unit,
            out: String::new(),
            at: 0,
        }
    }
}

impl<R: BufRead> Read for Decode<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.out.len() {
            self.out.clear();
            self.at = 0;
            let bytes = self.input.fill_buf()?;
            let length = bytes.len();
            if length == 0 {
                if let Unit::Utf16(state) = &self.unit {
                    state.finish()?;
                }
                return Ok(0);
            }
            match &mut self.unit {
                Unit::Latin1 => self.out.extend(bytes.iter().copied().map(char::from)),
                Unit::Utf16(state) => state.decode(bytes, &mut self.out)?,
            }
            self.input.consume(length);
        }
        let length = buffer.len().min(self.out.len() - self.at);
        buffer[..length].copy_from_slice(&self.out.as_bytes()[self.at..self.at + length]);
        self.at += length;
        Ok(length)
    }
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
