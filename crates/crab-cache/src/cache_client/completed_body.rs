//! Bounded HTTP completion before handing an immutable stream to its consumer.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};

use bytes::Bytes;
use futures_util::{StreamExt as _, stream::BoxStream};

use super::CacheObjectStream;
use crate::catalog::CacheReservation;
use crate::{CacheError, LocalCache, Result};

const READ_BYTES: usize = 64 * 1024;

struct CompletedBody {
    // Drop the file before releasing its charge. Each blocking I/O task owns
    // both fields, so cancelling its waiter cannot release capacity early.
    file: std::fs::File,
    _reservation: CacheReservation,
}

pub(super) async fn complete(
    response: CacheObjectStream,
    cache: &LocalCache,
) -> Result<Option<BoxStream<'static, Result<Bytes>>>> {
    let size = response
        .content_length()
        .ok_or_else(|| CacheError::Service {
            reason: "cache service omitted Content-Length for streamed object".into(),
        })?;
    let catalog = cache.catalog();
    // This logical reservation name is never published. Concurrent bodies
    // have independent reservation IDs and anonymous file descriptors.
    let path = cache.root().join("responses/.streamed-object");
    let Some(reservation) = catalog.reserve(&path, size).await? else {
        return Ok(None);
    };
    let (file, reservation) = reservation.anonymous_file().await?;
    let mut completed = CompletedBody {
        file,
        _reservation: reservation,
    };
    let mut source = response.into_stream().boxed();
    while let Some(chunk) = source.next().await {
        let chunk = chunk?;
        completed = tokio::task::spawn_blocking(move || {
            completed.file.write_all(&chunk)?;
            Ok::<_, CacheError>(completed)
        })
        .await
        .map_err(join_error)??;
    }
    completed = tokio::task::spawn_blocking(move || {
        completed.file.seek(SeekFrom::Start(0))?;
        Ok::<_, CacheError>(completed)
    })
    .await
    .map_err(join_error)??;

    Ok(Some(
        futures_util::stream::unfold(Some(completed), |state| async move {
            let mut completed = state?;
            let result = tokio::task::spawn_blocking(move || {
                let mut buffer = vec![0; READ_BYTES];
                let read = completed.file.read(&mut buffer)?;
                buffer.truncate(read);
                Ok::<_, CacheError>((Bytes::from(buffer), completed))
            })
            .await
            .map_err(join_error)
            .and_then(|result| result);
            match result {
                Ok((bytes, _)) if bytes.is_empty() => None,
                Ok((bytes, completed)) => Some((Ok(bytes), Some(completed))),
                Err(error) => Some((Err(error), None)),
            }
        })
        .boxed(),
    ))
}

fn join_error(error: tokio::task::JoinError) -> CacheError {
    CacheError::Io(std::io::Error::other(error))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "completed_body_tests.rs"]
mod tests;
