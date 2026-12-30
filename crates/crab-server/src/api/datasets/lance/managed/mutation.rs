//! One typed comparison and literal assignments. Never execute client SQL.
use super::*;
use arrow_array::{
    ArrayRef, BooleanArray, Float32Array, Float64Array, Int32Array, Int64Array, StringArray,
};
use arrow_schema::DataType;
use arrow_select::{concat::concat_batches, filter::filter_record_batch, interleave::interleave};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: Option<[String; 2]>,
    predicate: String,
    updates: Option<Vec<[String; 2]>>,
}

fn literal(ty: &DataType, value: &Value) -> Option<ArrayRef> {
    Some(match ty {
        DataType::Boolean => Arc::new(BooleanArray::from(vec![value.as_bool()?])),
        DataType::Utf8 => Arc::new(StringArray::from(vec![value.as_str()?])),
        DataType::Int32 => Arc::new(Int32Array::from(vec![i32::try_from(value.as_i64()?).ok()?])),
        DataType::Int64 => Arc::new(Int64Array::from(vec![value.as_i64()?])),
        DataType::Float32 => {
            let n = value.as_f64()? as f32;
            if !n.is_finite() {
                return None;
            }
            Arc::new(Float32Array::from(vec![n]))
        }
        DataType::Float64 => Arc::new(Float64Array::from(vec![value.as_f64()?])),
        _ => return None,
    })
}

fn edit(
    batch: RecordBatch,
    name: &[String; 2],
    right: Right,
    body: &[u8],
) -> Result<(RecordBatch, usize), Problem> {
    let edit: Edit =
        serde_json::from_slice(body).map_err(|_| input("Invalid managed table edit"))?;
    if edit.id.as_ref().is_some_and(|id| id != name)
        || (right == Right::Update) != edit.updates.is_some()
        || edit
            .updates
            .as_ref()
            .is_some_and(|u| !(1..=16).contains(&u.len()))
    {
        return Err(input(
            "Expected matching table and literal assignments for updates only",
        ));
    }
    let predicate = search::predicate(&edit.predicate)?;
    let schema = batch.schema();
    let column = |key: &str| {
        schema
            .index_of(key)
            .map_err(|_| input("Unknown managed column"))
    };
    let index = column(&predicate.column)?;
    let ty = schema.field(index).data_type();
    if literal(ty, &predicate.value).is_none()
        || matches!(ty, DataType::Float32 | DataType::Float64)
    {
        return Err(input(
            "Expected a typed integer, string or boolean comparison",
        ));
    }
    let mut writer = WriterBuilder::new()
        .with_explicit_nulls(true)
        .build::<_, JsonArray>(Vec::new());
    writer
        .write(&batch.project(&[index]).map_err(Error::from)?)
        .map_err(Error::from)?;
    writer.finish().map_err(Error::from)?;
    let rows: Vec<Value> = serde_json::from_slice(&writer.into_inner()).map_err(Error::from)?;
    let selected = rows
        .iter()
        .map(|row| {
            predicate
                .op
                .matches(&row[&predicate.column], &predicate.value)
        })
        .collect::<Vec<_>>();
    let affected = selected.iter().filter(|&&yes| yes).count();
    let Some(updates) = edit.updates else {
        let keep = BooleanArray::from_iter(selected.iter().map(|yes| Some(!yes)));
        return Ok((
            filter_record_batch(&batch, &keep).map_err(Error::from)?,
            affected,
        ));
    };
    let mut columns = batch.columns().to_vec();
    let mut seen = HashSet::new();
    let indices = selected
        .iter()
        .enumerate()
        .map(|(i, &yes)| if yes { (1, 0) } else { (0, i) })
        .collect::<Vec<_>>();
    let mut remaining = 8 << 20;
    for [field, expression] in updates {
        let i = column(&field)?;
        if !seen.insert(i) {
            return Err(input("Duplicate assignment"));
        }
        let value = search::predicate(&format!("x = {expression}"))?.value;
        let replacement = literal(schema.field(i).data_type(), &value)
            .ok_or_else(|| input("Assignment type mismatch"))?;
        let bytes = value.as_str().map_or(8, str::len).saturating_mul(affected);
        if bytes > remaining {
            return Err(Problem::Budget);
        }
        remaining -= bytes;
        columns[i] = interleave(&[batch.column(i).as_ref(), replacement.as_ref()], &indices)
            .map_err(Error::from)?;
    }
    Ok((
        RecordBatch::try_new(schema, columns).map_err(Error::from)?,
        affected,
    ))
}

fn encode(batch: &RecordBatch) -> Result<Vec<u8>, Error> {
    let mut ipc = Vec::new();
    let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut ipc, &batch.schema())?;
    writer.write(batch)?;
    writer.finish()?;
    drop(writer);
    Ok(ipc)
}

pub(super) fn combine(files: Vec<Vec<u8>>) -> Result<Vec<u8>, Error> {
    let batches = files
        .iter()
        .map(|ipc| decode(ipc, 16384))
        .collect::<Result<Vec<_>, _>>()?;
    let schema = batches.first().ok_or(Error::Invalid)?.schema();
    if batches
        .iter()
        .map(|b| b.get_array_memory_size())
        .sum::<usize>()
        > 8 << 20
    {
        return Err(Error::Invalid);
    }
    encode(&concat_batches(&schema, &batches)?)
}

pub(super) fn apply(
    delta: bool,
    prior: Option<Vec<u8>>,
    name: [String; 2],
    right: Right,
    body: Bytes,
) -> Result<(Vec<u8>, usize, usize), Problem> {
    let previous = prior.as_deref().map(|ipc| decode(ipc, 16384)).transpose()?;
    let (batch, affected) = if right == Right::Insert {
        let added = decode(&body, 16384)?;
        let count = added.num_rows();
        if let Some(old) = previous {
            if !old
                .schema()
                .fields()
                .iter()
                .map(|f| (f.name(), f.data_type(), f.is_nullable()))
                .eq(added
                    .schema()
                    .fields()
                    .iter()
                    .map(|f| (f.name(), f.data_type(), f.is_nullable())))
                || count == 0
            {
                return Err(input(
                    "Append must match the current schema and contain rows",
                ));
            }
            if delta {
                (added, count)
            } else {
                (
                    concat_batches(&old.schema(), [&old, &added]).map_err(Error::from)?,
                    count,
                )
            }
        } else {
            (added, count)
        }
    } else {
        edit(previous.ok_or(Problem::LanceConflict)?, &name, right, &body)?
    };
    if batch.num_rows() > 16384 || batch.get_array_memory_size() > 8 << 20 {
        return Err(Problem::Budget);
    }
    Ok((encode(&batch)?, batch.num_rows(), affected))
}
