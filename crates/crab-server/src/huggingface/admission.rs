//! A process-wide reservation for buffered Hub writes.

use std::{error::Error as _, sync::Arc, time::Duration};

use axum::{
    body::{Bytes, to_bytes},
    extract::Request,
    http::{StatusCode, header},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::HubError;
use crate::server::Server;

const MIB: usize = 1024 * 1024;
// Decoding can hold the original body and new buffers. Rebuilding can also
// hold a staged xorb and the chunker's working data after the body is freed.
const BUFFER_COPIES: usize = 3;
const MAX_STAGING_WORKING_MIB: usize = 24;
const COMMIT_WORKING_MIB: usize = 160;
const BODY_BUDGET: Duration = Duration::from_secs(300);

pub(crate) struct WriteAdmission {
    budget_mib: usize,
    available: Arc<Semaphore>,
}

impl WriteAdmission {
    pub(crate) fn new(budget_mib: usize) -> Self {
        Self {
            budget_mib,
            available: Arc::new(Semaphore::new(budget_mib)),
        }
    }

    pub(crate) fn bytes(&self) -> (usize, usize) {
        let reserved = self.budget_mib - self.available.available_permits();
        (self.budget_mib * MIB, reserved * MIB)
    }

    pub(super) async fn read(
        &self,
        server: &Server,
        operation: &'static str,
        request: Request,
        maximum: usize,
    ) -> Result<(Arc<OwnedSemaphorePermit>, Bytes), HubError> {
        let working = if operation == "commit" {
            COMMIT_WORKING_MIB
        } else {
            MAX_STAGING_WORKING_MIB
        };
        let maximum = maximum.min(self.budget_mib.saturating_sub(working) / BUFFER_COPIES * MIB);
        let declared = request
            .headers()
            .get(header::CONTENT_LENGTH)
            .map(|length| length.to_str().ok()?.parse::<usize>().ok())
            .unwrap_or(Some(maximum))
            .ok_or_else(|| HubError::bad_request("The content length is invalid"))?;
        let too_large = || {
            HubError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("This node accepts up to {maximum} bytes for this Hub request"),
            )
        };
        if declared > maximum {
            return Err(too_large());
        }
        let weight = working + declared.div_ceil(MIB) * BUFFER_COPIES;
        let permit = self
            .available
            .clone()
            .try_acquire_many_owned(weight as u32)
            .map_err(|_| {
                server.metrics.record_transfer_admission_rejection(false);
                tracing::debug!(
                    operation,
                    reserved_mib = weight,
                    free_mib = self.available.available_permits(),
                    "Hugging Face write admission is busy"
                );
                HubError::unavailable()
            })?;
        let body = tokio::select! {
            () = server.cancellation.cancelled() => return Err(HubError::unavailable()),
            result = tokio::time::timeout(BODY_BUDGET, to_bytes(request.into_body(), declared)) => {
                result.map_err(|_| HubError::new(StatusCode::REQUEST_TIMEOUT, "Timed out receiving the Hub request"))?
            }
        };
        let body = body.map_err(|error| {
            if error
                .source()
                .is_some_and(|cause| cause.is::<http_body_util::LengthLimitError>())
            {
                too_large()
            } else {
                HubError::bad_request("The Hub request body could not be read")
            }
        })?;
        Ok((Arc::new(permit), body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[tokio::test]
    async fn capacity_refuses_an_unread_body_and_reopens_when_the_reservation_drops() {
        let harness = crate::tests::http::Harness::with_ci_key("hub-admission").await;
        let budget = WriteAdmission::new(COMMIT_WORKING_MIB + BUFFER_COPIES);
        let request = |body| {
            Request::builder()
                .header(header::CONTENT_LENGTH, 1)
                .body(body)
                .unwrap()
        };
        let (held, _) = budget
            .read(&harness.server, "commit", request(Body::from("x")), MIB)
            .await
            .unwrap();
        assert_eq!(budget.bytes().0, budget.bytes().1);
        let unread = futures_util::stream::poll_fn(
            |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
                panic!("a rejected request must not poll its body");
            },
        );
        let error = budget
            .read(
                &harness.server,
                "commit",
                request(Body::from_stream(unread)),
                MIB,
            )
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        drop(held);
        assert_eq!(budget.bytes().1, 0);
        assert!(
            budget
                .read(&harness.server, "commit", request(Body::from("y")), MIB)
                .await
                .is_ok()
        );
        harness.close().await;
    }
}
