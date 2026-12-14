use bytes::Bytes;

use super::index::{Error, PreparationLease, Stats};
use super::*;
use crate::api::artifact_content::ProjectionReuse;
use crate::cells::repository::dataset_jobs::{self, CheckpointPage, Progress, Update};

mod inventory;
mod page;
mod parquet;
mod source;
pub(super) mod store;

use inventory::Schema;
use parquet::{Bounds, Summary};

pub(super) use inventory::{Declaration, MAX_SHARDS_PER_PAGE};
pub(super) use page::{Query, read};
pub(super) use source::Reader;
pub(super) use store::Cache as MetadataCache;
use store::Cache;

const ROOT_BYTES: u64 = 512 * 1024;
const PAGE_BYTES: u64 = inventory::MAX_PAGE_BYTES;
const SHARD_BYTES: u64 = 512 * 1024;
const MAX_PATH_BYTES: usize = 16 * 1024 * 1024;
const MAX_INDEX_COLUMN_BYTES: u64 = 32 * 1024 * 1024;

pub(super) async fn inventory_page(
    data: &Dataset,
    declaration: &Declaration,
    page: usize,
) -> Result<(Vec<String>, bool), Problem> {
    let (schema, pages) = declaration.resolve(data).await?;
    let path = pages
        .get(page)
        .ok_or_else(|| input("Invalid dataset inventory page"))?;
    let shards = inventory::read_page(data, path, &schema).await?;
    Ok((
        shards.into_iter().map(|shard| shard.path).collect(),
        page + 1 < pages.len(),
    ))
}

#[derive(Deserialize, Serialize)]
struct Root {
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<Stats>,
    schema: Schema,
    pages: Vec<Page>,
    rows: u64,
}

#[derive(Deserialize, Serialize)]
struct Page {
    start: u64,
    end: u64,
    bounds: Option<Bounds>,
    artifact: Artifact,
}

#[derive(Deserialize, Serialize)]
struct ShardPage {
    inputs: [u8; 32],
    shards: Vec<Shard>,
}

#[derive(Deserialize, Serialize)]
struct Shard {
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<Stats>,
    path: String,
    start: u64,
    end: u64,
    bounds: Option<Bounds>,
    artifact: Artifact,
}

#[derive(Deserialize, Serialize)]
struct VerifiedShard {
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<Stats>,
    identity: [u8; 32],
    size: u64,
    footer: Artifact,
    groups: Vec<Summary>,
}

#[derive(Serialize)]
pub(super) struct Column {
    id: u32,
    name: String,
}

pub(super) async fn columns(
    cache: &Cache,
    repo: &Repository,
    root: &Artifact,
) -> Result<Vec<Column>, Error> {
    let root: Root = cache.json(repo, root, ROOT_BYTES).await?;
    Ok(root
        .schema
        .fields
        .into_iter()
        .map(|field| Column {
            id: field.id,
            name: field.name,
        })
        .collect())
}

pub(super) async fn summary(
    cache: &Cache,
    repo: &Repository,
    artifact: &Artifact,
    rows: u64,
) -> Result<Stats, Error> {
    let root: Root = cache.json(repo, artifact, ROOT_BYTES).await?;
    if root.rows != rows || root.stats.as_ref().is_some_and(|s| s.rows != rows) {
        return Err(Error::Invalid);
    }
    Ok(root.stats.unwrap_or_else(|| Stats::count_only(rows)))
}

// Never present partial frequencies when an indexed shard lacks a summary.
fn accumulate(stats: &mut Option<Stats>, shard: &Shard) -> Result<(), Error> {
    if let (Some(total), Some(part)) = (stats.as_mut(), &shard.stats) {
        if part.rows != shard.end - shard.start {
            return Err(Error::Invalid);
        }
        total.merge(part.clone())?;
    } else {
        *stats = None;
    }
    Ok(())
}

fn bounds(groups: &[Summary]) -> Option<Bounds> {
    groups
        .iter()
        .filter_map(|group| group.bounds)
        .reduce(Bounds::merge)
}

fn shard_identity(schema: &Schema) -> Result<blake3::Hasher, Error> {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.dataset.parquet-shard.v1\0");
    hash.update(&serde_json::to_vec(schema)?);
    Ok(hash)
}

pub(super) async fn build(
    server: &Server,
    repo: &Repository,
    data: &Dataset,
    declaration: &Declaration,
    lease: &PreparationLease<'_>,
    cancel: &CancellationToken,
) -> Result<Update, Problem> {
    let internal = Principal::local().scoped_to_repository(Some(repo.id));
    let cache = &server.dataset_indexes.sharded;
    let projection = ProjectionReuse::for_preparation();
    let (schema, input_pages) = declaration.resolve(data).await?;
    let paths = inventory::shard_paths(data, &schema, &input_pages).await?;
    let mut progress = Progress::new(paths.len() as u32).map_err(app::Error::Cell)?;
    let mut stats = schema.equality.map(|_| Stats::default());
    let mut pages = restore_pages(cache, repo, lease, &paths, &mut progress, &mut stats).await?;
    let schema_hash = shard_identity(&schema)?;
    let eq = schema
        .equality
        .and_then(|id| schema.fields.iter().position(|field| field.id == id));
    let mut summaries = std::collections::HashMap::new();
    while progress.shards < progress.total_shards {
        let remaining = &paths[progress.shards as usize..];
        let mut inputs = blake3::Hasher::new_derive_key("Crab dataset shard page v1");
        inputs.update(&progress.rows.to_le_bytes());
        let mut keys = Vec::new();
        let mut pending = Vec::new();
        let mut seen = HashSet::new();
        // Reserve space for each bounded histogram and artifact in addition to
        // the escaped path. A page boundary must be knowable before any GET.
        let mut bytes = 256;
        for path in remaining
            .iter()
            .take(dataset_jobs::CHECKPOINT_SHARDS as usize)
        {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled.into());
            }
            bytes += serde_json::to_vec(path).map_err(Error::from)?.len() + 10 * 1024;
            if bytes > PAGE_BYTES as usize {
                break;
            }
            let source = source::Source::resolve(data, path).await?;
            let mut hash = schema_hash.clone();
            hash.update(source.metadata.oid.as_bytes());
            let key = (hash.finalize(), source.size);
            inputs.update(&(path.len() as u64).to_le_bytes());
            inputs.update(path.as_bytes());
            inputs.update(key.0.as_bytes());
            inputs.update(&key.1.to_le_bytes());
            keys.push(key);
            if seen.insert(key) && !summaries.contains_key(&key) {
                pending.push((key, source));
            }
        }
        let paths = &remaining[..keys.len()];
        let identity = inputs.finalize();
        // A singleton can use its existing shard record without another lookup.
        let hit = if keys.len() > 1 {
            store::lookup(cache, repo, identity).await?
        } else {
            None
        };
        let (artifact, shards) = if let Some(artifact) = hit {
            let page: ShardPage = cache.json(repo, &artifact, PAGE_BYTES).await?;
            if page.inputs != *identity.as_bytes() {
                return Err(Error::Invalid.into());
            }
            (artifact, page.shards)
        } else {
            // Two independent shard workers share one fenced lease. Neither
            // advances progress. Dropping this stream cancels unfinished I/O.
            let jobs = stream::iter(pending)
                .map(|(key, mut source)| {
                    let reader = source::Reader::new(
                        server,
                        &internal,
                        repo,
                        data,
                        cancel,
                        &projection,
                        None,
                    );
                    let schema = &schema;
                    async move {
                        let (artifact, verified) = match store::lookup(cache, repo, key.0).await? {
                            Some(artifact) => {
                                let verified = cache.json(repo, &artifact, SHARD_BYTES).await?;
                                (artifact, verified)
                            }
                            None => {
                                prepare(cache, &reader, &mut source, schema, eq, key.0, cancel)
                                    .await?
                            }
                        };
                        let count = verified.validate(key.0, key.1)?;
                        Ok::<_, Problem>((
                            key,
                            (artifact, count, bounds(&verified.groups), verified.stats),
                        ))
                    }
                })
                .buffered(2);
            tokio::pin!(jobs);
            while let Some(result) = jobs.next().await {
                let (key, summary) = result?;
                summaries.insert(key, summary);
            }
            let mut start = progress.rows;
            let mut shards = Vec::with_capacity(keys.len());
            for (path, key) in paths.iter().zip(keys) {
                let (artifact, count, bounds, stats) =
                    summaries.get(&key).cloned().ok_or(Error::Invalid)?;
                let end = start.checked_add(count).ok_or(Error::Invalid)?;
                shards.push(Shard {
                    stats,
                    path: path.clone(),
                    start,
                    end,
                    bounds,
                    artifact,
                });
                start = end;
            }
            if summaries.len() >= 256 {
                summaries.clear();
            }
            let page = ShardPage {
                inputs: *identity.as_bytes(),
                shards,
            };
            let artifact = store::publish_json(cache, repo, &page, PAGE_BYTES).await?;
            if paths.len() > 1 {
                store::record(cache, repo, identity, &artifact).await?;
            }
            (artifact, page.shards)
        };
        let end = validate_page(&shards, paths, progress.rows, &mut stats)?;
        let checkpoint = CheckpointPage {
            artifact,
            shards: shards.len() as u32,
            end,
        };
        let mut next = progress;
        next.append(&checkpoint).map_err(app::Error::Cell)?;
        // Only the lease owner may commit the ordered, fully verified page.
        lease.checkpoint(progress, checkpoint.clone()).await?;
        pages.push(Page::from_checkpoint(checkpoint, &shards, progress.rows));
        progress = next;
        if lease.should_yield(progress) {
            return Ok(Update::Yield(progress));
        }
    }
    let equality = schema.equality;
    let root = Root {
        stats,
        schema,
        pages,
        rows: progress.rows,
    };
    let root = store::publish_json(cache, repo, &root, ROOT_BYTES).await?;
    Ok(Update::PublishSharded {
        progress,
        root,
        equality,
    })
}

async fn restore_pages(
    cache: &Cache,
    repo: &Repository,
    lease: &PreparationLease<'_>,
    paths: &[String],
    progress: &mut Progress,
    stats: &mut Option<Stats>,
) -> Result<Vec<Page>, Problem> {
    let Some(expected) = lease.progress() else {
        return Ok(Vec::new());
    };
    if expected.total_shards != progress.total_shards
        || expected.pages > dataset_jobs::MAX_CHECKPOINTS
    {
        return Err(Error::Invalid.into());
    }
    let mut pages = Vec::with_capacity(expected.pages as usize);
    while progress.pages < expected.pages {
        let batch = lease.checkpoints(progress.pages).await?;
        if batch.is_empty() {
            return Err(Error::Invalid.into());
        }
        for checkpoint in batch {
            let mut next = *progress;
            next.append(&checkpoint).map_err(app::Error::Cell)?;
            let page: ShardPage = cache.json(repo, &checkpoint.artifact, PAGE_BYTES).await?;
            let shards = page.shards;
            let expected_paths = &paths[progress.shards as usize..next.shards as usize];
            let end = validate_page(&shards, expected_paths, progress.rows, stats)?;
            if end != checkpoint.end {
                return Err(Error::Invalid.into());
            }
            pages.push(Page::from_checkpoint(checkpoint, &shards, progress.rows));
            *progress = next;
        }
    }
    // Replay the ordered page commitment before opening any unfinished source.
    if *progress != expected {
        return Err(Error::Invalid.into());
    }
    Ok(pages)
}

fn validate_page(
    shards: &[Shard],
    paths: &[String],
    mut end: u64,
    stats: &mut Option<Stats>,
) -> Result<u64, Error> {
    if shards.is_empty() || shards.len() != paths.len() {
        return Err(Error::Invalid);
    }
    for (shard, path) in shards.iter().zip(paths) {
        if shard.path != *path || shard.start != end || shard.end <= end {
            return Err(Error::Invalid);
        }
        accumulate(stats, shard)?;
        end = shard.end;
    }
    Ok(end)
}

impl Page {
    fn from_checkpoint(checkpoint: CheckpointPage, shards: &[Shard], start: u64) -> Self {
        Self {
            start,
            end: checkpoint.end,
            bounds: shards
                .iter()
                .filter_map(|shard| shard.bounds)
                .reduce(Bounds::merge),
            artifact: checkpoint.artifact,
        }
    }
}

impl VerifiedShard {
    fn validate(&self, identity: blake3::Hash, size: u64) -> Result<u64, Error> {
        if self.identity != *identity.as_bytes() || self.size != size {
            return Err(Error::Invalid);
        }
        let mut end = 0u64;
        for group in &self.groups {
            if group.end <= end {
                return Err(Error::Invalid);
            }
            end = group.end;
        }
        if end == 0 {
            return Err(Error::Invalid);
        }
        Ok(end)
    }
}

async fn prepare(
    cache: &Cache,
    reader: &source::Reader<'_>,
    source: &mut source::Source,
    schema: &Schema,
    equality: Option<usize>,
    identity: blake3::Hash,
    cancel: &CancellationToken,
) -> Result<(Artifact, VerifiedShard), Problem> {
    let bytes = parquet::Footer::fetch(reader, source).await?;
    let footer = parquet::Footer::parse(&bytes, source.size, schema)?;
    let mut groups = Vec::with_capacity(footer.groups().len());
    let mut end = 0u64;
    let mut stats = Stats::default();
    for (index, group) in footer.groups().iter().enumerate() {
        let bounds = if let Some(field) = equality {
            let mut bytes_left = MAX_INDEX_COLUMN_BYTES;
            let loaded = footer
                .read(reader, source, index, &[field], &mut bytes_left)
                .await?;
            let cancel_decode = cancel.clone();
            let name = schema.fields[field].name.clone();
            let (range, summary) =
                tokio::task::spawn_blocking(move || loaded.summarize(name, &cancel_decode))
                    .await
                    .map_err(Error::from)??;
            stats.merge(summary)?;
            range
        } else {
            None
        };
        end = end
            .checked_add(group.num_rows() as u64)
            .ok_or(Error::Invalid)?;
        groups.push(Summary { end, bounds });
    }
    let footer = store::publish(cache, reader.repo, bytes, parquet::MAX_FOOTER).await?;
    let verified = VerifiedShard {
        stats: equality.map(|_| stats),
        identity: *identity.as_bytes(),
        size: source.size,
        footer,
        groups,
    };
    let artifact = store::publish_json(cache, reader.repo, &verified, SHARD_BYTES).await?;
    store::record(cache, reader.repo, identity, &artifact).await?;
    Ok((artifact, verified))
}
