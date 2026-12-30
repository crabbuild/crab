//! Column bitmaps and lexical postings are independently authenticated ranges
//! in the same immutable file as the vector lists.
use super::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Text {
    column: String,
    query: String,
    pub(super) reranker: Option<String>,
}

impl Request {
    pub(super) fn lexical(&self) -> Option<&Text> {
        match &self.query {
            QueryInput::Text(t) => Some(t),
            _ => self.text.as_ref(),
        }
    }
}

fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}

type Terms = BTreeMap<String, Vec<(u16, u32, u32)>>;
type Bitmaps = Vec<(Value, Vec<(usize, u64)>)>;

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fields {
    // Ordinal in the projection, not a user-controlled file name.
    lengths: BTreeMap<usize, u64>,
    pub(super) pages: BTreeMap<String, (u64, Artifact)>,
    #[serde(skip)]
    pub(super) matches: Option<Vec<bool>>,
}

fn bucket(col: usize, term: &str) -> String {
    format!("{col}/{}", blake3::hash(term.as_bytes()).as_bytes()[0] % 32)
}

impl Fields {
    pub(super) fn size(&self) -> u64 {
        self.pages
            .values()
            .fold(0u64, |n, (_, a)| n.saturating_add(a.bytes))
    }

    pub(super) fn validate(&self, mut offset: u64) -> Result<(), Error> {
        for (start, part) in self.pages.values() {
            if *start != offset || !(1..=MAX_FILE).contains(&part.bytes) {
                return Err(Error::Invalid);
            }
            offset = offset.checked_add(part.bytes).ok_or(Error::Invalid)?;
        }
        Ok(())
    }

    pub(super) fn build(
        group: &RecordBatch,
        spec: &SearchSpec,
        packed: &mut Vec<u8>,
    ) -> Result<Self, Error> {
        let mut fields = Self::default();
        if spec.columns.is_empty() {
            return Ok(fields);
        }
        let rows: Vec<Value> = serde_json::from_slice(&project(group, spec)?)?;
        let mut pages = BTreeMap::new();
        for (col, name) in spec.columns.iter().enumerate() {
            let mut bitmaps = BTreeMap::<_, (Value, BTreeMap<usize, u64>)>::new();
            let mut terms = BTreeMap::<String, Terms>::new();
            let is_text = group.column(col + 1).data_type() == &arrow_schema::DataType::Utf8;
            if is_text {
                fields.lengths.insert(col, 0);
            }
            for (i, row) in rows.iter().enumerate() {
                let value = &row[name];
                let key = index::scalar(value).ok_or(Error::Invalid)?;
                let (_, words) = bitmaps
                    .entry(key)
                    .or_insert_with(|| (value.clone(), BTreeMap::new()));
                *words.entry(i / 64).or_default() |= 1u64 << (i % 64);
                if let Some(s) = value.as_str() {
                    let mut count = BTreeMap::<String, u32>::new();
                    let mut length = 0;
                    for term in tokens(s) {
                        *count.entry(term).or_default() += 1;
                        length += 1;
                    }
                    *fields.lengths.entry(col).or_default() += u64::from(length);
                    for (term, freq) in count {
                        terms
                            .entry(bucket(col, &term))
                            .or_default()
                            .entry(term)
                            .or_default()
                            .push((i as u16, freq, length));
                    }
                }
            }
            let bitmaps: Bitmaps = bitmaps
                .into_values()
                .map(|(v, w)| (v, w.into_iter().collect()))
                .collect();
            pages.insert(col.to_string(), serde_json::to_vec(&bitmaps)?);
            for (key, postings) in terms {
                pages.insert(key, serde_json::to_vec(&postings)?);
            }
        }
        for (name, data) in pages {
            let page = Artifact {
                bytes: data.len() as u64,
                digest: *blake3::hash(&data).as_bytes(),
            };
            fields.pages.insert(name, (packed.len() as u64, page));
            packed.extend(data);
            if packed.len() > MAX_FILE as usize {
                return Err(Error::Input("Search postings exceed the segment budget"));
            }
        }
        Ok(fields)
    }
}

fn column(spec: &SearchSpec, name: &str) -> Result<usize, Problem> {
    spec.columns
        .iter()
        .position(|v| v == name)
        .ok_or_else(|| input("Unknown indexed column"))
}

pub(super) async fn prepare(
    reader: &Decoder<'_>,
    parts: &mut [ivf::Partition],
    request: &Request,
    spec: &SearchSpec,
    total: u64,
) -> Result<HashMap<usize, f64>, Problem> {
    let text = request.lexical();
    if text.is_none() && (request.conditions.is_empty() || request.unique_key.is_some()) {
        return Ok(HashMap::new());
    }
    let mut wanted = BTreeSet::new();
    for predicate in &request.conditions {
        wanted.insert(column(spec, &predicate.column)?.to_string());
    }
    let mut terms = BTreeSet::new();
    let mut sum = 0;
    if let Some(t) = text {
        if t.query.len() > 512 || t.reranker.as_deref().is_some_and(|r| r != "phrase-v1") {
            return Err(input("Invalid text query or reranker revision"));
        }
        terms.extend(tokens(&t.query));
        if !(1..=16).contains(&terms.len()) {
            return Err(input("Expected 1 to 16 terms"));
        }
        let col = column(spec, &t.column)?;
        for part in &*parts {
            for list in &part.lists {
                sum += *list
                    .fields
                    .lengths
                    .get(&col)
                    .ok_or_else(|| input("Missing text index"))?;
            }
        }
        wanted.extend(terms.iter().map(|s| bucket(col, s)));
    }
    let mut postings = BTreeMap::<String, Vec<(usize, u32, u32)>>::new();
    let mut count = 0;
    let mut bytes = 0;
    for part in parts {
        let start = part.start.ok_or(Error::Invalid)?;
        for list in &mut part.lists {
            if list.fields.pages.is_empty() && text.is_none() {
                continue;
            }
            let n = list.rows.len();
            let mut matches = vec![true; n];
            for name in &wanted {
                let Some((offset, page)) = list.fields.pages.get(name) else {
                    if name.contains('/') {
                        continue;
                    }
                    return Err(Error::Invalid.into());
                };
                count += 1;
                bytes += page.bytes;
                if count > 256 || bytes > MAX_TOTAL {
                    return Err(Problem::Budget);
                }
                let cache = &reader.server.dataset_indexes.sharded;
                let data = cache
                    .read_part(reader.repo, reader.server, &part.file, *offset, page)
                    .await?;
                if name.contains('/') {
                    let page: Terms = serde_json::from_slice(&data).map_err(Error::from)?;
                    for (term, entries) in page {
                        if !terms.contains(&term) {
                            continue;
                        }
                        let dst = postings.entry(term).or_default();
                        for (i, tf, len) in entries {
                            let ordinal = start
                                + usize::from(*list.rows.get(i as usize).ok_or(Error::Invalid)?);
                            if tf == 0 || tf > len {
                                return Err(Error::Invalid.into());
                            }
                            dst.push((ordinal, tf, len));
                        }
                    }
                } else {
                    let values: Bitmaps = serde_json::from_slice(&data).map_err(Error::from)?;
                    let col = name.parse::<usize>().map_err(|_| Error::Invalid)?;
                    for predicate in request
                        .conditions
                        .iter()
                        .filter(|p| spec.columns[col] == p.column)
                    {
                        let mut mask = vec![0u64; n.div_ceil(64)];
                        for (v, words) in &values {
                            if predicate.op.matches(v, &predicate.value) {
                                for &(word, bits) in words {
                                    *mask.get_mut(word).ok_or(Error::Invalid)? |= bits
                                }
                            }
                        }
                        for (i, m) in matches.iter_mut().enumerate() {
                            *m &= mask[i / 64] & (1 << (i % 64)) != 0;
                        }
                    }
                }
            }
            list.fields.matches = Some(matches);
        }
    }
    let mut scores = HashMap::new();
    let avg = sum as f64 / total as f64;
    for entries in postings.into_values() {
        let df = entries.len() as f64;
        if df > total as f64 || avg <= 0.0 {
            return Err(Error::Invalid.into());
        }
        let idf = ((total as f64 + 1.0) / (df + 0.5)).ln();
        for (i, tf, len) in entries {
            let tf = f64::from(tf);
            *scores.entry(i).or_default() +=
                idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * f64::from(len) / avg));
        }
    }
    Ok(scores)
}

pub(super) fn fuse(
    hits: &mut [(f64, usize, Value)],
    ordinals: &[usize],
    scores: &HashMap<usize, f64>,
    t: &Text,
    hybrid: bool,
) {
    if hybrid {
        let mut lexical: Vec<_> = hits
            .iter()
            .filter_map(|(_, i, _)| scores.get(&ordinals[*i]).map(|s| (*i, *s)))
            .collect();
        lexical
            .sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(ordinals[a.0].cmp(&ordinals[b.0])));
        let ranks: HashMap<_, _> = lexical
            .iter()
            .enumerate()
            .map(|(rank, (i, _))| (*i, 1.0 / (61 + rank) as f64))
            .collect();
        for (rank, (d, i, _)) in hits.iter_mut().enumerate() {
            *d = -(1.0 / (61 + rank) as f64 + ranks.get(i).copied().unwrap_or_default());
        }
        hits.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(ordinals[a.1].cmp(&ordinals[b.1])));
    }
    if t.reranker.is_some() {
        let phrase = t.query.to_lowercase();
        let end = 100.min(hits.len());
        hits[..end].sort_by_key(|(_, _, row)| {
            !row[&t.column]
                .as_str()
                .is_some_and(|s| s.to_lowercase().contains(&phrase))
        });
    }
}
