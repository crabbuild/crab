//! The immutable root routes queries before any vector files are opened.
//! Local row ordinals let the same packed source move between split positions.
use super::*;

pub(super) const LIMIT: usize = 16;

// Representatives are actual local rows. Choose the next one furthest
// from its nearest representative. Stop at duplicate points.
pub(super) fn train(values: &[f32], spec: &SearchSpec) -> Vec<u32> {
    let vectors: Vec<_> = values.chunks_exact(spec.dimension as usize).collect();
    let mut labels = vec![0; vectors.len()];
    let mut distances = vec![f64::INFINITY; vectors.len()];
    let mut center = 0;
    let metric = if spec.metric == "dot" {
        "l2"
    } else {
        &spec.metric
    };
    for _ in 0..vectors.len().isqrt().min(LIMIT) {
        let mut farthest = 0;
        for (i, vector) in vectors.iter().enumerate() {
            let d = distance(metric, vector, vectors[center]);
            if d < distances[i] {
                distances[i] = d;
                labels[i] = center as u32;
            }
            if distances[i] > distances[farthest] {
                farthest = i;
            }
        }
        if distances[farthest] <= 0.0 {
            break;
        }
        center = farthest;
    }
    labels
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Posting {
    pub center: Vec<f32>,
    pub rows: Vec<u16>,
    pub block: Artifact,
    #[serde(default)]
    pub fields: hybrid::Fields,
    // Complete low-cardinality tuples allow pruning before the GET. If the
    // summary would exceed its budget, evaluate filters on the probed list.
    pub tuples: Option<Vec<Value>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Partition {
    #[serde(skip)]
    pub start: Option<usize>,
    pub file: Artifact,
    pub lists: Vec<Posting>,
}

impl Partition {
    pub(super) fn rows(&self) -> usize {
        self.lists.iter().map(|list| list.rows.len()).sum()
    }

    pub(super) fn validate(&self, spec: &SearchSpec) -> Result<(), Error> {
        let count = self.rows();
        if !(1..=MAX_ROWS).contains(&count)
            || !(1..=LIMIT).contains(&self.lists.len())
            || !(1..=MAX_FILE).contains(&self.file.bytes)
        {
            return Err(Error::Invalid);
        }
        let mut seen = vec![false; count];
        let mut remaining = self.file.bytes;
        for list in &self.lists {
            if list.rows.is_empty()
                || list.block.bytes == 0
                || !valid_vector(spec, &list.center)
                || list.tuples.as_ref().is_some_and(|rows| {
                    rows.is_empty() || rows.len() > 8 || rows.iter().any(|row| !row.is_object())
                })
            {
                return Err(Error::Invalid);
            }
            remaining = remaining
                .checked_sub(list.block.bytes)
                .ok_or(Error::Invalid)?;
            list.fields.validate(self.file.bytes - remaining)?;
            remaining = remaining
                .checked_sub(list.fields.size())
                .ok_or(Error::Invalid)?;
            for &row in &list.rows {
                let slot = seen.get_mut(usize::from(row)).ok_or(Error::Invalid)?;
                if std::mem::replace(slot, true) {
                    return Err(Error::Invalid);
                }
            }
        }
        if !(5..=MAX_ROOT + 4).contains(&remaining) {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

pub(super) fn finish(packed: &mut Vec<u8>, lists: &[Posting]) -> Result<(), Problem> {
    let footer = serde_json::to_vec(&lists).map_err(Error::from)?;
    if footer.len() > MAX_ROOT as usize {
        return Err(Problem::Budget);
    }
    packed.extend_from_slice(&footer);
    packed.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    Ok(())
}

pub(super) fn restore(
    body: &[u8],
    file: Artifact,
    spec: &SearchSpec,
) -> Result<Partition, Problem> {
    if body.len() as u64 != file.bytes {
        return Err(Error::Invalid.into());
    }
    let (data, length) = body.split_last_chunk::<4>().ok_or(Error::Invalid)?;
    let size = u32::from_le_bytes(*length) as usize;
    let start = data
        .len()
        .checked_sub(size)
        .filter(|_| size <= MAX_ROOT as usize)
        .ok_or(Error::Invalid)?;
    let lists = serde_json::from_slice(&data[start..]).map_err(Error::from)?;
    let part = Partition {
        start: None,
        file,
        lists,
    };
    part.validate(spec)?;
    let mut offset = 0;
    for list in &part.lists {
        let end = offset + list.block.bytes as usize;
        let block = data.get(offset..end).ok_or(Error::Invalid)?;
        if *blake3::hash(block).as_bytes() != list.block.digest {
            return Err(Error::Invalid.into());
        }
        offset = end;
        for (start, a) in list.fields.pages.values() {
            let end = offset + a.bytes as usize;
            if *start != offset as u64
                || blake3::hash(data.get(offset..end).ok_or(Error::Invalid)?).as_bytes()
                    != &a.digest
            {
                return Err(Error::Invalid.into());
            }
            offset = end;
        }
    }
    if offset != start {
        return Err(Error::Invalid.into());
    }
    Ok(part)
}

#[derive(Clone, Copy)]
pub(super) struct Route<'a> {
    pub file: &'a Artifact,
    pub offset: u64,
    pub list: &'a Posting,
    pub start: usize,
}

impl Route<'_> {
    pub(super) fn indices(&self) -> impl Iterator<Item = usize> {
        self.list
            .rows
            .iter()
            .map(|&row| self.start + usize::from(row))
    }
}

pub(super) fn routes<'a>(
    partitions: &'a [Partition],
    spec: &SearchSpec,
    rows: u64,
) -> Result<Vec<Route<'a>>, Error> {
    if !(1..=MAX_PARTS).contains(&partitions.len()) || rows > (MAX_PARTS * MAX_ROWS) as u64 {
        return Err(Error::Invalid);
    }
    let mut start = 0;
    let sparse = partitions[0].start.is_some();
    let mut routes = Vec::new();
    for part in partitions {
        part.validate(spec)?;
        if sparse != part.start.is_some()
            || part.start.is_some_and(|s| s < start || s > rows as usize)
        {
            return Err(Error::Invalid);
        }
        start = part.start.unwrap_or(start);
        let mut offset = 0;
        for list in &part.lists {
            routes.push(Route {
                file: &part.file,
                offset,
                list,
                start,
            });
            offset += list.block.bytes + list.fields.size();
        }
        start += part.rows();
    }
    if start as u64 > rows || (!sparse && start as u64 != rows) {
        return Err(Error::Invalid);
    }
    Ok(routes)
}

pub(super) fn order(
    routes: &mut Vec<Route<'_>>,
    query: &[f32],
    metric: &str,
    exclude: Option<usize>,
    selection: &rows::Selection,
) {
    routes.retain(|r| {
        r.indices().any(|i| Some(i) != exclude)
            && r.list
                .tuples
                .as_ref()
                .is_none_or(|tuples| tuples.iter().any(|row| rows::matches_row(row, selection)))
    });
    // Stable input order breaks equal-distance ties across sources.
    routes.sort_by_cached_key(|r| index::ordered_float(distance(metric, query, &r.list.center)));
}
