use super::{StorageByteStream, StorageReadKind, Store};
use crate::{Result, StorageError, map_object_store_error, retry};
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream};
use object_store::{GetOptions, GetRange, ObjectMeta, path::Path};
use std::{ops::Range, sync::Arc};
use tokio_util::sync::CancellationToken;

pub(super) const CONCURRENCY: usize = 4;
const CHUNK_BYTES: u64 = 32 * 1024 * 1024;
// Smaller objects do not amortize the metadata round trip and per-range latency.
const PARALLEL_THRESHOLD: u64 = 512 * 1024 * 1024;

fn chunk_bytes(length: u64) -> u64 {
    if length > PARALLEL_THRESHOLD {
        CHUNK_BYTES
    } else {
        length
    }
}

impl Store {
    /// Read an immutable body within its declared size using bounded concurrent transfers.
    ///
    /// Callers still authenticate the complete hash and format. The returned
    /// body occupies its full size in memory; dropping this future cancels reads.
    pub async fn get_immutable_bounded(&self, path: &Path, max_bytes: u64) -> Result<Bytes> {
        if let Some(body) = self.retained_capsule(path).await?
            && body.len() as u64 <= max_bytes
        {
            return Ok(body);
        }
        if max_bytes <= PARALLEL_THRESHOLD {
            return self
                .get_with_etag_bounded(path, max_bytes)
                .await
                .map(|(bytes, _)| bytes);
        }
        let cancellation = CancellationToken::new();
        let (meta, _, mut stream) = self
            .get_parallel_stream(path, max_bytes, None, &cancellation)
            .await?;
        if meta.size > max_bytes {
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!(
                    "object is {} bytes; bounded read supports at most {max_bytes} bytes",
                    meta.size
                ),
            });
        }
        let capacity = usize::try_from(meta.size).map_err(|source| StorageError::Io {
            source: std::io::Error::other(source),
        })?;
        let mut body = Vec::new();
        body.try_reserve_exact(capacity)
            .map_err(|source| StorageError::Io {
                source: std::io::Error::other(source),
            })?;
        while let Some(bytes) = stream.next().await {
            body.extend_from_slice(&bytes?);
        }
        Ok(Bytes::from(body))
    }

    /// Stream an immutable object with bounded concurrent requests for large bodies.
    ///
    /// The expected size selects transfer strategy; caller admission covers each
    /// request through body consumption. Callers must validate returned
    /// metadata and the complete content hash. Small objects retain one full GET.
    pub async fn get_parallel_stream(
        &self,
        path: &Path,
        expected_size: u64,
        admission: Option<Arc<tokio::sync::Semaphore>>,
        cancel: &CancellationToken,
    ) -> Result<(ObjectMeta, Range<u64>, StorageByteStream)> {
        self.parallel_stream(
            path,
            None,
            expected_size,
            chunk_bytes(expected_size),
            admission,
            cancel,
        )
        .await
    }

    /// Stream an immutable range in order using bounded concurrent requests.
    ///
    /// Like `get_stream`, ranges clamp at EOF; callers verify returned bounds and
    /// the complete content hash. Four active or queued range buffers share
    /// admission across store clones. The internal buffer bound is 128 MiB; dropping the stream
    /// cancels pending reads. Ranges up to 512 MiB retain one GET without an extra HEAD.
    pub async fn get_parallel_range_stream(
        &self,
        path: &Path,
        range: Range<u64>,
        admission: Option<Arc<tokio::sync::Semaphore>>,
        cancel: &CancellationToken,
    ) -> Result<(ObjectMeta, Range<u64>, StorageByteStream)> {
        let length =
            range
                .end
                .checked_sub(range.start)
                .ok_or_else(|| StorageError::CorruptObject {
                    path: path.to_string(),
                    reason: "immutable stream range is reversed".to_owned(),
                })?;
        self.parallel_stream(
            path,
            Some(range),
            length,
            chunk_bytes(length),
            admission,
            cancel,
        )
        .await
    }

    async fn parallel_stream(
        &self,
        path: &Path,
        range: Option<Range<u64>>,
        length: u64,
        chunk_bytes: u64,
        admission: Option<Arc<tokio::sync::Semaphore>>,
        cancel: &CancellationToken,
    ) -> Result<(ObjectMeta, Range<u64>, StorageByteStream)> {
        if length == 0 && range.is_some() {
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: "immutable stream range is empty".to_owned(),
            });
        }
        if length <= chunk_bytes {
            let (meta, actual, body) = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(StorageError::Cancelled),
                result = async {
                    let permit = origin_permit(admission.as_ref()).await?;
                    let (meta, range, body) = self.get_stream(path, range).await?;
                    Ok::<_, StorageError>((meta, range, cancellable_stream(body, cancel, permit)))
                } => result?,
            };
            return Ok((meta, actual, body));
        }
        let meta = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(StorageError::Cancelled),
            result = async {
                let _permit = origin_permit(admission.as_ref()).await?;
                self.head(path).await
            } => result?,
        };
        let range = range
            .map(|range| GetRange::Bounded(range).as_range(meta.size))
            .transpose()
            .map_err(|source| StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!("invalid immutable stream range: {source}"),
            })?
            .unwrap_or(0..meta.size);
        let length = range.end - range.start;
        let pinned = Arc::new(meta.clone());
        let store = self.clone();
        let path = path.clone();
        let read_cancel = cancel.clone();
        let ranges = (range.start..range.end)
            .step_by(chunk_bytes as usize)
            .map(move |start| start..start.saturating_add(chunk_bytes).min(range.end));
        // Reserve in source order before constructing futures. Completed buffers
        // retain capacity until delivery; earlier ranges already own a slot, so
        // a slow first range cannot deadlock behind later completions.
        let requests = stream::iter(ranges).then(move |range| {
            let store = store.clone();
            let path = path.clone();
            let pinned = pinned.clone();
            let cancel = read_cancel.clone();
            let admission = admission.clone();
            async move {
                let permit = store.parallel_reads.clone().acquire_owned().await
                    .map_err(|source| StorageError::Io {
                        source: std::io::Error::other(source),
                    })?;
                Ok::<_, StorageError>(async move {
                    let bytes = tokio::select! {
                        biased;
                        () = cancel.cancelled() => Err(StorageError::Cancelled),
                        result = store.parallel_range(&path, range, &pinned, admission.as_ref()) => result,
                    }?;
                    Ok::<_, StorageError>((bytes, permit))
                })
            }
        });
        let stream = requests
            .try_buffered(CONCURRENCY)
            .map_ok(|(bytes, _permit)| bytes)
            .boxed();
        tracing::debug!(
            range_bytes = length,
            range_count = length.div_ceil(chunk_bytes),
            concurrency = CONCURRENCY,
            "parallel immutable stream opened"
        );
        Ok((meta, range, cancellable_stream(stream, cancel, None)))
    }

    async fn parallel_range(
        &self,
        path: &Path,
        range: Range<u64>,
        pinned: &ObjectMeta,
        admission: Option<&Arc<tokio::sync::Semaphore>>,
    ) -> Result<Bytes> {
        let _origin = origin_permit(admission).await?;
        // Retry one complete range, never a stream already exposed to its caller.
        retry(&self.retry, || async {
            self.record_read_request(StorageReadKind::Stream);
            let options = GetOptions {
                range: Some(GetRange::Bounded(range.clone())),
                if_match: pinned.e_tag.clone(),
                version: pinned.version.clone(),
                ..GetOptions::default()
            };
            let got = self
                .read_inner_for(path)
                .get_opts(path, options)
                .await
                .map_err(|source| map_object_store_error(source, path.as_ref()))?;
            // Cached metadata may have no origin identity. Check tokens that
            // were actually captured; caller content hashes still authenticate
            // the entire immutable body when a cache miss enriches metadata.
            if got.meta.size != pinned.size
                || (pinned.e_tag.is_some() && got.meta.e_tag != pinned.e_tag)
                || (pinned.version.is_some() && got.meta.version != pinned.version)
            {
                return Err(StorageError::CorruptObject {
                    path: path.to_string(),
                    reason: "immutable source identity changed during ranged read".to_owned(),
                });
            }
            let (_, actual, mut body) = self.stream_response(path, Some(range.clone()), got)?;
            if actual != range {
                return Err(StorageError::CorruptObject {
                    path: path.to_string(),
                    reason: "immutable range response was clamped".to_owned(),
                });
            }
            let mut bytes = Vec::with_capacity((range.end - range.start) as usize);
            while let Some(chunk) = body.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            Ok(Bytes::from(bytes))
        })
        .await
    }
}

async fn origin_permit(
    admission: Option<&Arc<tokio::sync::Semaphore>>,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
    match admission {
        Some(admission) => admission
            .clone()
            .acquire_owned()
            .await
            .map(Some)
            .map_err(|source| StorageError::Io {
                source: std::io::Error::other(source),
            }),
        None => Ok(None),
    }
}

fn cancellable_stream(
    body: StorageByteStream,
    cancel: &CancellationToken,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> StorageByteStream {
    let cancel = cancel.clone();
    stream::try_unfold(
        (body, cancel, permit),
        |(mut body, cancel, permit)| async move {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(StorageError::Cancelled),
                chunk = body.next() => chunk,
            };
            chunk
                .transpose()
                .map(|chunk| chunk.map(|chunk| (chunk, (body, cancel, permit))))
        },
    )
    .boxed()
}

#[cfg(test)]
#[path = "parallel_read_tests.rs"]
mod tests;
