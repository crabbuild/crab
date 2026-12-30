//! Stream pages under the live query lease. Only the terminal transaction
//! can turn the private upload intents into a readable result.
use super::*;
use crate::cells::repository::iceberg_outputs::{Chunk, Index, Manifest, OVERHEAD, PART_BYTES};
use crate::cells::repository::iceberg_query::{Block, REDUCE_BYTES};
use crate::iceberg::scan_plan::{FRAME_BYTES, MAX_PAGES, PAGE, PAGE_ROWS, intermediate_runs};
use axum::body::Body;
use bytes::Bytes;
use futures_util::TryStreamExt;

// StreamWriter emits V5 continuation framing. Each page includes the schema,
// any dictionary replacements, and the end marker. A combined stream retains
// the first schema and the last end marker without re-encoding values.
const END: [u8; 8] = [255, 255, 255, 255, 0, 0, 0, 0];

fn inspect(mut frame: &[u8], rows: usize) -> Result<usize, CatalogError> {
    use arrow_ipc::{MessageHeader, root_as_message};
    let mut schema = 0;
    let mut batch = None;
    while frame != END {
        if frame.len() < 8 || frame[..4] != END[..4] {
            return Err(busy());
        }
        let len = u32::from_le_bytes(frame[4..8].try_into().map_err(|_| busy())?) as usize;
        let (meta, tail) = frame[8..].split_at_checked(len).ok_or_else(busy)?;
        let message = root_as_message(meta).map_err(|_| busy())?;
        let size = usize::try_from(message.bodyLength()).map_err(|_| busy())?;
        match message.header_type() {
            MessageHeader::Schema if schema == 0 && size == 0 => schema = len + 8,
            MessageHeader::DictionaryBatch if schema > 0 && batch.is_none() => (),
            MessageHeader::RecordBatch if schema > 0 && batch.is_none() => {
                batch = Some(message.header_as_record_batch().ok_or_else(busy)?.length());
            }
            _ => return Err(busy()),
        }
        frame = tail.get(size..).ok_or_else(busy)?;
    }
    if schema == 0 || batch.unwrap_or(0) != rows as i64 {
        return Err(busy());
    }
    Ok(schema)
}

fn append(
    out: &mut Vec<u8>,
    frame: &[u8],
    schema: usize,
    first: bool,
    last: bool,
) -> Result<(), CatalogError> {
    let from = if first { 0 } else { schema };
    let to = frame
        .len()
        .checked_sub(if last { 0 } else { END.len() })
        .ok_or_else(busy)?;
    out.extend_from_slice(frame.get(from..to).ok_or_else(busy)?);
    Ok(())
}

#[derive(Default)]
struct Frames {
    schema: Vec<u8>,
    bytes: u64,
    pages: usize,
    rows: usize,
}

impl Frames {
    fn check(&mut self, frame: &[u8], rows: usize) -> Result<(), CatalogError> {
        if rows > PAGE_ROWS || frame.len() > FRAME_BYTES {
            return Err(busy());
        }
        let header = inspect(frame, rows)?;
        if self.schema.is_empty() {
            self.schema.extend_from_slice(&frame[..header]);
        } else if self.schema != frame[..header] {
            return Err(busy());
        }
        self.rows += rows;
        self.pages += 1;
        self.bytes += frame.len() as u64;
        Ok(())
    }
}

struct Upload {
    frames: Frames,
    index: Index,
    pending: Vec<Vec<u8>>,
    bytes: usize,
    owner: String,
}

impl Upload {
    async fn flush(&mut self, catalog: &Catalog, attempt: Attempt) -> Result<Uuid, CatalogError> {
        authorize(catalog).await?;
        let frames = std::mem::take(&mut self.pending);
        self.bytes = 0;
        let pages = frames.iter().map(|p| p.len() as u32).collect();
        let (run, digest) = output::put(
            catalog,
            attempt,
            &self.owner,
            self.index.chunks.len(),
            self.index.pages(),
            frames,
        )
        .await?;
        self.index.chunks.push(Chunk { pages, digest });
        Ok(run)
    }

    fn new(catalog: &Catalog) -> Result<Self, CatalogError> {
        let actor = app::actor(&catalog.principal).map_err(super::super::app_failure)?;
        Ok(Self {
            owner: history::owner(&catalog.repository, &actor)?,
            index: Index {
                rows: 0,
                schema: 0,
                chunks: Vec::new(),
            },
            frames: Frames::default(),
            pending: Vec::new(),
            bytes: 0,
        })
    }

    async fn push(
        &mut self,
        catalog: &Catalog,
        attempt: Attempt,
        frame: Vec<u8>,
    ) -> Result<(), CatalogError> {
        if self.frames.pages > MAX_PAGES {
            return Err(CatalogError::Worker(WorkerFailure::ResultLimit));
        }
        let len = frame.len() + OVERHEAD;
        if self.bytes + len > PART_BYTES {
            self.flush(catalog, attempt).await?;
        }
        self.bytes += len;
        self.pending.push(frame);
        Ok(())
    }

    async fn finish(
        mut self,
        catalog: &Catalog,
        attempt: Attempt,
    ) -> Result<Payload, CatalogError> {
        self.index.schema = self.frames.schema.len();
        self.index.rows = self.frames.rows;
        if self.frames.pages == 0 {
            return Err(busy());
        }
        if self.frames.bytes <= MAX_RESULT && self.index.rows <= 10_000 {
            let mut export = Vec::with_capacity(self.frames.bytes as usize);
            for (i, frame) in self.pending.iter().enumerate() {
                append(
                    &mut export,
                    frame,
                    self.index.schema,
                    i == 0,
                    i + 1 == self.frames.pages,
                )?;
            }
            return Ok(Payload::Buffered(export));
        }
        let run = self.flush(catalog, attempt).await?;
        Ok(Payload::Stored(Manifest {
            run,
            lease: attempt.lease,
            streams: Vec::new(),
            index: Some(self.index),
        }))
    }
}

impl Worker {
    // Grant the next credit only after the previous page has been staged.
    async fn next_page(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        state: &mut Frames,
    ) -> Result<Option<(usize, Vec<u8>)>, CatalogError> {
        if state.pages != 0 {
            self.send(&[]).await?;
        }
        while let Some(tag) = self.request().await? {
            if tag != PAGE {
                self.supply(catalog, inputs, &Operation::Stream, None, tag)
                    .await?;
                continue;
            }
            let n = self.stdout.read_u32_le().await.map_err(|_| busy())? as usize;
            let rows = self.stdout.read_u32_le().await.map_err(|_| busy())? as usize;
            let len = self.stdout.read_u32_le().await.map_err(|_| busy())? as usize;
            if n != state.pages
                || n >= MAX_PAGES
                || len > FRAME_BYTES
                || (n > 0 && (rows == 0 || state.rows == 0))
            {
                return Err(busy());
            }
            let mut frame = vec![0; len];
            self.stdout
                .read_exact(&mut frame)
                .await
                .map_err(|_| busy())?;
            state.check(&frame, rows)?;
            return Ok(Some((rows, frame)));
        }
        let footer = self.output_limited(16).await?;
        let mut expected = Vec::new();
        expected.extend((state.pages as u32).to_le_bytes());
        expected.extend((state.rows as u32).to_le_bytes());
        expected.extend(state.bytes.to_le_bytes());
        if state.pages == 0 || footer != expected {
            return Err(busy());
        }
        Ok(None)
    }

    pub(in crate::iceberg) async fn stream(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        attempt: Attempt,
    ) -> Result<Payload, CatalogError> {
        self.send(&super::super::tree::canonical(&Operation::Stream)?)
            .await?;
        self.upload_pages(catalog, inputs, attempt, None).await
    }

    async fn upload_pages(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        attempt: Attempt,
        expected_rows: Option<usize>,
    ) -> Result<Payload, CatalogError> {
        let mut upload = Upload::new(catalog)?;
        while let Some((_, frame)) = self.next_page(catalog, inputs, &mut upload.frames).await? {
            upload.push(catalog, attempt, frame).await?;
        }
        if expected_rows.is_some_and(|n| n != upload.frames.rows) {
            return Err(busy());
        }
        upload.finish(catalog, attempt).await
    }

    pub(in crate::iceberg) async fn checkpoint_pages(
        &mut self,
        catalog: &Catalog,
        request: Uuid,
        job: &Job,
        inputs: &mut [InputScan],
    ) -> Result<Partition, CatalogError> {
        let mut state = Frames::default();
        let mut buffer = Vec::new();
        let mut chunks = Vec::new();
        while let Some((rows, frame)) = self.next_page(catalog, inputs, &mut state).await? {
            if buffer.len() + 8 + frame.len() > REDUCE_BYTES {
                spill(
                    catalog,
                    request,
                    job.chunk_limit(),
                    &mut chunks,
                    std::mem::take(&mut buffer),
                )
                .await?;
            }
            buffer.extend((rows as u32).to_le_bytes());
            buffer.extend((frame.len() as u32).to_le_bytes());
            buffer.extend(frame);
        }
        if chunks.is_empty() && buffer.len() <= job.part_limit() {
            return Ok(Partition::Inline(buffer));
        }
        spill(catalog, request, job.chunk_limit(), &mut chunks, buffer).await?;
        Ok(Partition::Reduced(chunks))
    }
}

pub(in crate::iceberg) enum Partition {
    Inline(Vec<u8>),
    Reduced(Vec<(Uuid, Block)>),
}

async fn spill(
    catalog: &Catalog,
    request: Uuid,
    limit: usize,
    chunks: &mut Vec<(Uuid, Block)>,
    bytes: Vec<u8>,
) -> Result<(), CatalogError> {
    if chunks.len() >= limit {
        return Err(CatalogError::Worker(WorkerFailure::ResultLimit));
    }
    authorize(catalog).await?;
    chunks.push(scheduler::shuffle::store_reduced(&catalog.repository, request, bytes).await?);
    Ok(())
}

// Exchange eligibility proves disjoint keys and no global ordering, limit
// or scalar finalization. Read only committed slots in partition order.
pub(in crate::iceberg) async fn merge(
    catalog: &Catalog,
    attempt: Attempt,
    parts: Vec<Part>,
) -> Result<Payload, CatalogError> {
    let mut upload = Upload::new(catalog)?;
    for part in parts {
        let mut blocks = std::pin::pin!(blocks(catalog, attempt, part));
        while let Some(bytes) = blocks.try_next().await? {
            let mut data = bytes.as_ref();
            while !data.is_empty() {
                let frame = upload.frames.take(&mut data)?;
                upload.push(catalog, attempt, frame.to_vec()).await?;
            }
        }
    }
    upload.finish(catalog, attempt).await
}

fn blocks(
    catalog: &Catalog,
    attempt: Attempt,
    part: Part,
) -> impl futures_util::Stream<Item = Result<Bytes, CatalogError>> + '_ {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use futures_util::{StreamExt, stream};
    if part.reduced.is_empty() {
        return stream::once(async move {
            let bytes = STANDARD.decode(part.data).map_err(|_| busy())?;
            if bytes.is_empty() || bytes.len() != part.bytes {
                return Err(busy());
            }
            Ok(Bytes::from(bytes))
        })
        .left_stream();
    }
    stream::iter(part.reduced)
        .then(move |(id, block)| async move {
            authorize(catalog).await?;
            scheduler::shuffle::read(&catalog.repository, attempt.request, id, 0, &block).await
        })
        .right_stream()
}

impl Frames {
    fn take<'a>(&mut self, data: &mut &'a [u8]) -> Result<&'a [u8], CatalogError> {
        use bytes::Buf;
        if data.len() < 8 {
            return Err(busy());
        }
        let rows = data.get_u32_le() as usize;
        let len = data.get_u32_le() as usize;
        let (frame, tail) = data.split_at_checked(len).ok_or_else(busy)?;
        self.check(frame, rows)?;
        *data = tail;
        Ok(frame)
    }
}

// Materialize only verified runs in the final child's private directory.
// A takeover reconstructs them from the sealed slots, never from local paths.
pub(in crate::iceberg) async fn merge_runs(
    catalog: &Catalog,
    attempt: Attempt,
    mut parts: Vec<Part>,
    grouped: bool,
    statement: &[u8],
    schemas: &[Vec<u8>],
) -> Result<Payload, CatalogError> {
    use crate::iceberg::scan_plan::run_name;
    let partitions = parts.len();
    let bytes = parts.iter().map(|part| part.bytes).sum::<usize>();
    // Keep the original verified files through child exit. An intermediate
    // pass has a separate, enforced byte budget and never writes to storage.
    let rewrite = if grouped {
        0
    } else {
        intermediate_runs(partitions)
    };
    let multipass = rewrite > 0;
    let intermediate_bytes = if rewrite > 0 {
        parts.sort_by_key(|part| part.bytes);
        let selected: usize = parts[..rewrite].iter().map(|part| part.bytes).sum();
        // Rebatching can add IPC padding. Allow one frame of slack within
        // the existing stage limit and enforce it on every scratch write.
        (selected + FRAME_BYTES).min(bytes)
    } else {
        0
    };
    let reservation = (bytes + intermediate_bytes) as u64
        + if grouped {
            super::super::scan_plan::SPILL_BYTES
        } else {
            0
        };
    let scratch = catalog
        .server
        .local_staging
        .create(reservation, &catalog.server.cancellation)
        .await
        .map_err(|_| busy())?;
    let mut frames = Frames::default();
    for (slot, part) in parts.into_iter().enumerate() {
        let path = scratch.path().join(run_name(slot));
        let mut options = tokio::fs::File::options();
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .write(true)
            .create_new(true)
            .open(path)
            .await
            .map_err(|_| busy())?;
        let mut first = true;
        let mut blocks = std::pin::pin!(blocks(catalog, attempt, part));
        while let Some(bytes) = blocks.try_next().await? {
            let mut data = bytes.as_ref();
            let mut out = Vec::with_capacity(data.len());
            while !data.is_empty() {
                let frame = frames.take(&mut data)?;
                append(&mut out, frame, frames.schema.len(), first, false)?;
                first = false;
            }
            file.write_all(&out).await.map_err(|_| busy())?;
        }
        if first {
            return Err(busy());
        }
        file.write_all(&END).await.map_err(|_| busy())?;
        file.flush().await.map_err(|_| busy())?;
    }
    let operation = if grouped {
        Operation::MergeGroups {
            partitions,
            stream: true,
        }
    } else {
        Operation::MergeSorted {
            partitions,
            intermediate_bytes,
        }
    };
    let operation = super::super::tree::canonical(&operation)?;
    let mut directory = scratch;
    let mut retried = false;
    loop {
        authorize(catalog).await?;
        let mut worker = Worker::spawn(Some(directory)).await?;
        let plans = worker.prepare(statement, schemas).await?;
        let valid = if grouped {
            ScanPlan::join_group(&plans).is_some()
        } else {
            matches!(plans.as_slice(), [p] if p.ordered)
        };
        if !valid {
            return Err(busy());
        }
        worker.send(&operation).await?;
        if multipass && !worker.intermediates(catalog).await? {
            // The child was reaped before it could publish any pages. Its
            // anonymous files are gone, but the verified inputs and their
            // reservation survive for one retry under the same deadline.
            if retried || catalog.server.cancellation.is_cancelled() {
                return Err(busy());
            }
            tracing::warn!(request=%attempt.request, "restarting interrupted SQL merge");
            directory = worker.scratch.take().ok_or_else(busy)?;
            retried = true;
            continue;
        }
        let expected = (!grouped).then_some(frames.rows);
        return worker
            .upload_pages(catalog, &mut [], attempt, expected)
            .await;
    }
}

impl Worker {
    // Only an unexpected process exit before MERGE_READY is replayable.
    // Typed errors, bad frames and all failures after that boundary escape.
    async fn intermediates(&mut self, catalog: &Catalog) -> Result<bool, CatalogError> {
        use crate::iceberg::scan_plan::{MERGE_PROGRESS, MERGE_READY};
        loop {
            match self.stdout.read_u8().await {
                Ok(MERGE_READY) => return Ok(true),
                Ok(MERGE_PROGRESS) => {
                    if catalog.server.cancellation.is_cancelled() {
                        return Err(busy());
                    }
                    #[cfg(test)]
                    if catalog
                        .server
                        .iceberg
                        .interrupt_merge
                        .swap(false, std::sync::atomic::Ordering::AcqRel)
                    {
                        self.child.kill().await.map_err(|_| busy())?;
                        break;
                    }
                    if self.send(&[]).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
                _ => return Err(busy()),
            }
        }
        match self.exit().await {
            Err(CatalogError::Unavailable(_)) => Ok(false),
            Err(other) => Err(other),
            Ok(()) => Err(busy()),
        }
    }
}

pub(super) async fn page(
    server: &Server,
    repo: &Repository,
    owner: &str,
    manifest: &Manifest,
    page: usize,
) -> Result<(Vec<u8>, bool), CatalogError> {
    let index = manifest.index.as_ref().ok_or_else(busy)?;
    let mut first = 0;
    for (part, chunk) in index.chunks.iter().enumerate() {
        let n = page - first;
        if let Some(&len) = chunk.pages.get(n) {
            let start = chunk.pages[..n]
                .iter()
                .map(|&v| v as usize + OVERHEAD)
                .sum::<usize>();
            let end = start + len as usize + OVERHEAD;
            let bytes = output::range(server, repo, owner, manifest, part, start..end).await?;
            let cipher = output::cipher(server);
            let aad = output::context(owner, manifest.run, manifest.lease, page);
            let data = tokio::task::spawn_blocking(move || output::open(&cipher, &aad, &bytes))
                .await
                .map_err(|_| busy())??;
            return Ok((data, page + 1 < index.pages()));
        }
        first += chunk.pages.len();
    }
    Err(result_pages::invalid_page())
}

pub(super) fn export(
    catalog: Arc<Catalog>,
    owner: String,
    manifest: Manifest,
) -> Result<Body, CatalogError> {
    // Hold the export budget through body cancellation or the last chunk.
    let permit = catalog
        .server
        .iceberg
        .exports
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())?;
    let state = (catalog, owner, manifest, 0usize, 0usize, permit);
    Ok(Body::from_stream(futures_util::stream::try_unfold(
        state,
        |(catalog, owner, manifest, part, first, permit)| async move {
            let index = manifest.index.as_ref().ok_or_else(busy)?;
            let Some(chunk) = index.chunks.get(part) else {
                return Ok::<_, CatalogError>(None);
            };
            authorize(&catalog).await?;
            let size = chunk
                .pages
                .iter()
                .map(|&n| n as usize + OVERHEAD)
                .sum::<usize>();
            let data = output::range(
                &catalog.server,
                &catalog.repository,
                &owner,
                &manifest,
                part,
                0..size,
            )
            .await?;
            let cipher = output::cipher(&catalog.server);
            let schema = index.schema;
            let count = index.pages();
            let pages = chunk.pages.clone();
            let next = first + pages.len();
            let digest = chunk.digest.clone();
            let (run, lease) = (manifest.run, manifest.lease);
            let key = owner.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                if blake3::hash(&data).to_hex().as_str() != digest {
                    return Err(busy());
                }
                let mut out = Vec::with_capacity(size);
                let mut remaining = data.as_ref();
                for (i, len) in pages.into_iter().enumerate() {
                    let (sealed, tail) = remaining
                        .split_at_checked(len as usize + OVERHEAD)
                        .ok_or_else(busy)?;
                    remaining = tail;
                    let ordinal = first + i;
                    let aad = output::context(&key, run, lease, ordinal);
                    let frame = output::open(&cipher, &aad, sealed)?;
                    append(&mut out, &frame, schema, ordinal == 0, ordinal + 1 == count)?;
                }
                Ok(Bytes::from(out))
            })
            .await
            .map_err(|_| busy())??;
            authorize(&catalog).await?;
            Ok(Some((
                bytes,
                (catalog, owner, manifest, part + 1, next, permit),
            )))
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{Int64Array, RecordBatch};
    use arrow_ipc::{reader::StreamReader, writer::StreamWriter};

    fn frame(values: Vec<Option<i64>>) -> Vec<u8> {
        let batch = RecordBatch::try_from_iter([(
            "id",
            Arc::new(Int64Array::from(values)) as arrow_array::ArrayRef,
        )])
        .unwrap();
        let mut out = Vec::new();
        let mut writer = StreamWriter::try_new(&mut out, batch.schema().as_ref()).unwrap();
        writer.write(&batch).unwrap();
        writer.finish().unwrap();
        drop(writer);
        out
    }

    #[test]
    fn pages_preserve_nulls_and_order_across_export_chunks() {
        let first = frame(vec![None, Some(11)]);
        let last = frame(vec![Some(1), None]);
        let schema = inspect(&first, 2).unwrap();
        assert_eq!(schema, inspect(&last, 2).unwrap());
        let mut out = Vec::new();
        append(&mut out, &first, schema, true, false).unwrap();
        append(&mut out, &last, schema, false, true).unwrap();
        let rows = StreamReader::try_new(out.as_slice(), None)
            .unwrap()
            .flat_map(|batch| {
                batch
                    .unwrap()
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .iter()
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(rows, [None, Some(11), Some(1), None]);
    }

    #[test]
    fn empty_page_is_valid_but_truncation_or_wrong_row_counts_are_rejected() {
        let empty = frame(Vec::new());
        assert!(inspect(&empty, 0).is_ok());
        assert!(inspect(&empty, 1).is_err());
        for end in [0, 7, 8, empty.len() - 8, empty.len() - 1] {
            assert!(inspect(&empty[..end], 0).is_err());
        }
    }
}
