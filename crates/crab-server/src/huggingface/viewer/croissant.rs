//! `/croissant`, Croissant JSON-LD from the conversion schemas of prepared Splits.
//!
//! The document follows the Reference_Viewer `dataset-croissant-crumbs` step
//! (`libcommon/croissant_utils.py`): per Configuration, one Parquet `FileSet`,
//! one `RecordSet` naming its Splits and one with a field per feature. It
//! measures through `size::measure`, so it reads what `/info` reads: Parquet
//! footers, never Data_File bodies.
use std::collections::HashSet;

use arrow_schema::DataType;
use bytes::Bytes;
use serde_json::{Map, Value, json};

use super::{Answer, Request, error::ViewerError, size};
use crate::{
    api::{
        ApiError,
        datasets::{Feature, Features, IndexError, Problem},
    },
    huggingface::Hub,
};

/// The `FileObject` every `FileSet` is contained in.
const REPOSITORY: &str = "repo";
/// The Conversion_Revision, encoded as one path segment.
const CONVERSION: &str = "refs%2Fconvert%2Fparquet";

pub(super) async fn croissant(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let measured = size::measure(hub, request).await?;
    let prepared = size::prepared(&measured);
    let mut subsets = Vec::new();
    for (config, splits) in &prepared {
        let Some((_, first)) = splits.first() else {
            continue;
        };
        let features = Features::from_arrow(&first.schema)
            .map_err(|error| Problem::Index(IndexError::from(error)))?;
        subsets.push(Subset {
            name: config,
            splits: splits.iter().map(|(split, _)| *split).collect(),
            features,
        });
    }
    let query = &request.query;
    let url = format!(
        "{}/datasets/{}/{}",
        request.base,
        urlencoding::encode(&query.owner),
        urlencoding::encode(&query.name),
    );
    // A pinned request names its commit, as `/parquet` URLs do.
    let revision = match query.revision {
        Some(_) => request.snapshot.commit().to_string(),
        None => CONVERSION.to_owned(),
    };
    let document = document(&Dataset {
        address: &format!("{}/{}", query.owner, query.name),
        name: &query.name,
        url: &url,
        files: &format!("{url}/tree/{revision}"),
        subsets: &subsets,
    });
    let body =
        serde_json::to_vec(&document).map_err(|error| Problem::from(ApiError::from(error)))?;
    let ready: usize = prepared.iter().map(|(_, splits)| splits.len()).sum();
    // Unprepared Splits join the document without a new commit, and a base
    // from the Host header is not in the cache key, as for `/parquet`.
    let configured = hub
        .server
        .huggingface
        .as_ref()
        .is_some_and(|listener| listener.url.is_some());
    Ok(Answer {
        body: Bytes::from(body),
        stable: configured && ready == measured.len(),
    })
}

struct Dataset<'a> {
    /// `owner/name`.
    address: &'a str,
    name: &'a str,
    url: &'a str,
    /// The tree of the Conversion_Revision.
    files: &'a str,
    subsets: &'a [Subset<'a>],
}

/// A Configuration with its prepared Splits, in layout order.
struct Subset<'a> {
    name: &'a str,
    splits: Vec<&'a str>,
    features: Features,
}

/// The column a field reads and the `FileSet` that holds it.
struct Column<'a> {
    file_set: &'a str,
    name: &'a str,
}

fn document(dataset: &Dataset<'_>) -> Value {
    // Every `@id` in the document is unique, across Configurations too.
    let mut ids = HashSet::from([REPOSITORY.to_owned()]);
    let mut distribution = vec![json!({
        "@type": "cr:FileObject",
        "@id": REPOSITORY,
        "name": REPOSITORY,
        "description": "The Hugging Face git repository.",
        "contentUrl": dataset.files,
        "encodingFormat": "git+https",
        "sha256": "https://github.com/mlcommons/croissant/issues/80",
    })];
    let mut record_sets = Vec::new();
    for subset in dataset.subsets {
        let file_set = escape_id(
            &format!("parquet-files-for-config-{}", subset.name),
            &mut ids,
        );
        distribution.push(json!({
            "@type": "cr:FileSet",
            "@id": file_set,
            "containedIn": {"@id": REPOSITORY},
            "encodingFormat": "application/x-parquet",
            "includes": format!("{}/*/*.parquet", subset.name),
        }));
        record_sets.extend(subset_records(dataset.address, subset, &file_set, &mut ids));
    }
    json!({
        "@context": context(),
        "@type": "sc:Dataset",
        "conformsTo": "http://mlcommons.org/croissant/1.1",
        "name": dataset.name,
        "url": dataset.url,
        "distribution": distribution,
        "recordSet": record_sets,
    })
}

/// The Split `RecordSet` and the feature `RecordSet` of one Configuration.
fn subset_records(
    address: &str,
    subset: &Subset<'_>,
    file_set: &str,
    ids: &mut HashSet<String>,
) -> [Value; 2] {
    // Croissant rejects a record set whose `@id` equals the dataset's.
    let record_set = if address == subset.name {
        format!("record_set_{}", subset.name)
    } else {
        subset.name.to_owned()
    };
    let record_set = escape_id(&record_set, ids);
    let splits_id = format!("{record_set}_splits");
    let split_name = format!("{splits_id}/split_name");
    let data: Vec<Value> = subset
        .splits
        .iter()
        .map(|split| Value::Object(Map::from_iter([(split_name.clone(), json!(split))])))
        .collect();
    let splits = json!({
        "@type": "cr:RecordSet",
        "dataType": "cr:Split",
        "key": {"@id": split_name},
        "@id": splits_id,
        "name": splits_id,
        "description": format!("Splits for the {record_set} config."),
        "field": [{"@type": "cr:Field", "@id": split_name, "dataType": "sc:Text"}],
        "data": data,
    });
    let alternatives: Vec<String> = subset
        .splits
        .iter()
        .map(|split| regex::escape(split))
        .collect();
    let mut fields = vec![json!({
        "@type": "cr:Field",
        "@id": format!("{record_set}/split"),
        "dataType": "sc:Text",
        "source": {
            "fileSet": {"@id": file_set},
            "extract": {"fileProperty": "fullpath"},
            "transform": {"regex": format!(
                "{}/(?:partial-)?({})/.+parquet$",
                regex::escape(subset.name),
                alternatives.join("|"),
            )},
        },
        "references": {"field": {"@id": split_name}},
    })];
    let mut columns = HashSet::new();
    let mut skipped = Vec::new();
    for (name, feature) in subset.features.columns() {
        let id = format!("{record_set}/{}", escape_id(name, &mut columns));
        let column = Column { file_set, name };
        match field(&column, id, feature, &[], ids) {
            Some(field) => fields.push(field),
            None => skipped.push(name.as_str()),
        }
    }
    let mut details = String::new();
    if subset.splits.len() > 1 {
        let count = subset.splits.len();
        details += &format!("\n- {count} splits: {}", subset.splits.join(", "));
    }
    if !skipped.is_empty() {
        let plural = if skipped.len() > 1 { "s" } else { "" };
        let count = skipped.len();
        details += &format!("\n- {count} skipped column{plural}: {}", skipped.join(", "));
    }
    let mut description = format!("{address} - '{}' subset", subset.name);
    if !details.is_empty() {
        description += "\n\nAdditional information:";
        description += &details;
    }
    let features = json!({
        "@type": "cr:RecordSet",
        "@id": record_set,
        "description": description,
        "field": fields,
    });
    [splits, features]
}

/// `feature_to_croissant_field`: `None` for a feature without a Croissant
/// type, which the record set description lists as skipped. `path` is the
/// JSONPath from the column to a nested feature.
fn field(
    column: &Column<'_>,
    id: String,
    feature: &Feature,
    path: &[String],
    ids: &mut HashSet<String>,
) -> Option<Value> {
    let typed = |data_type: &str, source: Map<String, Value>| {
        json!({
            "@type": "cr:Field",
            "@id": id,
            "dataType": data_type,
            "source": source,
        })
    };
    match feature {
        Feature::Value(dtype) => Some(typed(
            value_type(dtype.arrow())?,
            source(column, path, None),
        )),
        Feature::ClassLabel(_) => Some(typed("sc:Integer", source(column, path, None))),
        Feature::Image => Some(typed("sc:ImageObject", source(column, path, Some("bytes")))),
        Feature::Audio(rate) => {
            let mut source = source(column, path, None);
            if let Some(rate) = rate.filter(|rate| *rate > 0) {
                source.insert("sampling_rate".to_owned(), json!(rate));
            }
            Some(typed("sc:AudioObject", source))
        }
        Feature::Struct(fields) => Some(record(column, id, fields, path, ids)),
        // `datasets` stores a sequence of structs as a struct of sequences.
        Feature::Sequence(item, length) => match &**item {
            Feature::Struct(fields) => {
                let fields: Vec<(String, Feature)> = fields
                    .iter()
                    .map(|(name, field)| {
                        let item = Box::new(field.clone());
                        (name.clone(), Feature::Sequence(item, *length))
                    })
                    .collect();
                Some(record(column, id, &fields, path, ids))
            }
            _ => array(column, id, feature, path, ids),
        },
        Feature::List(..) => array(column, id, feature, path, ids),
    }
}

fn record(
    column: &Column<'_>,
    id: String,
    fields: &[(String, Feature)],
    path: &[String],
    ids: &mut HashSet<String>,
) -> Value {
    let sub_fields: Vec<Value> = fields
        .iter()
        .filter_map(|(name, feature)| {
            let mut path = path.to_vec();
            path.push(json_path_key(name));
            let id = format!("{id}/{}", escape_id(name, ids));
            field(column, id, feature, &path, ids)
        })
        .collect();
    json!({"@type": "cr:Field", "@id": id, "subField": sub_fields})
}

/// The field of the innermost item, marked as an array with one
/// `arrayShape` dimension per nested list, `-1` where the length varies.
fn array(
    column: &Column<'_>,
    id: String,
    feature: &Feature,
    path: &[String],
    ids: &mut HashSet<String>,
) -> Option<Value> {
    let mut shape = Vec::new();
    let mut item = feature;
    while let Some((inner, length)) = list(item) {
        let length = length.filter(|length| *length > 0).unwrap_or(-1);
        shape.push(length.to_string());
        item = inner;
    }
    let mut field = field(column, id, item, path, ids)?;
    if let Value::Object(object) = &mut field {
        object.insert("isArray".to_owned(), json!(true));
        object.insert("arrayShape".to_owned(), json!(shape.join(",")));
    }
    Some(field)
}

/// The item and fixed length of a list feature.
fn list(feature: &Feature) -> Option<(&Feature, Option<i32>)> {
    match feature {
        Feature::List(item, length) => Some((&**item, *length)),
        Feature::Sequence(item, length) if !matches!(**item, Feature::Struct(_)) => {
            Some((&**item, *length))
        }
        _ => None,
    }
}

fn source(column: &Column<'_>, path: &[String], last: Option<&str>) -> Map<String, Value> {
    let mut source = Map::from_iter([
        ("fileSet".to_owned(), json!({"@id": column.file_set})),
        ("extract".to_owned(), json!({"column": column.name})),
    ]);
    let mut transforms: Vec<Value> = path
        .iter()
        .map(String::as_str)
        .chain(last)
        .map(|path| json!({"jsonPath": path}))
        .collect();
    let transform = match transforms.len() {
        0 => return source,
        1 => transforms.remove(0),
        _ => Value::Array(transforms),
    };
    source.insert("transform".to_owned(), transform);
    source
}

/// `HF_TO_CROISSANT_VALUE_TYPE`, by the Arrow type each dtype name denotes.
fn value_type(arrow: &DataType) -> Option<&'static str> {
    Some(match arrow {
        DataType::Binary | DataType::Utf8 | DataType::LargeUtf8 => "sc:Text",
        DataType::Boolean => "sc:Boolean",
        DataType::Date32 | DataType::Date64 => "sc:Date",
        DataType::Float16 => "cr:Float16",
        DataType::Float32 => "cr:Float32",
        DataType::Float64 => "cr:Float64",
        DataType::Int8 => "cr:Int8",
        DataType::Int16 => "cr:Int16",
        DataType::Int32 => "cr:Int32",
        DataType::Int64 => "cr:Int64",
        DataType::UInt8 => "cr:UInt8",
        DataType::UInt16 => "cr:UInt16",
        DataType::UInt32 => "cr:UInt32",
        DataType::UInt64 => "cr:UInt64",
        DataType::Time32(_) | DataType::Time64(_) => "sc:Time",
        DataType::Timestamp(_, None) => "sc:DateTime",
        _ => return None,
    })
}

/// `escape_ids`: `/` delimits Croissant references, so characters outside
/// `[a-zA-Z0-9-_.]` become `_`, and `_0` suffixes keep the result unique.
fn escape_id(id: &str, ids: &mut HashSet<String>) -> String {
    let mut escaped: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    while ids.contains(&escaped) {
        escaped.push_str("_0");
    }
    ids.insert(escaped.clone());
    escaped
}

/// `escape_jsonpath_key`: a bare key when it is a plain identifier,
/// otherwise a bracketed key with unescaped `'`, `[` and `]` escaped.
fn json_path_key(name: &str) -> String {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return name.to_owned();
    }
    let mut escaped = String::with_capacity(name.len() + 2);
    let mut previous = None;
    for c in name.chars() {
        if matches!(c, '\'' | '[' | ']') && previous != Some('\\') {
            escaped.push('\\');
        }
        escaped.push(c);
        previous = Some(c);
    }
    format!("['{escaped}']")
}

/// The Reference_Viewer JSON-LD context, unchanged.
fn context() -> Value {
    json!({
        "@language": "en",
        "@vocab": "https://schema.org/",
        "arrayShape": "cr:arrayShape",
        "citeAs": "cr:citeAs",
        "column": "cr:column",
        "conformsTo": "dct:conformsTo",
        "containedIn": "cr:containedIn",
        "cr": "http://mlcommons.org/croissant/",
        "data": {"@id": "cr:data", "@type": "@json"},
        "dataBiases": "cr:dataBiases",
        "dataCollection": "cr:dataCollection",
        "dataType": {"@id": "cr:dataType", "@type": "@vocab"},
        "dct": "http://purl.org/dc/terms/",
        "extract": "cr:extract",
        "field": "cr:field",
        "fileProperty": "cr:fileProperty",
        "fileObject": "cr:fileObject",
        "fileSet": "cr:fileSet",
        "format": "cr:format",
        "includes": "cr:includes",
        "isArray": "cr:isArray",
        "isLiveDataset": "cr:isLiveDataset",
        "jsonPath": "cr:jsonPath",
        "key": "cr:key",
        "md5": "cr:md5",
        "parentField": "cr:parentField",
        "path": "cr:path",
        "personalSensitiveInformation": "cr:personalSensitiveInformation",
        "recordSet": "cr:recordSet",
        "references": "cr:references",
        "regex": "cr:regex",
        "repeated": "cr:repeated",
        "replace": "cr:replace",
        "sc": "https://schema.org/",
        "separator": "cr:separator",
        "source": "cr:source",
        "subField": "cr:subField",
        "transform": "cr:transform",
    })
}

#[cfg(test)]
#[path = "croissant_tests.rs"]
mod tests;
