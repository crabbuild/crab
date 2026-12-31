//! Stream bounded dataset sources into individual rows. Native columnar readers stay in the server.
use serde::de::{
    DeserializeSeed, Deserializer, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    io::{BufRead, Read},
};

mod decode;
mod options;
mod source;
use decode::{Decode, Unit, Utf16};
use options::{Encoding, HeaderRow};
pub use options::{OptionError, Options};
pub use source::{Budget, open};

pub const SOURCE_LIMIT: &str = "Split exceeds the background source size limit";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Parquet,
    Delimited(u8),
    Json,
    JsonLines,
    Text,
    Arrow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compression {
    None,
    Gzip,
    Zstd,
    Bzip2,
}

#[derive(Debug, thiserror::Error)]
pub enum Error<E> {
    #[error("{0}")]
    Input(&'static str),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Csv(#[from] csv::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Dataset row rejected")]
    Sink(#[source] E),
}

/// Reads one Data_File with the Builder_Options its format's `datasets`
/// builder accepts. `datasets` 5.2.0 drops card keys the builder config
/// lacks (for example `sep` on JSON) with a warning, so those keys are
/// ignored here too.
pub fn read<E>(
    input: impl BufRead,
    format: Format,
    options: &Options,
    mut add: impl FnMut(Value) -> Result<(), E>,
) -> Result<(), Error<E>> {
    let add = |row| add(row).map_err(Error::Sink);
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

fn rows<E>(
    mut input: impl BufRead,
    format: Format,
    options: &Options,
    mut add: impl FnMut(Value) -> Result<(), Error<E>>,
) -> Result<(), Error<E>> {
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
        (Format::Arrow, _) => return Err(Error::Input("Arrow streams require the Arrow reader")),
        (Format::Parquet, _) => return Err(Error::Input("Parquet shards are indexed directly")),
    }
    Ok(())
}

const LINE_BYTES: u64 = 1024 * 1024;

/// Decodes one array element at a time so the source stays on disk.
struct Array<'a, F, E>(&'a mut F, &'a mut Option<Error<E>>);

impl<'de, E, F: FnMut(Value) -> Result<(), Error<E>>> Visitor<'de> for Array<'_, F, E> {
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

impl<'de, E, F: FnMut(Value) -> Result<(), Error<E>>> DeserializeSeed<'de> for Array<'_, F, E> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

/// Streams the rows under the JSON `field` key and skips other keys.
struct Records<'a, F, E>(&'a str, Array<'a, F, E>);

impl<'de, E, F: FnMut(Value) -> Result<(), Error<E>>> Visitor<'de> for Records<'_, F, E> {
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

#[cfg(test)]
mod tests;
