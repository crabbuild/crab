//! Hugging Face `Features` declarations in card YAML, `to_dict` JSON and Arrow.
//!
//! Shapes follow `datasets==5.2.0` `features/features.py`. The JSON form is the
//! Reference_Viewer `type` value and the Arrow `huggingface` schema metadata.
//! Parsing goes through `serde_yaml::Value` for both formats because its
//! mappings keep declaration order, which is column order. `serde_json::Map`
//! sorts keys unless `preserve_order` is enabled.
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use arrow_schema::{DataType, Field, Fields, Schema, TimeUnit};
use serde_yaml::{Mapping, Value};

/// Arrow schema metadata key that `datasets` writes and reads.
const METADATA: &str = "huggingface";

/// Named top-level columns in declaration order.
#[derive(Clone, Debug, PartialEq)]
pub struct Features(Vec<(String, Feature)>);

#[derive(Clone, Debug, PartialEq)]
pub enum Feature {
    Value(Dtype),
    ClassLabel(Vec<String>),
    /// Item type and fixed length.
    List(Box<Feature>, Option<i32>),
    /// The TFDS-compatible `Sequence`: a sequence of structs is stored as a
    /// struct of lists.
    Sequence(Box<Feature>, Option<i32>),
    Struct(Vec<(String, Feature)>),
    Image,
    /// Optional `sampling_rate`.
    Audio(Option<u32>),
}

/// A `Value` dtype with its canonical `datasets` name.
#[derive(Clone, Debug, PartialEq)]
pub struct Dtype {
    name: String,
    arrow: DataType,
}

#[derive(Debug, thiserror::Error)]
pub enum FeatureError {
    #[error("Feature dtype `{0}` is not supported")]
    Dtype(String),
    #[error("Feature type `{0}` is not supported")]
    Kind(String),
    #[error("Feature attribute `{0}` is not supported")]
    Attribute(String),
    #[error("Feature declaration is invalid: {0}")]
    Shape(&'static str),
    #[error("Feature declaration is not valid JSON")]
    Json(#[from] serde_json::Error),
}

pub type ClassNames = BTreeMap<String, Vec<String>>;

impl Features {
    /// Profiles travel with every page of rows. Keep dictionaries complete
    /// and bounded, so omitted classes always fall back to their raw IDs.
    pub fn class_names(&self) -> ClassNames {
        let mut result = BTreeMap::new();
        let mut remaining = 32 * 1024;
        for (column, feature) in &self.0 {
            let Feature::ClassLabel(names) = feature else {
                continue;
            };
            if names.is_empty()
                || names.len() > 1024
                || column.len() > 256
                || names.iter().any(|name| {
                    name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control)
                })
            {
                continue;
            }
            let bytes = column.len() + names.iter().map(|s| s.len() + 3).sum::<usize>();
            if bytes <= remaining {
                remaining -= bytes;
                result.insert(column.clone(), names.clone());
            }
        }
        result
    }

    /// Reads bounded label dictionaries from Arrow metadata.
    pub fn arrow_class_names(schema: &Schema) -> ClassNames {
        if !schema.metadata().contains_key(METADATA) {
            return ClassNames::new();
        }
        Self::from_arrow(schema)
            .map(|features| features.class_names())
            .unwrap_or_default()
    }

    /// Parses a card `features:` list.
    pub fn from_yaml(value: &Value) -> Result<Self, FeatureError> {
        let Value::Sequence(items) = value else {
            return Err(FeatureError::Shape("features are a list of named columns"));
        };
        yaml_fields(items).map(Self)
    }

    /// Returns the card `features:` list that `datasets` writes.
    pub fn to_yaml(&self) -> Value {
        yaml_named(&self.0)
    }

    /// Parses `Features.to_dict()` JSON.
    pub fn from_json(text: &str) -> Result<Self, FeatureError> {
        Self::from_dict(&serde_json::from_str(text)?)
    }

    /// Writes `Features.to_dict()` as Python `json.dumps` does. Each column
    /// value is the Reference_Viewer `type`.
    pub fn to_json(&self) -> String {
        let mut output = String::new();
        json_fields(&self.0, &mut output);
        output
    }

    /// Returns the schema `Features.arrow_schema` produces, including its
    /// `huggingface` metadata.
    pub fn to_arrow(&self) -> Schema {
        let metadata = format!(r#"{{"info": {{"features": {}}}}}"#, self.to_json());
        Schema::new_with_metadata(
            arrow_fields(&self.0),
            HashMap::from([(METADATA.to_owned(), metadata)]),
        )
    }

    /// Reads features like `Features.from_arrow_schema`: a column keeps its
    /// declared feature only when that feature still produces the column's
    /// Arrow field, and is inferred from the Arrow type otherwise.
    pub fn from_arrow(schema: &Schema) -> Result<Self, FeatureError> {
        let declared = match schema.metadata().get(METADATA) {
            Some(text) => {
                let metadata: Value = serde_json::from_str(text)?;
                match metadata.get("info").and_then(|info| info.get("features")) {
                    None | Some(Value::Null) => None,
                    Some(features) => Some(Self::from_dict(features)?),
                }
            }
            None => None,
        };
        let declared = declared.as_ref().map_or(&[][..], |features| &features.0);
        schema
            .fields()
            .iter()
            .map(|field| {
                let kept = declared
                    .iter()
                    .find(|(name, _)| name == field.name())
                    .map(|(_, feature)| feature)
                    .filter(|feature| field.is_nullable() && feature.arrow() == *field.data_type());
                let feature = match kept {
                    Some(feature) => feature.clone(),
                    None => Feature::infer(field.data_type())?,
                };
                Ok((field.name().clone(), feature))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// Named columns in declaration order.
    pub fn columns(&self) -> &[(String, Feature)] {
        &self.0
    }

    fn from_dict(value: &Value) -> Result<Self, FeatureError> {
        let Value::Mapping(columns) = value else {
            return Err(FeatureError::Shape("features are an object of columns"));
        };
        dict_fields(columns).map(Self)
    }
}

impl Feature {
    fn arrow(&self) -> DataType {
        match self {
            Self::Value(dtype) => dtype.arrow.clone(),
            Self::ClassLabel(_) => DataType::Int64,
            Self::List(item, length) => list(item.arrow(), *length),
            Self::Sequence(item, length) => match &**item {
                // `Sequence({...})` becomes a dict of lists unless every field
                // is already a list. Arrow types must match `datasets` exactly.
                Self::Struct(fields) if !fields.iter().all(|(_, field)| field.is_list()) => {
                    DataType::Struct(
                        fields
                            .iter()
                            .map(|(name, field)| {
                                Field::new(name, list(field.arrow(), *length), true)
                            })
                            .collect(),
                    )
                }
                item => list(item.arrow(), *length),
            },
            Self::Struct(fields) => DataType::Struct(arrow_fields(fields)),
            Self::Image | Self::Audio(_) => DataType::Struct(Fields::from(vec![
                Field::new("bytes", DataType::Binary, true),
                Field::new("path", DataType::Utf8, true),
            ])),
        }
    }

    /// Returns whether this feature uses list storage.
    pub fn is_list(&self) -> bool {
        matches!(
            self.arrow(),
            DataType::List(_) | DataType::FixedSizeList(..)
        )
    }

    /// `generate_from_arrow_type`.
    fn infer(arrow: &DataType) -> Result<Self, FeatureError> {
        Ok(match arrow {
            DataType::Struct(fields) => Self::Struct(
                fields
                    .iter()
                    .map(|field| Ok((field.name().clone(), Self::infer(field.data_type())?)))
                    .collect::<Result<_, FeatureError>>()?,
            ),
            DataType::List(item) => Self::List(Box::new(Self::infer(item.data_type())?), None),
            DataType::FixedSizeList(item, length) => {
                Self::List(Box::new(Self::infer(item.data_type())?), Some(*length))
            }
            other => Self::Value(
                Dtype::from_arrow(other).ok_or_else(|| FeatureError::Dtype(other.to_string()))?,
            ),
        })
    }

    /// `generate_from_dict` for one feature.
    fn from_dict(value: &Value) -> Result<Self, FeatureError> {
        let object = match value {
            Value::Mapping(object) => object,
            // Legacy `[feature]` list declaration.
            Value::Sequence(items) => {
                return match items.as_slice() {
                    [item] => Ok(Self::List(Box::new(Self::from_dict(item)?), None)),
                    _ => Err(FeatureError::Shape(
                        "a list feature declares exactly one item type",
                    )),
                };
            }
            _ => return Err(FeatureError::Shape("a feature is an object")),
        };
        // A struct column may itself be named `_type`; only a string names a type.
        let Some(Value::String(kind)) = object.get("_type") else {
            return dict_fields(object).map(Self::Struct);
        };
        match kind.as_str() {
            "Value" => {
                check(object, &["dtype"])?;
                let dtype = object
                    .get("dtype")
                    .and_then(Value::as_str)
                    .ok_or(FeatureError::Shape("a Value declares its dtype"))?;
                Ok(Self::Value(Dtype::parse(dtype)?))
            }
            "List" | "Sequence" => {
                check(object, &["feature", "length"])?;
                let item = object
                    .get("feature")
                    .ok_or(FeatureError::Shape("a list declares its feature"))?;
                sequence(kind == "List", Self::from_dict(item)?, object.get("length"))
            }
            kind => leaf(kind, object),
        }
    }

    /// `_from_yaml_list` for one entry. The first key other than `name`
    /// selects the feature type, as in `datasets`.
    fn from_yaml(object: &Mapping) -> Result<Self, FeatureError> {
        let mut entries = object
            .iter()
            .map(|(key, value)| name(key).map(|key| (key, value)))
            .filter(|entry| !matches!(entry, Ok(("name", _))));
        let (kind, value) = entries
            .next()
            .ok_or(FeatureError::Shape("a feature declares its type"))??;
        let mut length = None;
        for entry in entries {
            let (key, value) = entry?;
            match key {
                "length" if matches!(kind, "list" | "sequence") => length = Some(value),
                _ if defaulted(key, value) => {}
                _ => return Err(FeatureError::Attribute(key.to_owned())),
            }
        }
        match (kind, value) {
            ("dtype", Value::String(dtype)) => match Dtype::parse(dtype) {
                Ok(dtype) => Ok(Self::Value(dtype)),
                Err(error) => match leaf(&camel(dtype), &Mapping::new()) {
                    Err(FeatureError::Kind(_)) => Err(error),
                    feature => feature,
                },
            },
            ("dtype", Value::Mapping(inner)) => Self::from_yaml(inner),
            ("list" | "sequence", item) => {
                let item = match item {
                    Value::String(_) => {
                        Self::from_yaml(&Mapping::from_iter([("dtype".into(), item.clone())]))?
                    }
                    Value::Sequence(fields) => Self::Struct(yaml_fields(fields)?),
                    Value::Mapping(item) => Self::from_yaml(item)?,
                    _ => return Err(FeatureError::Shape("a list declares its item type")),
                };
                sequence(kind == "list", item, length)
            }
            ("struct", Value::Sequence(fields)) => Ok(Self::Struct(yaml_fields(fields)?)),
            (kind, Value::Mapping(attributes)) => leaf(&camel(kind), attributes),
            _ => Err(FeatureError::Shape(
                "a feature type has an unexpected value",
            )),
        }
    }

    /// `asdict(feature)` with Python `json.dumps` separators.
    fn json(&self, output: &mut String) {
        match self {
            Self::Value(dtype) => {
                output.push_str(r#"{"dtype": "#);
                python_string(&dtype.name, output);
                output.push_str(r#", "_type": "Value"}"#);
            }
            Self::ClassLabel(names) => {
                output.push_str(r#"{"names": ["#);
                for (index, name) in names.iter().enumerate() {
                    if index > 0 {
                        output.push_str(", ");
                    }
                    python_string(name, output);
                }
                output.push_str(r#"], "_type": "ClassLabel"}"#);
            }
            Self::List(item, length) | Self::Sequence(item, length) => {
                output.push_str(r#"{"feature": "#);
                item.json(output);
                if let Some(length) = length {
                    output.push_str(&format!(r#", "length": {length}"#));
                }
                let kind = if matches!(self, Self::List(..)) {
                    "List"
                } else {
                    "Sequence"
                };
                output.push_str(&format!(r#", "_type": "{kind}"}}"#));
            }
            Self::Struct(fields) => json_fields(fields, output),
            Self::Image => output.push_str(r#"{"_type": "Image"}"#),
            Self::Audio(rate) => {
                output.push('{');
                if let Some(rate) = rate {
                    output.push_str(&format!(r#""sampling_rate": {rate}, "#));
                }
                output.push_str(r#""_type": "Audio"}"#);
            }
        }
    }

    /// `_to_yaml_list` for one entry, without its `name`.
    fn yaml(&self) -> Mapping {
        let dtype = |value: Value| Mapping::from_iter([("dtype".into(), value)]);
        let nested = |key: &str, attributes: Mapping| {
            Value::Mapping(Mapping::from_iter([(
                key.into(),
                Value::Mapping(attributes),
            )]))
        };
        match self {
            Self::Value(value) => dtype(value.name.as_str().into()),
            Self::ClassLabel(names) => {
                let names = names
                    .iter()
                    .enumerate()
                    .map(|(id, name)| (id.to_string().into(), name.as_str().into()))
                    .collect::<Mapping>();
                let names = Mapping::from_iter([("names".into(), Value::Mapping(names))]);
                dtype(nested("class_label", names))
            }
            Self::List(item, length) | Self::Sequence(item, length) => {
                let kind = if matches!(self, Self::List(..)) {
                    "list"
                } else {
                    "sequence"
                };
                let mut entry = Mapping::from_iter([(kind.into(), simplify(item.yaml()))]);
                if let Some(length) = length {
                    entry.insert("length".into(), (*length).into());
                }
                entry
            }
            Self::Struct(fields) => Mapping::from_iter([("struct".into(), yaml_named(fields))]),
            Self::Image => dtype("image".into()),
            Self::Audio(None) => dtype("audio".into()),
            Self::Audio(Some(rate)) => dtype(nested(
                "audio",
                Mapping::from_iter([("sampling_rate".into(), (*rate).into())]),
            )),
        }
    }
}

impl Dtype {
    /// Returns the Arrow type for this scalar.
    pub fn arrow(&self) -> &DataType {
        &self.arrow
    }

    /// `string_to_arrow`, limited to the names `_arrow_to_datasets_dtype`
    /// produces plus the `float` and `double` aliases `Value` normalizes.
    fn parse(name: &str) -> Result<Self, FeatureError> {
        let arrow = match name {
            "null" => DataType::Null,
            "bool" => DataType::Boolean,
            "int8" => DataType::Int8,
            "int16" => DataType::Int16,
            "int32" => DataType::Int32,
            "int64" => DataType::Int64,
            "uint8" => DataType::UInt8,
            "uint16" => DataType::UInt16,
            "uint32" => DataType::UInt32,
            "uint64" => DataType::UInt64,
            "float16" => DataType::Float16,
            "float32" | "float" => DataType::Float32,
            "float64" | "double" => DataType::Float64,
            "date32" => DataType::Date32,
            "date64" => DataType::Date64,
            "binary" => DataType::Binary,
            "large_binary" => DataType::LargeBinary,
            "binary_view" => DataType::BinaryView,
            "string" => DataType::Utf8,
            "large_string" => DataType::LargeUtf8,
            "string_view" => DataType::Utf8View,
            _ => parameterized(name).ok_or_else(|| FeatureError::Dtype(name.to_owned()))?,
        };
        Self::from_arrow(&arrow).ok_or_else(|| FeatureError::Dtype(name.to_owned()))
    }

    /// `_arrow_to_datasets_dtype`. Dictionary columns use their value type.
    fn from_arrow(arrow: &DataType) -> Option<Self> {
        let unit = |unit: &TimeUnit| match unit {
            TimeUnit::Second => "s",
            TimeUnit::Millisecond => "ms",
            TimeUnit::Microsecond => "us",
            TimeUnit::Nanosecond => "ns",
        };
        let name = match arrow {
            DataType::Dictionary(_, value) => return Self::from_arrow(value),
            DataType::Null => "null".to_owned(),
            DataType::Boolean => "bool".to_owned(),
            DataType::Int8 => "int8".to_owned(),
            DataType::Int16 => "int16".to_owned(),
            DataType::Int32 => "int32".to_owned(),
            DataType::Int64 => "int64".to_owned(),
            DataType::UInt8 => "uint8".to_owned(),
            DataType::UInt16 => "uint16".to_owned(),
            DataType::UInt32 => "uint32".to_owned(),
            DataType::UInt64 => "uint64".to_owned(),
            DataType::Float16 => "float16".to_owned(),
            DataType::Float32 => "float32".to_owned(),
            DataType::Float64 => "float64".to_owned(),
            DataType::Date32 => "date32".to_owned(),
            DataType::Date64 => "date64".to_owned(),
            DataType::Binary => "binary".to_owned(),
            DataType::LargeBinary => "large_binary".to_owned(),
            DataType::BinaryView => "binary_view".to_owned(),
            DataType::Utf8 => "string".to_owned(),
            DataType::LargeUtf8 => "large_string".to_owned(),
            DataType::Utf8View => "string_view".to_owned(),
            DataType::Time32(value @ (TimeUnit::Second | TimeUnit::Millisecond)) => {
                format!("time32[{}]", unit(value))
            }
            DataType::Time64(value @ (TimeUnit::Microsecond | TimeUnit::Nanosecond)) => {
                format!("time64[{}]", unit(value))
            }
            DataType::Timestamp(value, None) => format!("timestamp[{}]", unit(value)),
            // `string_to_arrow` accepts only these zone characters, so any other
            // zone could not be read back.
            DataType::Timestamp(value, Some(zone))
                if !zone.is_empty()
                    && zone
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "/_+-:".contains(c)) =>
            {
                format!("timestamp[{}, tz={zone}]", unit(value))
            }
            DataType::Duration(value) => format!("duration[{}]", unit(value)),
            DataType::Decimal128(precision, scale) => format!("decimal128({precision}, {scale})"),
            DataType::Decimal256(precision, scale) => format!("decimal256({precision}, {scale})"),
            _ => return None,
        };
        Some(Self {
            name,
            arrow: arrow.clone(),
        })
    }
}

fn parameterized(name: &str) -> Option<DataType> {
    let argument = |prefix: &str, open: char, close: char| {
        name.strip_prefix(prefix)?
            .strip_prefix(open)?
            .strip_suffix(close)
    };
    let unit = |unit: &str| match unit {
        "s" => Some(TimeUnit::Second),
        "ms" => Some(TimeUnit::Millisecond),
        "us" => Some(TimeUnit::Microsecond),
        "ns" => Some(TimeUnit::Nanosecond),
        _ => None,
    };
    let decimal = |arguments: &str| {
        let (precision, scale) = arguments.split_once(',')?;
        Some((
            precision.parse::<u8>().ok()?,
            scale.trim_start().parse::<i8>().ok()?,
        ))
    };
    if let Some(arguments) = argument("timestamp", '[', ']') {
        return Some(match arguments.split_once(',') {
            Some((value, zone)) => DataType::Timestamp(
                unit(value)?,
                Some(Arc::from(zone.trim_start().strip_prefix("tz=")?)),
            ),
            None => DataType::Timestamp(unit(arguments)?, None),
        });
    }
    if let Some(value) = argument("duration", '[', ']') {
        return Some(DataType::Duration(unit(value)?));
    }
    if let Some(value) = argument("time32", '[', ']') {
        return Some(DataType::Time32(unit(value)?));
    }
    if let Some(value) = argument("time64", '[', ']') {
        return Some(DataType::Time64(unit(value)?));
    }
    if let Some((precision, scale)) = argument("decimal128", '(', ')').and_then(decimal) {
        return (1..=38)
            .contains(&precision)
            .then_some(DataType::Decimal128(precision, scale));
    }
    let (precision, scale) = argument("decimal256", '(', ')').and_then(decimal)?;
    (1..=76)
        .contains(&precision)
        .then_some(DataType::Decimal256(precision, scale))
}

fn list(item: DataType, length: Option<i32>) -> DataType {
    let item = Arc::new(Field::new_list_field(item, true));
    match length {
        Some(length) => DataType::FixedSizeList(item, length),
        None => DataType::List(item),
    }
}

fn arrow_fields(fields: &[(String, Feature)]) -> Fields {
    fields
        .iter()
        .map(|(name, feature)| Field::new(name, feature.arrow(), true))
        .collect()
}

fn sequence(is_list: bool, item: Feature, length: Option<&Value>) -> Result<Feature, FeatureError> {
    let length = match length.map(Value::as_i64) {
        None | Some(Some(-1)) => None,
        Some(length) => Some(
            length
                .and_then(|length| i32::try_from(length).ok())
                .filter(|length| *length >= 0)
                .ok_or(FeatureError::Shape(
                    "a list length is -1 or a nonnegative integer",
                ))?,
        ),
    };
    let item = Box::new(item);
    Ok(if is_list {
        Feature::List(item, length)
    } else {
        Feature::Sequence(item, length)
    })
}

/// Builds `ClassLabel`, `Image` and `Audio` from their attributes.
fn leaf(kind: &str, attributes: &Mapping) -> Result<Feature, FeatureError> {
    match kind {
        "ClassLabel" => {
            check(attributes, &["names", "num_classes"])?;
            let names = names(attributes.get("names"))?;
            if names.iter().collect::<std::collections::HashSet<_>>().len() != names.len() {
                return Err(FeatureError::Shape("class label names must be unique"));
            }
            if attributes
                .get("num_classes")
                .is_some_and(|count| !count.is_null() && count.as_u64() != Some(names.len() as u64))
            {
                return Err(FeatureError::Shape(
                    "class label num_classes differs from its names",
                ));
            }
            Ok(Feature::ClassLabel(names))
        }
        "Image" => {
            check(attributes, &[])?;
            Ok(Feature::Image)
        }
        "Audio" => {
            check(attributes, &["sampling_rate"])?;
            Ok(Feature::Audio(match attributes.get("sampling_rate") {
                None | Some(Value::Null) => None,
                Some(rate) => Some(
                    rate.as_u64()
                        .and_then(|rate| u32::try_from(rate).ok())
                        .ok_or(FeatureError::Shape("an audio sampling_rate is an integer"))?,
                ),
            }))
        }
        kind => Err(FeatureError::Kind(kind.to_owned())),
    }
}

/// Accepts `names` as a list or as the card's `'0': name` mapping, which
/// must name every id from 0.
fn names(value: Option<&Value>) -> Result<Vec<String>, FeatureError> {
    let invalid = || FeatureError::Shape("class label names cover every id from 0");
    match value {
        Some(Value::Sequence(names)) => names
            .iter()
            .map(|name| name.as_str().map(str::to_owned).ok_or_else(invalid))
            .collect(),
        Some(Value::Mapping(ids)) => {
            let mut names = vec![None; ids.len()];
            for (id, name) in ids {
                let id = match id {
                    Value::String(id) => id.parse::<usize>().ok(),
                    id => id.as_u64().and_then(|id| usize::try_from(id).ok()),
                };
                let slot = id
                    .and_then(|id| names.get_mut(id))
                    .filter(|slot| slot.is_none())
                    .ok_or_else(invalid)?;
                *slot = Some(name.as_str().ok_or_else(invalid)?.to_owned());
            }
            names.into_iter().collect::<Option<_>>().ok_or_else(invalid)
        }
        _ => Err(invalid()),
    }
}

/// Rejects attributes that would change the feature but are not modeled.
/// Older `datasets` dumps spell out defaults, which carry no information.
fn check(object: &Mapping, known: &[&str]) -> Result<(), FeatureError> {
    for (key, value) in object {
        let key = name(key)?;
        if key != "_type" && !known.contains(&key) && !defaulted(key, value) {
            return Err(FeatureError::Attribute(key.to_owned()));
        }
    }
    Ok(())
}

fn defaulted(key: &str, value: &Value) -> bool {
    matches!(
        (key, value),
        (
            "id" | "names_file" | "mode" | "num_channels" | "stream_index",
            Value::Null
        ) | ("decode" | "mono", Value::Bool(true))
    )
}

fn name(key: &Value) -> Result<&str, FeatureError> {
    key.as_str()
        .ok_or(FeatureError::Shape("feature keys are strings"))
}

/// `snakecase_to_camelcase`.
fn camel(name: &str) -> String {
    name.split('_')
        .flat_map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_ascii_uppercase())
                .into_iter()
                .chain(chars)
        })
        .collect()
}

fn dict_fields(columns: &Mapping) -> Result<Vec<(String, Feature)>, FeatureError> {
    columns
        .iter()
        .map(|(key, feature)| Ok((name(key)?.to_owned(), Feature::from_dict(feature)?)))
        .collect()
}

fn json_fields(fields: &[(String, Feature)], output: &mut String) {
    output.push('{');
    for (index, (name, feature)) in fields.iter().enumerate() {
        if index > 0 {
            output.push_str(", ");
        }
        python_string(name, output);
        output.push_str(": ");
        feature.json(output);
    }
    output.push('}');
}

fn yaml_fields(items: &[Value]) -> Result<Vec<(String, Feature)>, FeatureError> {
    let mut fields: Vec<(String, Feature)> = Vec::with_capacity(items.len());
    for item in items {
        let object = item
            .as_mapping()
            .ok_or(FeatureError::Shape("a feature is a mapping"))?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or(FeatureError::Shape("every feature has a name"))?;
        // `datasets` keeps the last duplicate silently; a card with two
        // columns of one name has no single schema.
        if fields.iter().any(|(existing, _)| existing == name) {
            return Err(FeatureError::Shape("feature names are unique"));
        }
        fields.push((name.to_owned(), Feature::from_yaml(object)?));
    }
    Ok(fields)
}

fn yaml_named(fields: &[(String, Feature)]) -> Value {
    Value::Sequence(
        fields
            .iter()
            .map(|(name, feature)| {
                let mut entry = Mapping::from_iter([("name".into(), name.as_str().into())]);
                entry.extend(feature.yaml());
                Value::Mapping(entry)
            })
            .collect(),
    )
}

/// `datasets` writes `list: int32` and `list: [fields]` for single-key items.
fn simplify(item: Mapping) -> Value {
    if item.len() == 1
        && let Some(value) = item.get("dtype").or_else(|| item.get("struct"))
    {
        return value.clone();
    }
    Value::Mapping(item)
}

/// Python `json.dumps` string escaping with `ensure_ascii=True`.
fn python_string(value: &str, output: &mut String) {
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{8}' => output.push_str("\\b"),
            '\u{c}' => output.push_str("\\f"),
            ' '..='~' => output.push(character),
            _ => {
                for unit in character.encode_utf16(&mut [0; 2]) {
                    output.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    output.push('"');
}

#[cfg(test)]
mod tests;
