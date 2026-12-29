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
    Table(&'a lance::Declaration),
    Parquet(&'a str),
    Converted(Artifact, index::Key),
}

async fn sources<'a>(
    server: &Server,
    repo: &Repository,
    data: &Dataset,
    split: &SplitView<'a>,
) -> Result<Vec<Source<'a>>, Problem> {
    if let Some(table) = split.lance {
        return Ok(vec![Source::Table(table)]);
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
            blake3::Hasher::new_derive_key("Crab exact search partition v1 Lance 11 file 2.0");
        hash.update(&serde_json::to_vec(&(index::scope(reader.repo), spec)).map_err(Error::from)?);
        let (path, kind) = match self {
            Self::Converted(artifact, _) => {
                hash.update(&artifact.digest);
                return Ok(hash.finalize());
            }
            Self::Parquet(path) => (*path, EntryKind::Blob),
            Self::Table(table) => {
                hash.update(&serde_json::to_vec(table).map_err(Error::from)?);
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
            Self::Table(table) => {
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
                scan(reader, Some(table), Scan::Profile(&ids)).await?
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
                    Self::Table(_) => return Err(Error::Invalid.into()),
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

fn canonical(batch: RecordBatch, spec: &SearchSpec) -> Result<Vec<u8>, Error> {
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
    let mut body = Vec::new();
    {
        let mut writer = StreamWriter::try_new(&mut body, &batch.schema())?;
        writer.write(&batch)?;
        writer.finish()?;
    }
    Ok(body)
}

async fn partition(
    reader: &sharded::Reader<'_>,
    source: &Source<'_>,
    spec: &SearchSpec,
) -> Result<(Artifact, u64), Problem> {
    let cache = &reader.server.dataset_indexes.sharded;
    let identity = source.identity(reader, spec).await?;
    if let Some(file) = store::lookup(cache, reader.repo, identity).await? {
        let batch = load(reader, &file).await?;
        return Ok((file, batch.num_rows() as u64));
    }
    let batch = source.batch(reader, spec).await?;
    let rows = batch.num_rows() as u64;
    let spec = spec.clone();
    let body = tokio::task::spawn_blocking(move || canonical(batch, &spec))
        .await
        .map_err(Error::from)??;
    let (count, bytes) = scan(reader, None, Scan::Seal(&body)).await?;
    if rows != count {
        return Err(Error::Invalid.into());
    }
    let file = store::publish(cache, reader.repo, Bytes::from(bytes), MAX_FILE).await?;
    store::record(cache, reader.repo, identity, &file).await?;
    Ok((file, count))
}

async fn check_writer(reader: &sharded::Reader<'_>) -> Result<(), Problem> {
    let current = app::membership(reader.server, reader.principal, reader.repo).await?;
    if !current.principal.can_write(reader.repo.id) {
        return Err(app::Error::Forbidden.into());
    }
    Ok(())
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
    let sources = sources(server, repo, data, split).await?;
    let mut progress = Progress::new(sources.len() as u32).map_err(app::Error::Cell)?;
    let mut pages = Vec::new();
    if let Some(previous) = lease.progress() {
        for page in lease.checkpoints(0).await? {
            let batch = load(&reader, &page.artifact).await?;
            if page.end != progress.rows + batch.num_rows() as u64 {
                return Err(Error::Invalid.into());
            }
            progress.append(&page).map_err(app::Error::Cell)?;
            pages.push(page);
        }
        if previous != progress {
            return Err(Error::Invalid.into());
        }
    }
    let mut bytes: u64 = pages.iter().map(|p| p.artifact.bytes).sum();
    for source in &sources[progress.shards as usize..] {
        let (artifact, rows) = partition(&reader, source, spec).await?;
        bytes += artifact.bytes;
        let end = progress.rows + rows;
        if bytes > MAX_TOTAL || end > MAX_ROWS as u64 {
            return Err(Problem::Budget);
        }
        let page = CheckpointPage {
            artifact,
            shards: 1,
            end,
        };
        lease.checkpoint(progress, page.clone()).await?;
        progress.append(&page).map_err(app::Error::Cell)?;
        pages.push(page);
        if lease.should_yield(progress) {
            return Ok(Update::Yield(progress));
        }
    }
    let root = store::publish_json(&server.dataset_indexes.sharded, repo, &pages, MAX_ROOT).await?;
    check_writer(&reader).await?;
    Ok(Update::PublishSearch { progress, root })
}
