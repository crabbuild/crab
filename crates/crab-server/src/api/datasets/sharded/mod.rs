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
    let mut rows = progress.rows;
    let mut page = Vec::<Shard>::new();
    let mut page_bytes = 2;
    // Retain only compact summaries, never all footers. Multiple paths can
    // reference the same verified object without repeating origin lookups.
    let mut summaries = std::collections::HashMap::new();
    for path in paths.into_iter().skip(progress.shards as usize) {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        let mut source = source::Source::resolve(data, &path).await?;
        // The Git blob identity anchors reuse independently of the path
        // or split revision that contains the ordinary blob or native pointer.
        let mut hash = schema_hash.clone();
        hash.update(source.metadata.oid.as_bytes());
        let identity = hash.finalize();
        let key = (identity, source.size);
        let (artifact, count, bounds, part) = if let Some(summary) = summaries.get(&key).cloned() {
            summary
        } else {
            let (artifact, verified) = match store::lookup(cache, repo, identity).await? {
                Some(artifact) => {
                    let verified = cache.json(repo, &artifact, SHARD_BYTES).await?;
                    (artifact, verified)
                }
                None => {
                    // Reuse the job's catalog while releasing projection capacity
                    // between shards. Background work leaves the page cache alone.
                    let reader = source::Reader::new(
                        server,
                        &internal,
                        repo,
                        data,
                        cancel,
                        &projection,
                        None,
                    );
                    prepare(cache, &reader, &mut source, &schema, eq, identity, cancel).await?
                }
            };
            let count = verified.validate(identity, source.size)?;
            let summary = (artifact, count, bounds(&verified.groups), verified.stats);
            if summaries.len() >= 256 {
                summaries.clear();
            }
            summaries.insert(key, summary.clone());
            summary
        };
        let end = rows.checked_add(count).ok_or(Error::Invalid)?;
        let entry = Shard {
            stats: part,
            path,
            start: rows,
            end,
            bounds,
            artifact,
        };
        let entry_bytes = serde_json::to_vec(&entry).map_err(Error::from)?.len() + 1;
        if !page.is_empty() && page_bytes + entry_bytes > PAGE_BYTES as usize {
            pages.push(seal_page(cache, repo, lease, &page, &mut progress).await?);
            if lease.should_yield(progress) {
                return Ok(Update::Yield(progress));
            }
            page.clear();
            page_bytes = 2;
        }
        accumulate(&mut stats, &entry)?;
        page.push(entry);
        page_bytes += entry_bytes;
        rows = end;
        if page.len() == dataset_jobs::CHECKPOINT_SHARDS as usize {
            pages.push(seal_page(cache, repo, lease, &page, &mut progress).await?);
            if lease.should_yield(progress) {
                return Ok(Update::Yield(progress));
            }
            page.clear();
            page_bytes = 2;
        }
    }
    if !page.is_empty() {
        pages.push(seal_page(cache, repo, lease, &page, &mut progress).await?);
    }
    let equality = schema.equality;
    let root = Root {
        stats,
        schema,
        pages,
        rows,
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
            let shards: Vec<Shard> = cache.json(repo, &checkpoint.artifact, PAGE_BYTES).await?;
            let expected_paths = &paths[progress.shards as usize..next.shards as usize];
            if shards.len() != expected_paths.len() {
                return Err(Error::Invalid.into());
            }
            let mut end = progress.rows;
            for (shard, path) in shards.iter().zip(expected_paths) {
                if shard.path != *path || shard.start != end || shard.end <= end {
                    return Err(Error::Invalid.into());
                }
                accumulate(stats, shard)?;
                end = shard.end;
            }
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

async fn seal_page(
    cache: &Cache,
    repo: &Repository,
    lease: &PreparationLease<'_>,
    shards: &[Shard],
    progress: &mut Progress,
) -> Result<Page, Problem> {
    let checkpoint = CheckpointPage {
        artifact: store::publish_json(cache, repo, shards, PAGE_BYTES).await?,
        shards: shards.len() as u32,
        end: shards.last().ok_or(Error::Invalid)?.end,
    };
    let mut next = *progress;
    next.append(&checkpoint).map_err(app::Error::Cell)?;
    // A sealed body alone cannot advance the cursor after a worker loses its lease.
    lease.checkpoint(*progress, checkpoint.clone()).await?;
    let page = Page::from_checkpoint(checkpoint, shards, progress.rows);
    *progress = next;
    Ok(page)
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
