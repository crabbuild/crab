use std::{collections::BTreeMap, fs::File};

use arrow_array::RecordBatch;
use bytes::Bytes;
use parquet::arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder as Reader};
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use serde_json::Value;

use super::*;
use crate::api::datasets::sharded::store;
use dataset_jobs::{CheckpointPage, Progress, Update};

mod hints;
mod query;
use hints::Hints;

pub(in crate::api::datasets) use query::{SCAN_FILES, sql};
pub(super) use query::{page, window};

pub(super) const SMALL_BYTES: u64 = 16 << 20;
const BLOCK_ROWS: usize = 65_536;
const BLOCK_BYTES: u64 = 16 << 20;
const MAX_BLOCKS: usize = 4096;

const MAX_SOURCE_BYTES: u64 = 512 << 20;
const MAX_DECODED_BYTES: i64 = 2 << 30;

#[derive(Serialize, Deserialize)]
pub(super) struct Root {
    files: Vec<CheckpointPage>,
    pub(super) stats: Stats,
}

#[derive(Serialize, Deserialize)]
struct FileIndex {
    native: Option<NativeFile>,
    source: [u8; 32],
    blocks: Vec<Block>,
    stats: Stats,
}

#[derive(Serialize, Deserialize)]
struct Block {
    #[serde(default, skip_serializing_if = "Hints::empty")]
    hints: Hints,
    end: u64,
    data: Artifact,
    bounds: BTreeMap<String, (i64, i64)>,
}

pub(super) async fn load(
    server: &Server,
    repo: &Repository,
    root: &Artifact,
) -> Result<Root, Error> {
    server
        .dataset_indexes
        .sharded
        .json(repo, root, PROFILE_BYTES)
        .await
}

pub(super) fn needs_index(inputs: &[PathBuf]) -> Result<bool, Error> {
    let mut rows = 0i64;
    let mut cells = 0i64;
    for path in inputs {
        let reader = Reader::try_new(File::open(path)?)?;
        let count = reader.metadata().file_metadata().num_rows();
        rows = rows.saturating_add(count);
        cells = cells.saturating_add(count.saturating_mul(reader.schema().fields().len() as i64));
        if rows > 100_000
            || cells > 1_000_000
            || reader
                .metadata()
                .row_groups()
                .iter()
                .any(|g| g.total_byte_size() > 128 << 20)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Encoded {
    hints: Hints,
    body: Bytes,
    rows: u64,
    bounds: BTreeMap<String, (i64, i64)>,
}

fn encode(
    path: &FsPath,
    send: tokio::sync::mpsc::Sender<Encoded>,
    cancel: &CancellationToken,
) -> Result<Stats, Error> {
    let reader = Reader::try_new(File::open(path)?)?;
    let meta = reader.metadata();
    let expected = meta.file_metadata().num_rows();
    let mut names = HashSet::new();
    if expected <= 0
        || expected > (BLOCK_ROWS * MAX_BLOCKS) as i64
        || meta.num_row_groups() > MAX_BLOCKS
        || reader.schema().fields().len() > MAX_COLUMN_COUNT
        || reader
            .schema()
            .fields()
            .iter()
            .any(|f| f.name().is_empty() || f.name().len() > 256 || !names.insert(f.name()))
        || meta
            .row_groups()
            .iter()
            .try_fold(0i64, |size, g| {
                let n = g.total_byte_size();
                (0..=512 << 20)
                    .contains(&n)
                    .then_some(size.saturating_add(n))
            })
            .is_none_or(|size| size > MAX_DECODED_BYTES)
    {
        return Err(Error::Input(
            "Parquet file exceeds the columnar preparation limits or has invalid fields",
        ));
    }
    let mut stats = Stats {
        class_names: Features::arrow_class_names(reader.schema()),
        ..Stats::default()
    };
    for batch in reader.with_batch_size(BLOCK_ROWS).build()? {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let batch = batch?;
        if batch.get_array_memory_size() > 64 << 20 {
            return Err(Error::Input(
                "Parquet batch exceeds the decoded memory budget",
            ));
        }
        encode_batch(&batch, &mut stats, &send, cancel)?;
    }
    if stats.rows != expected as u64 {
        return Err(Error::Invalid);
    }
    Ok(stats)
}

fn encode_batch(
    batch: &RecordBatch,
    stats: &mut Stats,
    send: &tokio::sync::mpsc::Sender<Encoded>,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let properties = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let mut writer = ArrowWriter::try_new(Vec::new(), batch.schema(), Some(properties))?;
    writer.write(batch)?;
    let body = writer.into_inner()?;
    if body.len() as u64 > BLOCK_BYTES {
        if batch.num_rows() < 2 {
            return Err(Error::Input("Parquet row exceeds block size"));
        }
        let mid = batch.num_rows() / 2;
        drop(body);
        encode_batch(&batch.slice(0, mid), stats, send, cancel)?;
        return encode_batch(
            &batch.slice(mid, batch.num_rows() - mid),
            stats,
            send,
            cancel,
        );
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let bounds = stats.observe(batch)?;
    send.blocking_send(Encoded {
        hints: Hints::build(batch),
        body: Bytes::from(body),
        rows: batch.num_rows() as u64,
        bounds,
    })
    .map_err(|_| Error::Cancelled)
}

async fn normalize(
    server: &Server,
    repo: &Repository,
    staging: Arc<StagingDirectory>,
    source: PathBuf,
    identity: blake3::Hash,
    cancel: &CancellationToken,
) -> Result<(Artifact, FileIndex), Error> {
    let cache = &server.dataset_indexes.sharded;
    // Backpressure caps queued compressed bytes even if storage stalls.
    let (send, receive) = tokio::sync::mpsc::channel(2);
    let token = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _reservation = staging;
        let stats = encode(&source, send, &token)?;
        Ok::<_, Error>((stats, native_file(&source, &token)?))
    });
    let uploads = stream::unfold(receive, |mut rx| async move {
        rx.recv().await.map(|block| (block, rx))
    })
    .map(|encoded| async move {
        let data = store::publish(cache, repo, encoded.body, BLOCK_BYTES).await?;
        Ok::<_, Error>((encoded.rows, encoded.bounds, encoded.hints, data))
    })
    .buffered(3);
    tokio::pin!(uploads);
    let mut end = 0;
    let mut blocks = Vec::new();
    let mut remaining = 1usize << 20;
    while let Some((count, bounds, mut hints, data)) = uploads.try_next().await? {
        if blocks.len() >= MAX_BLOCKS {
            return Err(Error::Input("Too many blocks in a Parquet file"));
        }
        end += count;
        let bytes = serde_json::to_vec(&hints)?.len() + 10;
        if bytes > remaining {
            hints = Hints::default();
        } else {
            remaining -= bytes;
        }
        blocks.push(Block {
            end,
            data,
            bounds,
            hints,
        });
    }
    let (stats, native) = worker.await??;
    if stats.rows != end {
        return Err(Error::Invalid);
    }
    let file = FileIndex {
        native: Some(native),
        source: *identity.as_bytes(),
        blocks,
        stats,
    };
    let artifact = store::publish_json(cache, repo, &file, PROFILE_BYTES).await?;
    store::record(cache, repo, identity, &artifact).await?;
    Ok((artifact, file))
}

pub(super) async fn build(
    server: &Server,
    repo: &Repository,
    key: &Key,
    data: &Dataset,
    files: &[String],
    lease: &PreparationLease<'_>,
    cancel: &CancellationToken,
    staged: Option<Arc<StagingDirectory>>,
) -> Result<Update, Problem> {
    let cache = &server.dataset_indexes.sharded;
    let mut progress = Progress::new(files.len() as u32).map_err(app::Error::Cell)?;
    let mut native = Vec::with_capacity(files.len());
    let mut root = Root {
        files: Vec::new(),
        stats: Stats::default(),
    };
    // Reconstruct only the small per-file summaries from the durable checkpoint chain.
    if let Some(expected) = lease.progress() {
        if expected.total_shards != progress.total_shards || expected.pages > progress.total_shards
        {
            return Err(Error::Invalid.into());
        }
        while progress.pages < expected.pages {
            let pages = lease.checkpoints(progress.pages).await?;
            if pages.is_empty() {
                return Err(Error::Invalid.into());
            }
            for page in pages {
                progress.append(&page).map_err(app::Error::Cell)?;
                let file: FileIndex = cache.json(repo, &page.artifact, PROFILE_BYTES).await?;
                // v2.0.0-alpha.3 checkpoints predate SHA-256. Resume their
                // blocks and recover the missing identity from the pinned source.
                let identity = match file.native {
                    Some(identity) => identity,
                    None => {
                        let name = files.get(native.len()).ok_or(Error::Invalid)?;
                        let path = dataset_path(name)?;
                        let meta = data.snapshot.blob_metadata(&path, &data.operation).await?;
                        let size = meta
                            .logical_size
                            .filter(|size| *size <= MAX_SOURCE_BYTES)
                            .ok_or(Error::Invalid)?;
                        let directory = server
                            .local_staging
                            .create(size, cancel)
                            .await
                            .map_err(Error::from)?;
                        let source = directory.path().join("source");
                        copy_source(server, repo, key, data, &path, meta, size, &source).await?;
                        let token = cancel.clone();
                        tokio::task::spawn_blocking(move || {
                            let _reservation = directory;
                            native_file(&source, &token)
                        })
                        .await
                        .map_err(Error::from)??
                    }
                };
                native.push(identity);
                root.stats.merge(file.stats)?;
                if page.shards != 1 || root.stats.rows != page.end {
                    return Err(Error::Invalid.into());
                }
                root.files.push(page);
            }
        }
        if expected != progress {
            return Err(Error::Invalid.into());
        }
    }
    for (ordinal, name) in files.iter().enumerate().skip(progress.shards as usize) {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        let path = dataset_path(name)?;
        let meta = data.snapshot.blob_metadata(&path, &data.operation).await?;
        let size = meta
            .logical_size
            .filter(|n| meta.kind == EntryKind::Blob && (12..=MAX_SOURCE_BYTES).contains(n))
            .ok_or(Error::Input(
                "Columnar preparation requires regular Parquet files up to 512 MiB each",
            ))?;
        let mut hash = blake3::Hasher::new_derive_key("Crab normalized Parquet v3");
        hash.update(meta.oid.as_bytes());
        hash.update(&size.to_be_bytes());
        let identity = hash.finalize();
        let (artifact, file) = if let Some(artifact) = store::lookup(cache, repo, identity).await? {
            let file = cache.json(repo, &artifact, PROFILE_BYTES).await?;
            (artifact, file)
        } else {
            // Highly compressed splits may already have been staged for the
            // footer check. Reuse that verified input even on the first build.
            let (directory, source) = if let Some(staged) = &staged {
                (
                    staged.clone(),
                    staged.path().join(format!("source-{ordinal}")),
                )
            } else {
                let directory = Arc::new(
                    server
                        .local_staging
                        .create(size, cancel)
                        .await
                        .map_err(Error::from)?,
                );
                let source = directory.path().join("source");
                copy_source(server, repo, key, data, &path, meta, size, &source).await?;
                (directory, source)
            };
            normalize(server, repo, directory, source, identity, cancel).await?
        };
        if file.source != *identity.as_bytes()
            || file.blocks.last().map(|b| b.end) != Some(file.stats.rows)
        {
            return Err(Error::Invalid.into());
        }
        native.push(file.native.ok_or(Error::Invalid)?);
        root.stats.merge(file.stats)?;
        let page = CheckpointPage {
            artifact,
            shards: 1,
            end: root.stats.rows,
        };
        let mut next = progress;
        next.append(&page).map_err(app::Error::Cell)?;
        lease.checkpoint(progress, page.clone()).await?;
        root.files.push(page);
        progress = next;
        if lease.should_yield(progress) {
            return Ok(Update::Yield(progress));
        }
    }
    let root = store::publish_json(cache, repo, &root, PROFILE_BYTES).await?;
    Ok(Update::PublishColumnar {
        progress,
        root,
        native,
    })
}

#[cfg(test)]
mod tests;
