use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Json,
    body::Body,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use http_body::{Frame, SizeHint};
use tokio::sync::{OwnedSemaphorePermit, TryAcquireError};

use super::Action;
use crate::server::Server;

pub(crate) struct Admission {
    _total: OwnedSemaphorePermit,
    _bulk: Option<OwnedSemaphorePermit>,
    _dataset: Option<OwnedSemaphorePermit>,
}

pub(super) fn acquire(server: &Server, action: Action) -> Result<Admission, TryAcquireError> {
    // A caller cannot opt into metadata priority. Preview is capped at 1 MiB;
    // attribution, history and payload reads each consume bulk capacity even
    // when they join a shared producer.
    let bulk = !matches!(
        action,
        Action::Refs | Action::Tree | Action::Search | Action::FilePreview
    );
    reserve(server, bulk)
}

pub(crate) fn acquire_bulk(server: &Server) -> Result<Admission, TryAcquireError> {
    reserve(server, true)
}

pub(super) async fn acquire_dataset(server: &Server) -> Result<Admission, TryAcquireError> {
    queued(server, QueuedRead::Dataset).await
}

pub(crate) async fn acquire_registry(server: &Server) -> Result<Admission, TryAcquireError> {
    let start = std::time::Instant::now();
    let result = acquire_query(server).await;
    server.metrics.registry_wait(start.elapsed());
    result
}

pub(crate) async fn acquire_query(server: &Server) -> Result<Admission, TryAcquireError> {
    queued(server, QueuedRead::Bulk).await
}

pub(crate) async fn acquire_history(server: &Server) -> Result<Admission, TryAcquireError> {
    queued(server, QueuedRead::SqlHistory).await
}

enum QueuedRead {
    Dataset,
    Bulk,
    SqlHistory,
}

async fn queued(server: &Server, read: QueuedRead) -> Result<Admission, TryAcquireError> {
    // Reserve the dataset share before competing for bulk capacity. A dataset
    // burst leaves slots available for ordinary bulk reads and metadata.
    let queued = async {
        let take = |slots: &Arc<tokio::sync::Semaphore>| slots.clone().acquire_owned();
        let dataset = match read {
            QueuedRead::Dataset => Some(take(&server.dataset_reads).await?),
            _ => None,
        };
        let bulk = match read {
            // The bounded ledger and retained IPC never scan Git or Parquet.
            // Scans can hold every bulk permit for longer than this queue.
            QueuedRead::SqlHistory => None,
            _ => Some(take(&server.bulk_reads).await?),
        };
        let total = take(&server.admission).await?;
        Ok::<_, tokio::sync::AcquireError>(Admission {
            _total: total,
            _bulk: bulk,
            _dataset: dataset,
        })
    };
    tokio::select! {
        biased;
        () = server.cancellation.cancelled() => Err(TryAcquireError::Closed),
        result = tokio::time::timeout(Duration::from_secs(2), queued) => {
            result.map_err(|_| TryAcquireError::NoPermits)?.map_err(|_| TryAcquireError::Closed)
        }
    }
}

/// Admits a listing or metadata read, which never takes bulk capacity.
pub(crate) fn acquire_metadata(server: &Server) -> Result<Admission, TryAcquireError> {
    reserve(server, false)
}

pub(crate) fn busy() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, "1")],
        Json(serde_json::json!({
            "error": {"code":"busy", "message":"The server is busy. Retry shortly"}
        })),
    )
        .into_response()
}

fn reserve(server: &Server, bulk: bool) -> Result<Admission, TryAcquireError> {
    let bulk = bulk
        .then(|| server.bulk_reads.clone().try_acquire_owned())
        .transpose()?;
    let total = server.admission.clone().try_acquire_owned()?;
    Ok(Admission {
        _total: total,
        _bulk: bulk,
        _dataset: None,
    })
}

struct AdmittedBody {
    inner: Body,
    admission: Arc<Admission>,
}

struct AdmittedBytes {
    bytes: Bytes,
    _admission: Arc<Admission>,
}

impl AsRef<[u8]> for AdmittedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl http_body::Body for AdmittedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_frame(cx).map(|frame| {
            frame.map(|result| {
                result.map(|frame| {
                    frame.map_data(|bytes| {
                        Bytes::from_owner(AdmittedBytes {
                            bytes,
                            _admission: this.admission.clone(),
                        })
                    })
                })
            })
        })
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
}

pub(crate) fn retain(response: Response, admission: Admission) -> Response {
    let (parts, inner) = response.into_parts();
    Response::from_parts(
        parts,
        Body::new(AdmittedBody {
            inner,
            admission: Arc::new(admission),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    fn server() -> Server {
        Server::for_test(
            std::collections::BTreeMap::<(String, String), crate::repository::Repository>::new()
                .into(),
            crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
            1,
        )
    }

    #[tokio::test]
    async fn bulk_readers_leave_four_metadata_slots_and_transport_owns_permits() {
        let server = server();
        let bulk = (0..12)
            .map(|_| acquire(&server, Action::Blame).unwrap())
            .collect::<Vec<_>>();
        assert!(acquire(&server, Action::Blame).is_err());
        let metadata = (0..4)
            .map(|_| acquire(&server, Action::FilePreview).unwrap())
            .collect::<Vec<_>>();
        assert!(acquire(&server, Action::Refs).is_err());
        drop(metadata);
        drop(bulk);
        let response = retain(
            Response::new(Body::from("payload")),
            acquire(&server, Action::Blob).unwrap(),
        );
        let mut body = response.into_body();
        let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let slice = bytes.slice(1..2);
        drop(body);
        drop(bytes);
        assert_eq!(
            (
                server.admission.available_permits(),
                server.bulk_reads.available_permits()
            ),
            (15, 11)
        );
        drop(slice);
        assert_eq!(
            (
                server.admission.available_permits(),
                server.bulk_reads.available_permits()
            ),
            (16, 12)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn sql_history_respects_total_capacity_timeout_and_shutdown() {
        let server = server();
        let held = server.admission.acquire_many(16).await.unwrap();
        assert!(matches!(
            acquire_history(&server).await,
            Err(TryAcquireError::NoPermits)
        ));
        let poll = acquire_history(&server);
        tokio::pin!(poll);
        assert!(futures_util::poll!(&mut poll).is_pending());
        drop(held);
        let permit = poll.await.unwrap();
        assert_eq!(server.admission.available_permits(), 15);
        assert_eq!(server.bulk_reads.available_permits(), 12);
        drop(permit);
        server.cancellation.cancel();
        assert!(matches!(
            acquire_history(&server).await,
            Err(TryAcquireError::Closed)
        ));
    }

    #[tokio::test]
    async fn dataset_burst_reserves_capacity_for_other_bulk_reads() {
        let server = server();
        let mut pages = Vec::new();
        for _ in 0..server.dataset_reads.available_permits() {
            pages.push(acquire_dataset(&server).await.unwrap());
        }
        let waiting = acquire_dataset(&server);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        let ordinary = (0..4)
            .map(|_| acquire_bulk(&server).unwrap())
            .collect::<Vec<_>>();
        let metadata = (0..4)
            .map(|_| acquire_metadata(&server).unwrap())
            .collect::<Vec<_>>();
        drop(pages.pop());
        assert!(waiting.await.is_ok());
        drop((ordinary, metadata, pages));
    }
}
