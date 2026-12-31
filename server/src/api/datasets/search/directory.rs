//! A root binds a search spec to dense live ordinals. Segment pages use local
//! ordinals so a deletion or source reorder cannot silently renumber a hit.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Root {
    version: u8,
    spec: SearchSpec,
    pub(super) segments: Vec<Segment>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Segment {
    pub(super) start: usize,
    pub(super) rows: usize,
    bytes: u64,
    center: Vec<f32>,
    page: Page,
}

#[derive(Serialize, Deserialize)]
enum Page {
    Inline(ivf::Partition),
    Stored(Artifact),
    Group(Artifact),
}

impl Segment {
    // A checkpoint covers consecutive source windows. Keep their global starts
    // when probing sparse pages so ties and row identities survive a handoff.
    pub(super) fn group(
        page: Artifact,
        leaves: &[Segment],
        spec: &SearchSpec,
    ) -> Result<Self, Error> {
        let first = leaves.first().ok_or(Error::Invalid)?;
        if leaves.len() > dataset_jobs::CHECKPOINT_SHARDS as usize {
            return Err(Error::Invalid);
        }
        let mut rows = 0;
        let mut bytes = 0;
        let mut mean = vec![0f64; spec.dimension as usize];
        for leaf in leaves {
            if leaf.start != first.start.checked_add(rows).ok_or(Error::Invalid)?
                || !(1..=MAX_ROWS).contains(&leaf.rows)
                || !(1..=MAX_FILE).contains(&leaf.bytes)
                || !valid_vector(spec, &leaf.center)
                || !matches!(&leaf.page,Page::Stored(p) if (1..=MAX_ROOT).contains(&p.bytes))
            {
                return Err(Error::Invalid);
            }
            for (v, c) in mean.iter_mut().zip(&leaf.center) {
                *v += f64::from(*c) * leaf.rows as f64;
            }
            rows += leaf.rows;
            bytes += leaf.bytes;
        }
        let mut center: Vec<_> = mean.into_iter().map(|v| (v / rows as f64) as f32).collect();
        if !valid_vector(spec, &center) {
            center.clone_from(&first.center)
        }
        Ok(Self {
            start: first.start,
            rows,
            bytes,
            center,
            page: Page::Group(page),
        })
    }

    async fn leaves(
        &self,
        reader: &Decoder<'_>,
        spec: &SearchSpec,
        origin: bool,
    ) -> Result<Vec<Segment>, Problem> {
        let Page::Group(page) = &self.page else {
            return Err(Error::Invalid.into());
        };
        let cache = &reader.server.dataset_indexes.sharded;
        let data = if origin {
            cache.read_origin(reader.repo, page, MAX_ROOT).await?
        } else {
            cache.read(reader.repo, page, MAX_ROOT).await?
        };
        let leaves: Vec<Self> = tokio::task::spawn_blocking(move || serde_json::from_slice(&data))
            .await
            .map_err(Error::from)?
            .map_err(Error::from)?;
        let bound = Self::group(page.clone(), &leaves, spec)?;
        if (bound.start, bound.rows, bound.bytes) != (self.start, self.rows, self.bytes)
            || bound.center != self.center
        {
            return Err(Error::Invalid.into());
        }
        Ok(leaves)
    }

    pub(super) async fn seal(
        reader: &sharded::Reader<'_>,
        spec: &SearchSpec,
        part: ivf::Partition,
        start: usize,
        stored: Option<Artifact>,
    ) -> Result<Self, Problem> {
        part.validate(spec)?;
        let rows = part.rows();
        let bytes = part.file.bytes;
        // Use a weighted representative for each source, retaining a real
        // center when opposing cosine clusters cancel each other out.
        let mut mean = vec![0.0f64; spec.dimension as usize];
        for list in &part.lists {
            for (v, c) in mean.iter_mut().zip(&list.center) {
                *v += f64::from(*c) * list.rows.len() as f64;
            }
        }
        let mut center = mean
            .into_iter()
            .map(|v| (v / rows as f64) as f32)
            .collect::<Vec<_>>();
        if !valid_vector(spec, &center) {
            center.clone_from(&part.lists[0].center);
        }
        let page = if let Some(page) = stored {
            Page::Stored(page)
        } else if serde_json::to_vec(&part).map_err(Error::from)?.len() <= 384 << 10 {
            Page::Inline(part)
        } else {
            Page::Stored(
                store::publish_json(
                    &reader.server.dataset_indexes.sharded,
                    reader.repo,
                    &part,
                    MAX_ROOT,
                )
                .await?,
            )
        };
        Ok(Self {
            start,
            rows,
            bytes,
            center,
            page,
        })
    }

    async fn open(
        &self,
        reader: &Decoder<'_>,
        spec: &SearchSpec,
    ) -> Result<ivf::Partition, Problem> {
        let part = match &self.page {
            Page::Group(_) => return Err(Error::Invalid.into()),
            Page::Inline(part) => part.clone(),
            Page::Stored(page) => {
                reader
                    .server
                    .dataset_indexes
                    .sharded
                    .json(reader.repo, page, MAX_ROOT)
                    .await?
            }
        };
        part.validate(spec)?;
        if part.rows() != self.rows || part.file.bytes != self.bytes {
            return Err(Error::Invalid.into());
        }
        Ok(part)
    }
}

impl Root {
    pub(super) async fn verify(&self, reader: &Decoder<'_>) -> Result<(), Problem> {
        let cache = &reader.server.dataset_indexes.sharded;
        let small = self.segments.len() <= 32
            && self.segments.iter().map(|s| s.bytes).sum::<u64>() <= MAX_TOTAL;
        // Limit origin traffic before opening any pages, even for a valid
        // directory with many near-limit pages and few live rows.
        let metadata: u64 = self
            .segments
            .iter()
            .map(|s| match &s.page {
                Page::Inline(_) => 0,
                Page::Group(file) | Page::Stored(file) => file.bytes,
            })
            .sum();
        if metadata > 128 << 20 {
            return Err(Problem::Budget);
        }
        // Large releases validate the routing tier, never re-download the corpus
        // on cutover. Each selected page and posting is authenticated on read.
        if self.version == 2 {
            use futures_util::TryStreamExt;
            return stream::iter(self.segments.iter().map(Ok::<_, Problem>))
                .try_for_each_concurrent(4, |seg| async move {
                    seg.leaves(reader, &self.spec, true).await.map(drop)
                })
                .await;
        }
        for seg in &self.segments {
            let part = match &seg.page {
                Page::Group(_) => return Err(Error::Invalid.into()),
                Page::Inline(part) => part.clone(),
                Page::Stored(page) => {
                    let bytes = cache.read_origin(reader.repo, page, MAX_ROOT).await?;
                    serde_json::from_slice::<ivf::Partition>(&bytes).map_err(Error::from)?
                }
            };
            part.validate(&self.spec)?;
            if part.rows() != seg.rows || part.file.bytes != seg.bytes {
                return Err(Error::Invalid.into());
            }
            if small {
                let bytes = cache.read_origin(reader.repo, &part.file, MAX_FILE).await?;
                let spec = self.spec.clone();
                tokio::task::spawn_blocking(move || {
                    let restored = ivf::restore(&bytes, part.file, &spec)?;
                    if restored.lists != part.lists {
                        return Err(Error::Invalid.into());
                    }
                    Ok::<_, Problem>(())
                })
                .await
                .map_err(Error::from)??;
            }
        }
        Ok(())
    }

    pub(super) fn decode(bytes: &[u8], spec: &SearchSpec, rows: u64) -> Result<Self, Error> {
        // A release pins the exact bytes of its root. Leave previously
        // approved flat directories immutable until those releases retire.
        let root = if bytes.first() == Some(&b'[') {
            let parts: Vec<ivf::Partition> = serde_json::from_slice(bytes)?;
            ivf::routes(&parts, spec, rows)?;
            let mut segments = Vec::new();
            let mut start = 0;
            for part in parts {
                let count = part.rows();
                segments.push(Segment {
                    start,
                    rows: count,
                    bytes: part.file.bytes,
                    center: part.lists[0].center.clone(),
                    page: Page::Inline(part),
                });
                start += count;
            }
            Self {
                version: 0,
                spec: spec.clone(),
                segments,
            }
        } else {
            serde_json::from_slice(bytes)?
        };
        root.validate(spec, rows)?;
        Ok(root)
    }

    pub(super) fn new(spec: &SearchSpec, segments: Vec<Segment>) -> Self {
        Self {
            version: if segments
                .first()
                .is_some_and(|s| matches!(s.page, Page::Group(_)))
            {
                2
            } else {
                1
            },
            spec: spec.clone(),
            segments,
        }
    }

    pub(super) fn validate(&self, spec: &SearchSpec, rows: u64) -> Result<(), Error> {
        if self.version > 2 || &self.spec != spec || !(1..=MAX_PARTS).contains(&self.segments.len())
        {
            return Err(Error::Invalid);
        }
        let mut end = 0;
        for seg in &self.segments {
            if self.version == 2 {
                if seg.start != end
                    || !matches!(&seg.page,Page::Group(p) if (1..=MAX_ROOT).contains(&p.bytes))
                    || !valid_vector(spec, &seg.center)
                    || !(1..=MAX_ROWS * dataset_jobs::CHECKPOINT_SHARDS as usize)
                        .contains(&seg.rows)
                    || !(1..=MAX_FILE * u64::from(dataset_jobs::CHECKPOINT_SHARDS))
                        .contains(&seg.bytes)
                {
                    return Err(Error::Invalid);
                }
                end += seg.rows;
                continue;
            }
            if matches!(seg.page, Page::Group(_))
                || seg.start != end
                || !(1..=MAX_ROWS).contains(&seg.rows)
                || !valid_vector(spec, &seg.center)
                || !(1..=MAX_FILE).contains(&seg.bytes)
            {
                return Err(Error::Invalid);
            }
            match &seg.page {
                Page::Inline(p) => {
                    p.validate(spec)?;
                    if p.rows() != seg.rows || p.file.bytes != seg.bytes {
                        return Err(Error::Invalid);
                    }
                }
                Page::Stored(file) if !(1..=MAX_ROOT).contains(&file.bytes) => {
                    return Err(Error::Invalid);
                }
                _ => {}
            }
            end += seg.rows;
        }
        if end as u64 != rows {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn choose(&self, query: &[f32], probes: usize) -> Vec<usize> {
        let mut order: Vec<_> = (0..self.segments.len()).collect();
        order.sort_by_cached_key(|&i| {
            index::ordered_float(distance(&self.spec.metric, query, &self.segments[i].center))
        });
        order.truncate(probes);
        order.sort_unstable();
        order
    }

    pub(super) async fn open(
        &self,
        reader: &Decoder<'_>,
        request: &Request,
    ) -> Result<Vec<ivf::Partition>, Problem> {
        if self.version != 2 {
            return self.open_leaves(reader, request).await;
        }
        let probes = request
            .nprobes
            .filter(|&n| n < ivf::LIMIT)
            .ok_or(Problem::Budget)?;
        let query = match &request.query {
            QueryInput::Vector { vector, .. } | QueryInput::Namespace { vector, .. }
                if valid_vector(&self.spec, vector) =>
            {
                vector
            }
            _ => return Err(input("Grouped search requires a valid query vector")),
        };
        let order = self.choose(query, probes);
        let mut remaining = MAX_TOTAL;
        for &i in &order {
            let Page::Group(file) = &self.segments[i].page else {
                return Err(Error::Invalid.into());
            };
            remaining = remaining.checked_sub(file.bytes).ok_or(Problem::Budget)?;
        }
        let groups = stream::iter(order)
            .map(|i| self.segments[i].leaves(reader, &self.spec, false))
            .buffered(4);
        tokio::pin!(groups);
        let mut leaves = Vec::new();
        while let Some(group) = groups.next().await {
            leaves.extend(group?)
        }
        let sparse = Self::new(&self.spec, leaves);
        sparse.open_leaves(reader, request).await
    }

    async fn open_leaves(
        &self,
        reader: &Decoder<'_>,
        request: &Request,
    ) -> Result<Vec<ivf::Partition>, Problem> {
        let mut seed_page = None;
        let mut order = (0..self.segments.len()).collect::<Vec<_>>();
        if let Some(n) = request.nprobes.filter(|&n| n < ivf::LIMIT) {
            if self.version > 0 && self.segments.len() > 4 {
                let seed;
                let query = match &request.query {
                    QueryInput::Vector { vector, .. } | QueryInput::Namespace { vector, .. } => {
                        vector
                    }
                    QueryInput::Text(_) => {
                        return Err(input("Text search requires complete postings"));
                    }
                    QueryInput::Row { row_idx } => {
                        let i = self
                            .segments
                            .iter()
                            .position(|seg| {
                                (*row_idx as usize)
                                    .checked_sub(seg.start)
                                    .is_some_and(|j| j < seg.rows)
                            })
                            .ok_or_else(|| input("Query row is outside this split"))?;
                        let seg = &self.segments[i];
                        let mut part = seg.open(reader, &self.spec).await?;
                        part.start = Some(seg.start);
                        let routes = ivf::routes(
                            std::slice::from_ref(&part),
                            &self.spec,
                            (seg.start + seg.rows) as u64,
                        )?;
                        let (route, pos) = routes
                            .iter()
                            .find_map(|r| {
                                r.indices()
                                    .position(|j| j as u64 == *row_idx)
                                    .map(|pos| (*r, pos))
                            })
                            .ok_or(Error::Invalid)?;
                        let block = load(reader, route, &self.spec, false).await?;
                        seed = vector(&block.batch, pos)?.to_vec();
                        seed_page = Some((i, part));
                        &seed
                    }
                };
                if !valid_vector(&self.spec, query) {
                    return Err(input("Invalid search vector"));
                }
                order = self.choose(query, n);
                if let Some((i, _)) = &seed_page
                    && !order.contains(i)
                {
                    order.push(*i);
                    order.sort_unstable();
                }
            }
        } else if !matches!(request.query, QueryInput::Text(_))
            && self.segments.iter().map(|s| s.bytes).sum::<u64>() > MAX_TOTAL
        {
            return Err(Problem::Budget);
        }
        // Pure BM25 can skip vector files entirely. Bound metadata separately
        // so a sparse hit never permits an unbounded scan of route pages.
        let metadata = order
            .iter()
            .map(|&i| match &self.segments[i].page {
                Page::Group(page) | Page::Stored(page) => page.bytes,
                Page::Inline(_) => 0,
            })
            .sum::<u64>();
        if metadata > MAX_TOTAL {
            return Err(Problem::Budget);
        }
        let mut parts = Vec::new();
        for i in order {
            let seg = &self.segments[i];
            let mut part = if let Some((_, part)) = seed_page.take_if(|(j, _)| *j == i) {
                part
            } else {
                seg.open(reader, &self.spec).await?
            };
            part.start = Some(seg.start);
            parts.push(part);
        }
        Ok(parts)
    }
}

#[cfg(test)]
#[path = "directory_tests.rs"]
mod tests;
