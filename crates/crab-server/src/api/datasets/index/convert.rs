use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, Read, Write},
    path::PathBuf,
    sync::Arc,
};

use parquet::{
    basic::{Compression, LogicalType, Repetition, Type as Physical},
    data_type::{BoolType, ByteArray, ByteArrayType, DoubleType, Int64Type},
    file::{properties::WriterProperties, writer::SerializedFileWriter},
    schema::types::Type,
};
use rusqlite::Connection;
use serde::de::{Deserializer, Error as _, SeqAccess, Visitor};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::{Error, Format, PARQUET_BYTES};

pub(super) fn read(
    mut input: impl BufRead,
    format: Format,
    mut add: impl FnMut(Value) -> Result<(), Error>,
) -> Result<(), Error> {
    match format {
        Format::Delimited(delimiter) => {
            let mut reader = csv::ReaderBuilder::new()
                .delimiter(delimiter)
                .from_reader(input);
            let headers = reader.headers()?.clone();
            if headers.is_empty()
                || headers.len() > 1024
                || headers.iter().collect::<BTreeSet<_>>().len() != headers.len()
                || headers
                    .iter()
                    .any(|name| name.is_empty() || name.len() > 256)
            {
                return Err(Error::Input(
                    "CSV and TSV require unique, nonempty column names",
                ));
            }
            for record in reader.records() {
                let fields = headers
                    .iter()
                    .zip(record?.iter())
                    .map(|(name, cell)| (name.to_owned(), Value::String(cell.to_owned())))
                    .collect::<Map<_, _>>();
                add(Value::Object(fields))?;
            }
        }
        Format::JsonLines => {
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
        Format::Json => {
            // Decode one array element at a time so the source stays on disk.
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
            let mut problem = None;
            let mut json = serde_json::Deserializer::from_reader(input);
            let result = json.deserialize_seq(Array(&mut add, &mut problem));
            if let Some(problem) = problem {
                return Err(problem);
            }
            result?;
            json.end()?;
        }
        Format::Parquet => return Err(Error::Input("Parquet shards are indexed directly")),
    }
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Column {
    Null,
    Bool,
    Int,
    UInt,
    Double,
    Text,
    Json,
}

impl Column {
    fn of(value: &Value) -> Self {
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

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Null, value) | (value, Self::Null) => value,
            (left, right) if left == right => left,
            _ => Self::Json,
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

fn columns(db: &Connection, cancel: &CancellationToken) -> Result<BTreeMap<String, Column>, Error> {
    let mut columns = BTreeMap::<String, Column>::new();
    let mut statement = db.prepare("SELECT json FROM rows ORDER BY ordinal")?;
    let mut source = statement.query([])?;
    while let Some(row) = source.next()? {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for (name, value) in serde_json::from_str::<Map<String, Value>>(&row.get::<_, String>(0)?)?
        {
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

struct Output(std::fs::File, u64);

impl Write for Output {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        if buffer.len() as u64 > self.1 {
            return Err(std::io::Error::other(
                "Parquet output exceeds its staging limit",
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

pub(super) fn write(
    db: &Connection,
    path: PathBuf,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let columns = columns(db, cancel)?;
    let fields = columns
        .iter()
        .map(|(name, column)| column.schema(name))
        .collect::<Result<_, _>>()?;
    let schema = Type::group_type_builder("dataset")
        .with_fields(fields)
        .build()?;
    let properties = WriterProperties::builder()
        .set_compression(Compression::ZSTD(Default::default()))
        .build();
    let mut output = SerializedFileWriter::new(
        Output(std::fs::File::create(path)?, PARQUET_BYTES),
        Arc::new(schema),
        Arc::new(properties),
    )?;
    let mut statement = db.prepare("SELECT json FROM rows ORDER BY ordinal")?;
    let mut source = statement.query([])?;
    loop {
        let mut batch = Vec::new();
        let mut bytes = 0;
        while batch.len() < 4096 && bytes < 8 * 1024 * 1024 {
            let Some(row) = source.next()? else { break };
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let json: String = row.get(0)?;
            bytes += json.len();
            batch.push(serde_json::from_str::<Map<String, Value>>(&json)?);
        }
        if batch.is_empty() {
            break;
        }
        let mut group = output.next_row_group()?;
        for (name, kind) in &columns {
            let mut writer = group.next_column()?.ok_or(Error::Invalid)?;
            let cells = batch
                .iter()
                .map(|row| row.get(name).filter(|value| !value.is_null()));
            let levels: Vec<_> = cells
                .clone()
                .map(|cell| i16::from(cell.is_some()))
                .collect();
            let present = cells.flatten();
            let invalid = || Error::Invalid;
            match kind {
                Column::Bool => {
                    let values = present
                        .map(|value| value.as_bool().ok_or_else(invalid))
                        .collect::<Result<Vec<_>, _>>()?;
                    writer
                        .typed::<BoolType>()
                        .write_batch(&values, Some(&levels), None)?;
                }
                Column::Int => {
                    let values = present
                        .map(|value| value.as_i64().ok_or_else(invalid))
                        .collect::<Result<Vec<_>, _>>()?;
                    writer
                        .typed::<Int64Type>()
                        .write_batch(&values, Some(&levels), None)?;
                }
                Column::UInt => {
                    let values = present
                        .map(|value| value.as_u64().map(|value| value as i64).ok_or_else(invalid))
                        .collect::<Result<Vec<_>, _>>()?;
                    writer
                        .typed::<Int64Type>()
                        .write_batch(&values, Some(&levels), None)?;
                }
                Column::Double => {
                    let values = present
                        .map(|value| value.as_f64().ok_or_else(invalid))
                        .collect::<Result<Vec<_>, _>>()?;
                    writer
                        .typed::<DoubleType>()
                        .write_batch(&values, Some(&levels), None)?;
                }
                Column::Text => {
                    let values = present
                        .map(|value| value.as_str().map(ByteArray::from).ok_or_else(invalid))
                        .collect::<Result<Vec<_>, _>>()?;
                    writer
                        .typed::<ByteArrayType>()
                        .write_batch(&values, Some(&levels), None)?;
                }
                Column::Json | Column::Null => {
                    let values = present
                        .map(|value| serde_json::to_vec(value).map(ByteArray::from))
                        .collect::<Result<Vec<_>, _>>()?;
                    writer
                        .typed::<ByteArrayType>()
                        .write_batch(&values, Some(&levels), None)?;
                }
            }
            writer.close()?;
        }
        group.close()?;
    }
    output.close()?;
    Ok(())
}
