//! Lance Namespace QueryTable over a pinned, prepared split.
use super::*;
use arrow_array::ArrayRef;
use arrow_ipc::writer::FileWriter;
use axum::http::HeaderMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Columns {
    column_names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vector {
    single_vector: Vec<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableQuery {
    id: Option<[String; 2]>,
    vector: Vector,
    vector_column: Option<String>,
    distance_type: Option<String>,
    k: usize,
    offset: Option<usize>,
    columns: Option<Columns>,
    version: Option<u64>,
    filter: Option<String>,
    prefilter: Option<bool>,
    bypass_vector_index: Option<bool>,
    nprobes: Option<usize>,
}

pub(in crate::api::datasets) async fn query_table(
    server: Arc<Server>,
    principal: Principal,
    repo: Arc<Repository>,
    selector: index::Selector,
    headers: HeaderMap,
    body: Value,
) -> Result<Response, Problem> {
    let mut specs = headers.get_all("x-crab-search-spec").iter();
    let spec = specs
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| input("Supply the prepared x-crab-search-spec"))?;
    let query: TableQuery = serde_json::from_value(body)
        .map_err(|_| input("Unsupported Lance query or vector shape"))?;
    if specs.next().is_some()
        || query
            .id
            .is_some_and(|[config, split]| config != selector.config || split != selector.split)
        || query.prefilter == Some(false)
        || query.nprobes.is_some() && query.bypass_vector_index == Some(true)
    {
        return Err(input("Conflicting table or query options"));
    }
    let mut releases = headers.get_all("x-crab-release").iter();
    let release = releases
        .next()
        .map(|header| {
            header
                .to_str()
                .ok()
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                .ok_or_else(|| input("Invalid release ID"))
        })
        .transpose()?;
    if releases.next().is_some() {
        return Err(input("Expected one release ID"));
    }
    let request = Request {
        text: None,
        release,
        rev: selector.rev,
        config: selector.config,
        split: selector.split,
        spec: spec.into(),
        query: QueryInput::Namespace {
            vector: query.vector.single_vector,
            column: query.vector_column,
            metric: query.distance_type,
            version: query.version,
            offset: query.offset.unwrap_or_default(),
        },
        k: query.k,
        columns: query.columns.map(|c| c.column_names),
        conditions: query
            .filter
            .as_deref()
            .map(predicate)
            .transpose()?
            .into_iter()
            .collect(),
        unique_key: None,
        nprobes: query.nprobes,
    };
    execute(server, principal, repo, request).await
}

// A single scalar comparison. Never pass arbitrary client SQL to a decoder.
pub(in crate::api::datasets) fn predicate(filter: &str) -> Result<rows::Predicate, Problem> {
    let invalid = || input("Expected a single scalar comparison");
    let mut tokens = filter.split_whitespace();
    let column = tokens.next().ok_or_else(invalid)?;
    if !column
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(invalid());
    }
    let op = match tokens.next() {
        Some("=") => rows::Operator::Eq,
        Some("!=") => rows::Operator::Ne,
        Some(">=") => rows::Operator::Ge,
        Some(">") => rows::Operator::Gt,
        Some("<=") => rows::Operator::Le,
        Some("<") => rows::Operator::Lt,
        _ => return Err(invalid()),
    };
    let literal = tokens.next().ok_or_else(invalid)?;
    if tokens.next().is_some() {
        return Err(invalid());
    }
    let value = match literal
        .strip_prefix('\'')
        .and_then(|v| v.strip_suffix('\''))
    {
        Some(s) if !s.contains('\'') => Value::String(s.into()),
        _ => serde_json::from_str(literal)
            .ok()
            .filter(|v: &Value| v.is_number() || v.is_boolean())
            .ok_or_else(invalid)?,
    };
    Ok(rows::Predicate {
        column: column.into(),
        op,
        value,
    })
}

pub(super) fn encode(
    columns: &[String],
    batches: &[RecordBatch],
    hits: &[(f64, usize, Value)],
) -> Result<Vec<u8>, Problem> {
    if columns
        .iter()
        .enumerate()
        .any(|(i, c)| c == "_distance" || columns[..i].contains(c))
    {
        return Err(input("Expected distinct columns excluding _distance"));
    }
    // Slice the original arrays. JSON or f64 intermediates would lose large
    // integer keys. A zero-hit result still carries the projected schema.
    let project = |batch: &RecordBatch, offset, len, distance: f32| -> Result<RecordBatch, Error> {
        let mut fields = Vec::new();
        for name in columns {
            let values = batch.column_by_name(name).ok_or(Error::Invalid)?;
            fields.push((name.as_str(), values.slice(offset, len)));
        }
        fields.push((
            "_distance",
            Arc::new(Float32Array::from(vec![distance; len])) as ArrayRef,
        ));
        Ok(RecordBatch::try_from_iter_with_nullable(
            fields.into_iter().map(|(name, array)| (name, array, true)),
        )?)
    };
    let schema = project(batches.first().ok_or(Error::Invalid)?, 0, 0, 0.0)?.schema();
    let mut writer = FileWriter::try_new(Vec::new(), &schema).map_err(Error::from)?;
    for (distance, index, _) in hits {
        let mut offset = *index;
        let batch = batches
            .iter()
            .find(|batch| {
                if offset < batch.num_rows() {
                    return true;
                }
                offset -= batch.num_rows();
                false
            })
            .ok_or(Error::Invalid)?;
        let distance = *distance as f32;
        if !distance.is_finite() {
            return Err(input("Distance exceeds float32 range"));
        }
        let record = project(batch, offset, 1, distance)?;
        if record.schema() != schema {
            return Err(Error::Invalid.into());
        }
        writer.write(&record).map_err(Error::from)?;
        if writer.get_ref().len() > 4 << 20 {
            return Err(Problem::Budget);
        }
    }
    let bytes = writer.into_inner().map_err(Error::from)?;
    if bytes.len() > 4 << 20 {
        return Err(Problem::Budget);
    }
    Ok(bytes)
}
