//! A source partition is sealed independently of its current split ordinal.
use super::*;
use crate::{
    api::artifact_content::ProjectionReuse,
    cells::repository::dataset_jobs::{CheckpointPage, Progress, Receipt, Status, Update},
};
use arrow_array::{Array, ArrayRef, FixedSizeListArray, Float32Array};
use arrow_ipc::writer::StreamWriter;
use arrow_schema::{DataType, Field};
use bytes::Bytes;
use index::PreparationLease;

enum Source<'a> {
    Table(&'a lance::Declaration, u64, usize),
    Parquet(&'a str),
    Converted(Artifact, index::Key),
}

async fn sources<'a>(
    reader: &sharded::Reader<'_>,
    spec: &SearchSpec,
    split: &SplitView<'a>,
) -> Result<Vec<Source<'a>>, Problem> {
    let (server, repo, data) = (reader.server, reader.repo, reader.data);
    if let Some(table) = split.lance {
        let (rows, _) = scan(reader, Some(table), Scan::Schema).await?;
        // Bound one decoded batch separately from total table size. The
        // reader resolves Lance deletion vectors before slicing live rows.
        let window = MAX_ROWS.min((4 << 20) / (spec.dimension as usize * 4 + 64));
        if rows == 0
            || rows > (MAX_PARTS * MAX_ROWS) as u64
            || rows > (window * dataset_jobs::MAX_SHARDS as usize) as u64
        {
            return Err(Problem::Budget);
        }
        return Ok((0..rows as usize)
            .step_by(window)
            .map(|start| Source::Table(table, start as u64, window.min(rows as usize - start)))
            .collect());
    }
    // The current sharded schema admits scalar fields only.
    if split.inventory.is_some() {
        return Err(Problem::Capability);
    }
    if split.format == Some(index::Format::Parquet) {
        if split.files.len() > MAX_PARTS {
            return Err(Problem::Budget);
        }
        return Ok(split
            .files
            .iter()
            .map(|path| Source::Parquet(path))
            .collect());
    }
    let key = index::Key::new(repo, data.snapshot.commit_oid(), split);
    match index::observe(server, repo, &key).await? {
        Some(Status::Complete(Receipt::Ready {
            parquet: Some(artifact),
            ..
        })) => Ok(vec![Source::Converted(artifact.artifact, key)]),
        _ => Err(Error::Input("Prepare the source split before indexing its vectors").into()),
    }
}

impl Source<'_> {
    async fn identity(
        &self,
        reader: &sharded::Reader<'_>,
        spec: &SearchSpec,
    ) -> Result<blake3::Hash, Problem> {
        let mut hash =
            blake3::Hasher::new_derive_key("Crab IVF search partition v4 hybrid Lance 11 file 2.0");
        hash.update(&serde_json::to_vec(&(index::scope(reader.repo), spec)).map_err(Error::from)?);
        let (path, kind) = match self {
            Self::Converted(artifact, _) => {
                hash.update(&artifact.digest);
                return Ok(hash.finalize());
            }
            Self::Parquet(path) => (*path, EntryKind::Blob),
            Self::Table(table, start, len) => {
                hash.update(&serde_json::to_vec(&(table, start, len)).map_err(Error::from)?);
                (&*table.path, EntryKind::Tree)
            }
        };
        let entry = reader
            .data
            .snapshot
            .entry(&dataset_path(path)?, &reader.data.operation)
            .await?
            .filter(|e| e.kind == kind)
            .ok_or(Error::Input("Missing dataset search input"))?;
        hash.update(entry.oid.as_bytes());
        Ok(hash.finalize())
    }

    async fn batch(
        &self,
        reader: &sharded::Reader<'_>,
        spec: &SearchSpec,
    ) -> Result<RecordBatch, Problem> {
        let names: Vec<_> = std::iter::once(&spec.field).chain(&spec.columns).collect();
        let (rows, body) = match self {
            Self::Table(table, start, len) => {
                let (_, schema) = scan(reader, Some(table), Scan::Schema).await?;
                let schema = lance::decode(&schema, 0)?.schema();
                let ids = names
                    .iter()
                    .map(|name| {
                        schema
                            .index_of(name)
                            .map(|i| i + 1)
                            .map_err(|_| Error::Input("Unknown search column"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let (_, body) =
                    scan(reader, Some(table), Scan::Segment(*start, *len, &ids)).await?;
                (*len as u64, body)
            }
            source => {
                let bytes = match source {
                    Self::Parquet(path) => {
                        let mut file = sharded::Source::open(reader.data, path).await?;
                        if file.size > MAX_FILE {
                            return Err(Problem::Budget);
                        }
                        file.read(reader, 0..file.size).await?
                    }
                    Self::Converted(file, key) => {
                        if file.bytes > MAX_FILE {
                            return Err(Problem::Budget);
                        }
                        let path = reader.repo.layout.repo_path(&file.path(key));
                        let bytes = reader
                            .repo
                            .store
                            .get_immutable_bounded(&path, file.bytes)
                            .await
                            .map_err(Error::from)?;
                        if bytes.len() as u64 != file.bytes
                            || blake3::hash(&bytes).as_bytes() != &file.digest
                        {
                            return Err(Error::Invalid.into());
                        }
                        bytes
                    }
                    Self::Table(..) => return Err(Error::Invalid.into()),
                };
                let fields = serde_json::to_vec(&names).map_err(Error::from)?;
                scan(reader, None, Scan::Parquet(&fields, &bytes)).await?
            }
        };
        let batch = lance::decode(&body, MAX_ROWS)?;
        if batch.num_rows() as u64 != rows || rows == 0 {
            return Err(Error::Invalid.into());
        }
        Ok(batch)
    }
}

pub(super) struct Group {
    pub center: Vec<f32>,
    pub rows: Vec<u16>,
    pub tuples: Option<Vec<Value>>,
    pub body: Vec<u8>,
    pub batch: RecordBatch,
}

pub(super) fn canonical(batch: RecordBatch, spec: &SearchSpec) -> Result<Vec<Group>, Error> {
    let invalid = Error::Input(
        "Expected a complete fixed-size float32 vector column of the specified dimension",
    );
    let array = batch.column_by_name(&spec.field).ok_or(Error::Invalid)?;
    let list = array
        .as_any()
        .downcast_ref::<FixedSizeListArray>()
        .ok_or(invalid)?;
    if list.null_count() != 0 || list.value_length() != spec.dimension as i32 {
        return Err(Error::Input("Missing vector or incorrect dimension"));
    }
    let floats = list
        .values()
        .as_any()
        .downcast_ref::<Float32Array>()
        .ok_or(Error::Input("Search vectors require float32 elements"))?;
    if floats.null_count() > 0
        || floats
            .values()
            .chunks_exact(spec.dimension as usize)
            .any(|v| !valid_vector(spec, v))
    {
        return Err(Error::Input(
            "Null, non-finite or incompatible search vector",
        ));
    }
    // Arrow producers use different element names and nullability for the same fixed list.
    let vectors = FixedSizeListArray::try_new(
        Arc::new(Field::new("item", DataType::Float32, true)),
        list.value_length(),
        list.values().clone(),
        None,
    )?;
    let mut fields = vec![(spec.field.as_str(), Arc::new(vectors) as ArrayRef)];
    for name in &spec.columns {
        let field = batch
            .column_by_name(name)
            .ok_or(Error::Input("Unknown display column"))?;
        if !matches!(
            field.data_type(),
            DataType::Utf8
                | DataType::Boolean
                | DataType::Int32
                | DataType::Int64
                | DataType::UInt32
                | DataType::Float32
                | DataType::Float64
        ) {
            return Err(Error::Input("Search display columns must be scalar"));
        }
        fields.push((name, field.clone()));
    }
    let batch = RecordBatch::try_from_iter(fields)?;
    let mut groups = std::collections::BTreeMap::<u32, Vec<u16>>::new();
    for (i, center) in ivf::train(floats.values(), spec).into_iter().enumerate() {
        groups.entry(center).or_default().push(i as u16);
    }
    let dimension = spec.dimension as usize;
    let mut blocks = Vec::new();
    for (label, rows) in groups {
        let start = label as usize * dimension;
        let center = floats.values()[start..start + dimension].to_vec();
        let indices = arrow_array::UInt16Array::from(rows.clone());
        let group = arrow_select::take::take_record_batch(&batch, &indices)?;
        let tuples = if rows.len() <= 8 && !spec.columns.is_empty() {
            let bytes = project(&group, spec)?;
            if bytes.len() <= 1024 {
                Some(serde_json::from_slice(&bytes)?)
            } else {
                None
            }
        } else {
            None
        };
        let mut body = Vec::new();
        let mut writer = StreamWriter::try_new(&mut body, &group.schema())?;
        writer.write(&group)?;
        writer.finish()?;
        drop(writer);
        blocks.push(Group {
            center,
            rows,
            tuples,
            body,
            batch: group,
        });
    }
    Ok(blocks)
}

// Large indexes checkpoint metadata independently of payload bytes. An owner
// handoff or a shifted ordinal must never reread every unchanged vector file.
async fn restore(
    reader: &sharded::Reader<'_>,
    file: Artifact,
    spec: &SearchSpec,
    paged: bool,
) -> Result<ivf::Partition, Problem> {
    if paged {
        let part: ivf::Partition = reader
            .server
            .dataset_indexes
            .sharded
            .json(reader.repo, &file, MAX_ROOT)
            .await?;
        part.validate(spec)?;
        return Ok(part);
    }
    let body = reader
        .server
        .dataset_indexes
        .sharded
        .read(reader.repo, &file, MAX_FILE)
        .await?;
    let spec = spec.clone();
    tokio::task::spawn_blocking(move || ivf::restore(&body, file, &spec))
        .await
        .map_err(Error::from)?
}

async fn partition(
    reader: &sharded::Reader<'_>,
    source: &Source<'_>,
    spec: &SearchSpec,
    paged: bool,
) -> Result<(ivf::Partition, Artifact), Problem> {
    let cache = &reader.server.dataset_indexes.sharded;
    let identity = source.identity(reader, spec).await?;
    let identity = if paged {
        blake3::Hash::from_bytes(blake3::derive_key(
            "Crab IVF external routing page v1",
            identity.as_bytes(),
        ))
    } else {
        identity
    };
    if let Some(file) = store::lookup(cache, reader.repo, identity).await? {
        return Ok((restore(reader, file.clone(), spec, paged).await?, file));
    }
    let batch = source.batch(reader, spec).await?;
    let spec = spec.clone();
    let build_spec = spec.clone();
    let groups = tokio::task::spawn_blocking(move || canonical(batch, &build_spec))
        .await
        .map_err(Error::from)??;
    let mut packed = Vec::new();
    let mut lists = Vec::new();
    for Group {
        center,
        rows,
        tuples,
        body,
        batch,
    } in groups
    {
        let (count, bytes) = scan(reader, None, Scan::Seal(&body)).await?;
        if rows.len() as u64 != count || bytes.is_empty() {
            return Err(Error::Invalid.into());
        }
        if packed.len() + bytes.len() > MAX_FILE as usize {
            return Err(Problem::Budget);
        }
        let block = Artifact {
            bytes: bytes.len() as u64,
            digest: *blake3::hash(&bytes).as_bytes(),
        };
        packed.extend_from_slice(&bytes);
        let search = spec.clone();
        let (data, fields) = tokio::task::spawn_blocking(move || {
            let fields = hybrid::Fields::build(&batch, &search, &mut packed)?;
            Ok::<_, Error>((packed, fields))
        })
        .await
        .map_err(Error::from)??;
        packed = data;
        lists.push(ivf::Posting {
            fields,
            center,
            rows,
            block,
            tuples,
        });
    }
    ivf::finish(&mut packed, &lists)?;
    let file = store::publish(cache, reader.repo, Bytes::from(packed), MAX_FILE).await?;
    let part = ivf::Partition {
        start: None,
        file,
        lists,
    };
    let checkpoint = if paged {
        store::publish_json(cache, reader.repo, &part, MAX_ROOT).await?
    } else {
        part.file.clone()
    };
    store::record(cache, reader.repo, identity, &checkpoint).await?;
    Ok((part, checkpoint))
}

async fn check_writer(reader: &sharded::Reader<'_>) -> Result<(), Problem> {
    let current = app::membership(reader.server, reader.principal, reader.repo).await?;
    if !current.principal.can_write(reader.repo.id) {
        return Err(app::Error::Forbidden.into());
    }
    Ok(())
}

async fn grouped(
    reader: &sharded::Reader<'_>,
    sources: &[Source<'_>],
    spec: &SearchSpec,
    lease: &PreparationLease<'_>,
) -> Result<Update, Problem> {
    let cache = &reader.server.dataset_indexes.sharded;
    let fresh = Progress::new(sources.len() as u32).map_err(app::Error::Cell)?;
    let mut progress = lease.progress().unwrap_or(fresh);
    if progress.total_shards != fresh.total_shards || progress.shards > progress.total_shards {
        return Err(Error::Invalid.into());
    }
    // Resume at the first uncommitted window. Replaying all earlier directory
    // pages at every lease renewal makes preparation quadratic in table size.
    for group in
        sources[progress.shards as usize..].chunks(dataset_jobs::CHECKPOINT_SHARDS as usize)
    {
        let mut leaves = Vec::new();
        let mut start = progress.rows as usize;
        for source in group {
            let (part, file) = partition(reader, source, spec, true).await?;
            let leaf = directory::Segment::seal(reader, spec, part, start, Some(file)).await?;
            start += leaf.rows;
            leaves.push(leaf);
        }
        let artifact = store::publish_json(cache, reader.repo, &leaves, MAX_ROOT).await?;
        let page = CheckpointPage {
            artifact,
            shards: group.len() as u32,
            end: start as u64,
        };
        lease.checkpoint(progress, page.clone()).await?;
        progress.append(&page).map_err(app::Error::Cell)?;
        if lease.should_yield(progress) {
            return Ok(Update::Yield(progress));
        }
    }
    let mut replay = fresh;
    let mut groups = Vec::new();
    while replay.pages < progress.pages {
        let saved = lease.checkpoints(replay.pages).await?;
        if saved.is_empty() {
            return Err(Error::Invalid.into());
        }
        let mut opened = stream::iter(saved)
            .map(|page| async move {
                let bytes = cache.read(reader.repo, &page.artifact, MAX_ROOT).await?;
                let count = page.shards as usize;
                let file = page.artifact.clone();
                let spec = spec.clone();
                let segment = tokio::task::spawn_blocking(move || {
                    let children: Vec<directory::Segment> = serde_json::from_slice(&bytes)?;
                    if children.len() != count {
                        return Err(Error::Invalid);
                    }
                    directory::Segment::group(file, &children, &spec)
                })
                .await
                .map_err(Error::from)??;
                Ok::<_, Problem>((page, segment))
            })
            .buffered(4);
        while let Some(entry) = opened.next().await {
            let (page, segment) = entry?;
            if segment.start != replay.rows as usize
                || segment.start + segment.rows != page.end as usize
            {
                return Err(Error::Invalid.into());
            }
            replay.append(&page).map_err(app::Error::Cell)?;
            groups.push(segment);
        }
    }
    if replay != progress {
        return Err(Error::Invalid.into());
    }
    publish(reader, spec, progress, groups).await
}

async fn publish(
    reader: &sharded::Reader<'_>,
    spec: &SearchSpec,
    progress: Progress,
    pages: Vec<directory::Segment>,
) -> Result<Update, Problem> {
    let pages = directory::Root::new(spec, pages);
    pages.validate(spec, progress.rows)?;
    let root = store::publish_json(
        &reader.server.dataset_indexes.sharded,
        reader.repo,
        &pages,
        MAX_DIRECTORY,
    )
    .await?;
    check_writer(reader).await?;
    Ok(Update::PublishSearch { progress, root })
}

pub(in crate::api::datasets) async fn build(
    server: &Server,
    repo: &Repository,
    data: &Dataset,
    split: &SplitView<'_>,
    spec: &SearchSpec,
    lease: &PreparationLease<'_>,
    cancel: &CancellationToken,
) -> Result<Update, Problem> {
    let writer = lease.claim.writer.as_ref().ok_or(Error::Invalid)?;
    let principal = if writer.local && server.auth.is_none() {
        Principal::local().scoped_to_repository(Some(repo.id))
    } else {
        Principal::table_maintenance(repo.id, writer.actor.clone())
    };
    let projection = ProjectionReuse::for_preparation();
    let reader = sharded::Reader::new(server, &principal, repo, data, cancel, &projection, None);
    check_writer(&reader).await?;
    let sources = sources(&reader, spec, split).await?;
    if sources.len() > MAX_PARTS || sources.len() * spec.dimension as usize > 128_000 {
        return grouped(&reader, &sources, spec, lease).await;
    }
    let mut progress = Progress::new(sources.len() as u32).map_err(app::Error::Cell)?;
    let paged = sources.len() > 4;
    let mut pages = Vec::new();
    if let Some(previous) = lease.progress() {
        while progress.pages < previous.pages {
            let saved = lease.checkpoints(progress.pages).await?;
            if saved.is_empty() {
                return Err(Error::Invalid.into());
            }
            for page in saved {
                let part = restore(&reader, page.artifact.clone(), spec, paged).await?;
                if page.end != progress.rows + part.rows() as u64 {
                    return Err(Error::Invalid.into());
                }
                let start = progress.rows as usize;
                progress.append(&page).map_err(app::Error::Cell)?;
                pages.push(
                    directory::Segment::seal(
                        &reader,
                        spec,
                        part,
                        start,
                        paged.then_some(page.artifact),
                    )
                    .await?,
                );
            }
        }
        if previous != progress {
            return Err(Error::Invalid.into());
        }
    }
    for source in &sources[progress.shards as usize..] {
        let (part, artifact) = partition(&reader, source, spec, paged).await?;
        let end = progress.rows + part.rows() as u64;
        let start = progress.rows as usize;
        let page = CheckpointPage {
            artifact,
            shards: 1,
            end,
        };
        lease.checkpoint(progress, page.clone()).await?;
        progress.append(&page).map_err(app::Error::Cell)?;
        pages.push(
            directory::Segment::seal(&reader, spec, part, start, paged.then_some(page.artifact))
                .await?,
        );
        if lease.should_yield(progress) {
            return Ok(Update::Yield(progress));
        }
    }
    publish(&reader, spec, progress, pages).await
}
