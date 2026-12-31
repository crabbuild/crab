use std::{
    io::Write,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use axum::body::Body;
use bytes::Bytes;
use crab_remote_git::{Error, ReadReservation, RemoteGitRuntime, SharedBlame};
use http_body::{Frame, SizeHint};
use serde::{
    Serialize,
    ser::{SerializeSeq, SerializeStruct},
};
use tokio_util::sync::CancellationToken;

use super::representation::{FilePreview, commit_json};

const MAX_BYTES: usize = 8 * 1024 * 1024;
const CHUNK_BYTES: usize = 64 * 1024;
const MAX_CHUNKS: usize = MAX_BYTES / CHUNK_BYTES;
// Retain the chunk slots and bytes::from_owner's atomic-plus-owner wrappers
// alongside payload admission, including frames held after the body is dropped.
const CHUNK_CONTROL_BYTES: usize = MAX_CHUNKS
    * (size_of::<Vec<u8>>()
        + size_of::<RetainedChunk>()
        + size_of::<std::sync::atomic::AtomicUsize>());

struct BoundedWriter {
    chunks: Vec<Vec<u8>>,
    bytes: usize,
    maximum: usize,
    exceeded: bool,
    allocation: Option<std::collections::TryReserveError>,
}

impl BoundedWriter {
    fn new(maximum: usize) -> crab_remote_git::Result<Self> {
        let mut chunks = Vec::new();
        chunks
            .try_reserve_exact(MAX_CHUNKS)
            .map_err(|source| Error::Allocation {
                requested: MAX_CHUNKS * size_of::<Vec<u8>>(),
                source,
            })?;
        Ok(Self {
            chunks,
            bytes: 0,
            maximum,
            exceeded: false,
            allocation: None,
        })
    }
}

impl Write for BoundedWriter {
    fn write(&mut self, mut bytes: &[u8]) -> std::io::Result<usize> {
        let length = bytes.len();
        if length > self.maximum - self.bytes {
            self.exceeded = true;
            return Err(std::io::Error::other("HTTP response byte limit exceeded"));
        }
        while !bytes.is_empty() {
            match self.chunks.last_mut() {
                Some(chunk) if chunk.len() < CHUNK_BYTES => {
                    let count = bytes.len().min(CHUNK_BYTES - chunk.len());
                    chunk.extend_from_slice(&bytes[..count]);
                    bytes = &bytes[count..];
                }
                _ => {
                    let mut chunk = Vec::new();
                    if let Err(source) = chunk.try_reserve_exact(CHUNK_BYTES) {
                        self.allocation = Some(source);
                        return Err(std::io::Error::other("HTTP response allocation failed"));
                    }
                    let count = bytes.len().min(CHUNK_BYTES);
                    chunk.extend_from_slice(&bytes[..count]);
                    bytes = &bytes[count..];
                    self.chunks.push(chunk);
                }
            }
        }
        self.bytes += length;
        Ok(length)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct RetainedChunk {
    bytes: Vec<u8>,
    _memory: Arc<ReadReservation>,
}

impl AsRef<[u8]> for RetainedChunk {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

struct JsonBody {
    chunks: std::vec::IntoIter<Vec<u8>>,
    remaining: usize,
    memory: Arc<ReadReservation>,
}

impl http_body::Body for JsonBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        Poll::Ready(this.chunks.next().map(|bytes| {
            this.remaining -= bytes.len();
            Ok(Frame::data(Bytes::from_owner(RetainedChunk {
                bytes,
                _memory: this.memory.clone(),
            })))
        }))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.remaining as u64)
    }

    fn is_end_stream(&self) -> bool {
        self.remaining == 0
    }
}

async fn encode<T: Serialize + Send + 'static>(
    runtime: &Arc<RemoteGitRuntime>,
    cancellation: &CancellationToken,
    value: T,
    temporary_bytes: usize,
    maximum: usize,
) -> crab_remote_git::Result<Body> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let maximum = maximum.min(MAX_BYTES);
    let capacity = maximum.div_ceil(CHUNK_BYTES) * CHUNK_BYTES;
    let memory = runtime
        .reserve_bytes(
            capacity
                .saturating_add(CHUNK_CONTROL_BYTES)
                .saturating_add(temporary_bytes),
        )
        .await?;
    let token = cancellation.clone();
    let encode = move || {
        if token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // Most replies are small. Allocate output as it is encoded, while
        // retaining the complete admission and emitting no partial success.
        let mut writer = BoundedWriter::new(maximum)?;
        if let Err(source) = serde_json::to_writer(&mut writer, &value) {
            if writer.exceeded {
                return Err(Error::LimitExceeded {
                    limit: "HTTP response bytes",
                    actual: maximum as u64 + 1,
                    maximum: maximum as u64,
                });
            }
            if let Some(source) = writer.allocation {
                return Err(Error::Allocation {
                    requested: CHUNK_BYTES,
                    source,
                });
            }
            return Err(Error::Consumer {
                source: Box::new(source),
            });
        }
        if token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(Body::new(JsonBody {
            chunks: writer.chunks.into_iter(),
            remaining: writer.bytes,
            memory: Arc::new(memory),
        }))
    };
    // A preview that fits one chunk has bounded serialization work and must
    // not queue behind bulk decodes. Larger replies retain CPU admission.
    if maximum <= CHUNK_BYTES {
        encode()
    } else {
        runtime.run_cpu(cancellation, encode).await
    }
}

#[derive(Serialize)]
#[serde(transparent)]
struct RetainedPreview {
    value: FilePreview,
    #[serde(skip)]
    _memory: ReadReservation,
}

pub(super) async fn preview(
    runtime: &Arc<RemoteGitRuntime>,
    cancellation: &CancellationToken,
    value: FilePreview,
    memory: ReadReservation,
) -> crab_remote_git::Result<Body> {
    let maximum = value.maximum_encoded_bytes();
    encode(
        runtime,
        cancellation,
        RetainedPreview {
            value,
            _memory: memory,
        },
        0,
        maximum,
    )
    .await
}

struct BlameReply {
    blame: SharedBlame,
    generation: u64,
}

impl Serialize for BlameReply {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Ranges<'a>(&'a SharedBlame);
        impl Serialize for Ranges<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut sequence = serializer.serialize_seq(Some(self.0.ranges.len()))?;
                for range in &self.0.ranges {
                    // Present one range at a time. Repeated origins must not
                    // multiply an entire intermediate JSON tree in memory.
                    sequence.serialize_element(&serde_json::json!({
                        "start": range.start, "lines": range.lines, "commit": commit_json(&range.commit),
                    }))?;
                }
                sequence.end()
            }
        }
        let mut value = serializer.serialize_struct("Blame", 3)?;
        value.serialize_field("ranges", &Ranges(&self.blame))?;
        value.serialize_field("commit", &self.blame.commit.to_string())?;
        value.serialize_field("generation", &self.generation)?;
        value.end()
    }
}

pub(super) async fn blame(
    runtime: &Arc<RemoteGitRuntime>,
    cancellation: &CancellationToken,
    blame: SharedBlame,
    generation: u64,
) -> crab_remote_git::Result<Body> {
    let (temporary, maximum) = blame_encoding_budget(&blame);
    encode(
        runtime,
        cancellation,
        BlameReply { blame, generation },
        temporary,
        maximum,
    )
    .await
}

fn blame_encoding_budget(blame: &crab_remote_git::Blame) -> (usize, usize) {
    // Lossy UTF-8, hex, parent IDs and serde Value nodes exist for at most one
    // range. Admit their conservative capacity before constructing those nodes.
    blame
        .ranges
        .iter()
        .fold((0usize, 256usize), |(temporary, maximum), range| {
            let commit = &range.commit;
            let author = commit.author.name.len();
            let message = commit.message.len();
            let parents = commit.parents.len();
            let range_temporary = author
                .saturating_add(message)
                .saturating_add(parents.saturating_mul(64))
                .saturating_add(1024)
                .saturating_mul(12);
            // Lossy UTF-8 expands at most 3x and JSON escaping at most 6x;
            // messages also emit hex. Fixed range fields fit in 512 bytes,
            // and each parent ID fits in 128 bytes with quotes and separators.
            let range_maximum = author
                .saturating_mul(18)
                .saturating_add(message.saturating_mul(20))
                .saturating_add(parents.saturating_mul(128))
                .saturating_add(512);
            (
                temporary.max(range_temporary),
                maximum.saturating_add(range_maximum).min(MAX_BYTES),
            )
        })
}

#[cfg(test)]
#[path = "response_json_tests.rs"]
mod tests;
