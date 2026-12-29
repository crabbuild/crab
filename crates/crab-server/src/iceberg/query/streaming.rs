//! Stream pages under the live query lease. Only the terminal transaction
//! can turn the private upload intents into a readable result.
use super::*;
use crate::cells::repository::iceberg_outputs::{Chunk, Index, Manifest, OVERHEAD, PART_BYTES};
use crate::cells::repository::iceberg_query::{Block, REDUCE_BYTES, REDUCE_CHUNKS};
use crate::iceberg::scan_plan::{FRAME_BYTES, MAX_PAGES, PAGE, PAGE_ROWS};
use axum::body::Body;
use bytes::Bytes;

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
        let mut upload = Upload::new(catalog)?;
        self.send(&super::super::tree::canonical(&Operation::Stream)?)
            .await?;
        while let Some((_, frame)) = self.next_page(catalog, inputs, &mut upload.frames).await? {
            upload.push(catalog, attempt, frame).await?;
        }
        upload.finish(catalog, attempt).await
    }

    pub(super) async fn checkpoint_pages(
        &mut self,
        catalog: &Catalog,
        request: Uuid,
        inline: usize,
    ) -> Result<Partition, CatalogError> {
        let mut state = Frames::default();
        let mut buffer = Vec::new();
        let mut chunks = Vec::new();
        while let Some((rows, frame)) = self.next_page(catalog, &mut [], &mut state).await? {
            if buffer.len() + 8 + frame.len() > REDUCE_BYTES {
                spill(catalog, request, &mut chunks, std::mem::take(&mut buffer)).await?;
            }
            buffer.extend((rows as u32).to_le_bytes());
            buffer.extend((frame.len() as u32).to_le_bytes());
            buffer.extend(frame);
        }
        if chunks.is_empty() && buffer.len() <= inline {
            return Ok(Partition::Inline(buffer));
        }
        spill(catalog, request, &mut chunks, buffer).await?;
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
    chunks: &mut Vec<(Uuid, Block)>,
    bytes: Vec<u8>,
) -> Result<(), CatalogError> {
    if chunks.len() >= REDUCE_CHUNKS {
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
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut upload = Upload::new(catalog)?;
    for part in parts {
        if part.reduced.is_empty() {
            let bytes = STANDARD.decode(part.data).map_err(|_| busy())?;
            upload.consume(catalog, attempt, &bytes).await?;
        } else {
            for (id, block) in part.reduced {
                authorize(catalog).await?;
                let bytes =
                    scheduler::shuffle::read(&catalog.repository, attempt.request, id, 0, &block)
                        .await?;
                upload.consume(catalog, attempt, &bytes).await?;
            }
        }
    }
    upload.finish(catalog, attempt).await
}

impl Upload {
    async fn consume(
        &mut self,
        catalog: &Catalog,
        attempt: Attempt,
        mut data: &[u8],
    ) -> Result<(), CatalogError> {
        use bytes::Buf;
        if data.is_empty() {
            return Err(busy());
        }
        while !data.is_empty() {
            if data.len() < 8 {
                return Err(busy());
            }
            let rows = data.get_u32_le() as usize;
            let len = data.get_u32_le() as usize;
            let (frame, tail) = data.split_at_checked(len).ok_or_else(busy)?;
            self.frames.check(frame, rows)?;
            self.push(catalog, attempt, frame.to_vec()).await?;
            data = tail;
        }
        Ok(())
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
