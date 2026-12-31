//! Builder_Options a dataset Configuration declares, as `datasets` reads them.
use serde_yaml::{Mapping, Value};

use crab_server_dataset_schema::{FeatureError, Features};

#[derive(Default)]
pub(in crate::api::datasets) struct Options {
    /// `sep` or `delimiter`.
    pub(super) delimiter: Option<u8>,
    pub(super) header: Option<HeaderRow>,
    pub(super) column_names: Option<Vec<String>>,
    /// `quotechar`.
    pub(super) quote: Option<u8>,
    pub(super) encoding: Option<Encoding>,
    /// JSON field holding the record list.
    pub(super) field: Option<String>,
    pub(super) features: Option<Features>,
}

/// `header: n` names the header line; `header: null` means there is none.
pub(super) enum HeaderRow {
    Line(u32),
    Missing,
}

pub(super) enum Encoding {
    Utf8,
    Latin1,
    Utf16,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum OptionError {
    #[error(
        "Native Parquet uses the file schema. Remove the configuration `features` override or cast the files before uploading."
    )]
    NativeFeatures,
    #[error("Builder option `{0}` is not supported")]
    Unsupported(String),
    #[error("Builder option `{0}` has an unsupported value")]
    Value(&'static str),
    #[error("Builder option `features` is invalid")]
    Features(#[source] FeatureError),
}

impl Options {
    pub(in crate::api::datasets) fn validate_source(
        &self,
        format: Option<super::Format>,
    ) -> Result<(), OptionError> {
        // Both native index paths serve the original bytes. A card override
        // would advertise a cast that neither index nor download performs.
        if format == Some(super::Format::Parquet) && self.features.is_some() {
            return Err(OptionError::NativeFeatures);
        }
        Ok(())
    }

    /// Parses the Configuration keys other than `config_name`, `default`,
    /// `data_dir` and `data_files`.
    ///
    /// Fails on the first key outside the supported set, or on a value
    /// `datasets` would interpret differently from Crab.
    pub(in crate::api::datasets) fn parse(options: &Mapping) -> Result<Self, OptionError> {
        let mut parsed = Self::default();
        let mut sep = None;
        for (key, value) in options {
            let Some(key) = key.as_str() else {
                return Err(OptionError::Unsupported(format!("{key:?}")));
            };
            match key {
                "sep" => sep = Some(byte(value, "sep")?),
                "delimiter" => parsed.delimiter = Some(byte(value, "delimiter")?),
                "quotechar" => parsed.quote = Some(byte(value, "quotechar")?),
                "header" => {
                    parsed.header = Some(match value {
                        Value::Null => HeaderRow::Missing,
                        value => value
                            .as_u64()
                            .and_then(|line| u32::try_from(line).ok())
                            .map(HeaderRow::Line)
                            .ok_or(OptionError::Value("header"))?,
                    });
                }
                "column_names" => {
                    let names = value
                        .as_sequence()
                        .and_then(|names| {
                            names
                                .iter()
                                .map(|name| name.as_str().map(str::to_owned))
                                .collect::<Option<Vec<_>>>()
                        })
                        .ok_or(OptionError::Value("column_names"))?;
                    parsed.column_names = Some(names);
                }
                "encoding" => {
                    let name = value
                        .as_str()
                        .ok_or(OptionError::Value("encoding"))?
                        .to_ascii_lowercase()
                        .replace('-', "_");
                    parsed.encoding = Some(match name.as_str() {
                        "utf_8" | "utf8" => Encoding::Utf8,
                        "latin_1" | "latin1" | "iso_8859_1" | "iso8859_1" => Encoding::Latin1,
                        "utf_16" | "utf16" => Encoding::Utf16,
                        _ => return Err(OptionError::Value("encoding")),
                    });
                }
                "field" => {
                    let field = value.as_str().ok_or(OptionError::Value("field"))?;
                    parsed.field = Some(field.to_owned());
                }
                "features" => {
                    parsed.features =
                        Some(Features::from_yaml(value).map_err(OptionError::Features)?);
                }
                key => return Err(OptionError::Unsupported(key.to_owned())),
            }
        }
        // `CsvConfig` replaces `sep` with `delimiter` when both are set.
        parsed.delimiter = parsed.delimiter.or(sep);
        Ok(parsed)
    }
}

/// Pandas treats longer separators as regular expressions, which Crab does
/// not support.
fn byte(value: &Value, key: &'static str) -> Result<u8, OptionError> {
    match value.as_str().map(str::as_bytes) {
        Some(&[byte]) => Ok(byte),
        _ => Err(OptionError::Value(key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> Result<Options, OptionError> {
        Options::parse(&serde_yaml::from_str(yaml).expect("options YAML"))
    }

    #[test]
    fn supported_options_parse() {
        let options = parse(
            "sep: \"\\t\"\nheader: null\ncolumn_names: [a, b]\nquotechar: \"'\"\nencoding: Latin-1\nfield: data\nfeatures:\n- name: a\n  dtype: int32\n",
        )
        .expect("options");
        assert!(
            options.delimiter == Some(b'\t')
                && matches!(options.header, Some(HeaderRow::Missing))
                && options.column_names == Some(vec!["a".into(), "b".into()])
                && options.quote == Some(b'\'')
                && matches!(options.encoding, Some(Encoding::Latin1))
                && options.field.as_deref() == Some("data")
                && options.features.is_some()
        );
    }

    #[test]
    fn delimiter_takes_precedence_over_sep() {
        let options =
            parse("delimiter: ';'\nsep: ','\nheader: 2\nencoding: utf-16\n").expect("options");
        assert!(
            options.delimiter == Some(b';')
                && matches!(options.header, Some(HeaderRow::Line(2)))
                && matches!(options.encoding, Some(Encoding::Utf16))
        );
    }

    #[test]
    fn rejected_options_name_their_key() {
        let cases = [
            ("skiprows: 2", "`skiprows`"),
            ("sep: '::'", "`sep`"),
            ("encoding: cp1252", "`encoding`"),
            ("header: [0, 1]", "`header`"),
            ("encoding: UTF8\nfeatures: {a: 1}", "`features`"),
        ];
        for (yaml, key) in cases {
            let error = parse(yaml).err().map(|error| error.to_string());
            assert!(
                error.as_deref().is_some_and(|error| error.contains(key)),
                "{yaml}: {error:?}"
            );
        }
    }
}
