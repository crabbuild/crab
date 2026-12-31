//! Search a pinned local IVF_FLAT index, including live rows outside its coverage.
use super::{Result, transaction};
use arrow_array::{Array, Float32Array};
use arrow_cast::display::array_value_to_string;
use arrow_schema::DataType;
use lance::{Dataset, index::DatasetIndexInternalExt};
use lance_index::{
    metrics::NoOpMetricsCollector,
    vector::{quantizer::QuantizationType, v3::subindex::SubIndexType},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    io::{self, Write},
    sync::Arc,
};

#[derive(Deserialize)]
struct Query {
    field: String,
    key: String,
    vector: Vec<f32>,
    k: usize,
    review: bool,
}

fn reject(reason: &str) -> Result<()> {
    writeln!(io::stdout().lock(), "{}", json!(["invalid", reason]))?;
    Ok(())
}

fn identity(column: &dyn Array, row: usize) -> Result<String> {
    if column.is_null(row) {
        return Err("missing key".into());
    }
    // Keep integer keys lossless when results cross JavaScript's number boundary.
    let key = array_value_to_string(column, row)?;
    if key.is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
        return Err("invalid key".into());
    }
    Ok(key)
}

pub(super) async fn process(dataset: &Dataset, rows: usize, input: &[u8]) -> Result<()> {
    let Query {
        field,
        key,
        vector,
        k,
        review,
    } = serde_json::from_slice(input)?;
    let schema = dataset.schema();
    let Some(column) = schema.field(&field) else {
        return reject("vector");
    };
    if !matches!(column.data_type(),DataType::FixedSizeList(item,n) if item.data_type()==&DataType::Float32 && n as usize==vector.len())
    {
        return reject("vector");
    }
    let Some(key_field) = schema.field(&key) else {
        return reject("key");
    };
    let ty = key_field.data_type();
    if !ty.is_integer() && !ty.is_string() {
        return reject("key");
    }
    let indices = transaction::indices(dataset).await?;
    let matching: Vec<_> = indices
        .iter()
        .filter(|i| i.fields.first() == Some(&column.id))
        .collect();
    let [index] = matching.as_slice() else {
        return reject("index");
    };
    if indices.iter().filter(|i| i.name == index.name).count() != 1 {
        return reject("index");
    }
    let covered = index.fragment_bitmap.as_ref().ok_or("missing coverage")?;
    let fragments = &dataset.manifest().fragments;
    let indexed = fragments
        .iter()
        .filter(|f| u32::try_from(f.id).is_ok_and(|id| covered.contains(id)))
        .count();
    if indexed == 0 {
        return reject("index");
    }
    let native = dataset
        .open_vector_index(&field, &index.uuid, &NoOpMetricsCollector)
        .await?;
    if !matches!(
        native.sub_index_type(),
        (SubIndexType::Flat, QuantizationType::Flat)
    ) {
        return reject("index");
    }
    let metric = native.metric_type();
    if metric.to_string() == "cosine" && vector.iter().all(|v| *v == 0.0) {
        return reject("vector");
    }
    let partitions = native.total_partitions();
    if partitions == 0 {
        return reject("index");
    }
    let vector = Float32Array::from(vector);
    // Ask Lance for the same nearest centroids the scanner will visit. Stop
    // at a clear L2 cluster boundary or reserve space for keys and the tail.
    let (ids, distances) = native.find_partitions(&lance_index::vector::Query {
        column: field.clone(),
        key: Arc::new(vector.clone()),
        k,
        lower_bound: None,
        upper_bound: None,
        minimum_nprobes: 1,
        maximum_nprobes: Some(partitions.min(32)),
        ef: None,
        refine_factor: None,
        metric_type: Some(metric),
        use_index: true,
        query_parallelism: 0,
        dist_q_c: 0.0,
        approx_mode: Default::default(),
    })?;
    let mut remaining = (k * 3 / 2).clamp(3, 15) << 20;
    let mut probes = 0;
    let mut candidates = 0;
    let l2 = metric.to_string() == "l2";
    for (&id, &distance) in ids.values().iter().zip(distances.values()) {
        let size = native.partition_size(id as usize);
        let bytes = size.saturating_mul(vector.len() * 4 + 8);
        if probes > 0
            && (bytes > remaining
                || (l2 && probes >= 2 && candidates >= k && distance > 4.0 * distances.value(0)))
        {
            break;
        }
        remaining = remaining.saturating_sub(bytes);
        candidates += size;
        probes += 1;
    }
    if probes == 0 {
        return reject("index");
    }
    let mut positions = HashMap::new();
    if review {
        if rows > 16384 {
            return reject("limit");
        }
        // Row ordinals change on edits. Verify identity over both full live key
        // columns before using it to link an ANN match back to the pinned grid.
        let batch = dataset
            .scan()
            .use_index(false)
            .use_scalar_index(false)
            .scan_in_order(true)
            .project(&[key.as_str()])?
            .try_into_batch()
            .await?;
        if batch.num_rows() != rows {
            return reject("key");
        }
        for row in 0..rows {
            let Ok(id) = identity(batch.column(0).as_ref(), row) else {
                return reject("key");
            };
            if positions.insert(id, row).is_some() {
                return reject("key");
            }
        }
    }
    // Selecting a segment alone skips the unindexed tail. Include all pinned
    // fragments so Lance merges new rows and masks deletions on both paths.
    let mut scan = dataset.scan();
    scan.project(&[key.as_str()])?
        .nearest(&field, &vector, k)?
        .distance_metric(metric)
        .nprobes(probes)
        .use_index(true)
        .with_fragments(fragments.to_vec())
        .with_index_segments(vec![index.uuid])?;
    let batch = scan.try_into_batch().await?;
    let ids = batch.column_by_name(&key).ok_or("missing key")?;
    let distances = batch
        .column_by_name("_distance")
        .and_then(|c| c.as_any().downcast_ref::<Float32Array>())
        .ok_or("missing distance")?;
    let mut hits = Vec::new();
    for row in 0..batch.num_rows() {
        let Ok(id) = identity(ids.as_ref(), row) else {
            return reject("key");
        };
        let position = positions.get(&id);
        if (review && position.is_none())
            || distances.is_null(row)
            || !distances.value(row).is_finite()
        {
            return reject("vector");
        }
        hits.push(json!({"key":id,"distance":distances.value(row),"row_idx":position}));
    }
    let result = serde_json::to_vec(
        &json!({"metric":metric.to_string(),"key_type":ty.to_string(),
        "probes":probes,"partitions":partitions,"indexed_fragments":indexed,"fragments":fragments.len(),"hits":hits}),
    )?;
    let mut out = io::stdout().lock();
    writeln!(out, "{}", json!(["nearest", result.len(), rows]))?;
    out.write_all(&result)?;
    Ok(())
}
