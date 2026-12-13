#[cfg(all(feature = "files", feature = "service"))]
use crab_coordination::read_retention_runtime::RetainedRead;

use crate::runtime::OperationTask;
use crate::{Error, ErrorKind, Result};
use tokio::sync::mpsc;

pub(crate) enum End {
    Complete,
    Cancelled,
}

pub(crate) struct StreamReceiver<T> {
    progress: Option<crate::Progress>,
    delivered_bytes: u64,
    delivered_items: u64,
    pub(crate) id: crate::OperationId,
    entries: mpsc::Receiver<T>,
    pending: Option<T>,
    task: Option<OperationTask<End>>,
    read_authority: Option<crab_storage::Store>,
    #[cfg(all(feature = "files", feature = "service"))]
    retention: Option<RetainedRead>,
}

impl<T> StreamReceiver<T> {
    pub(crate) fn new(
        entries: mpsc::Receiver<T>,
        task: OperationTask<End>,
        read_authority: Option<crab_storage::Store>,
        #[cfg(all(feature = "files", feature = "service"))] retention: Option<RetainedRead>,
    ) -> Self {
        Self {
            progress: task.progress(),
            delivered_bytes: 0,
            delivered_items: 0,
            id: task.id(),
            entries,
            pending: None,
            task: Some(task),
            read_authority,
            #[cfg(all(feature = "files", feature = "service"))]
            retention,
        }
    }

    pub(crate) fn delivered(&mut self, bytes: usize) {
        if let Some(progress) = &self.progress {
            self.delivered_bytes = self.delivered_bytes.saturating_add(bytes as u64);
            self.delivered_items = self.delivered_items.saturating_add(1);
            progress.emit(
                self.id,
                crate::ProgressUpdate::Delivered {
                    bytes: self.delivered_bytes,
                    items: self.delivered_items,
                },
            );
        }
    }

    /// Receive the next entry; EOF is returned only after operation finalization.
    pub async fn next(&mut self) -> Result<Option<T>> {
        let Some(task) = self.task.as_ref() else {
            return Ok(None);
        };
        if task.caller_is_cancelled() {
            return self.finish_cancellation().await;
        }
        let receive = async {
            if self.pending.is_none() {
                self.pending = self.entries.recv().await;
            }
            if let (Some(_), Some(store)) = (&self.pending, &self.read_authority) {
                // Keep the frame if the caller drops this wait during refresh.
                tokio::select! {
                    biased;
                    error = task.delivery_interruption() => return Err(error),
                    result = store.check_read_authority() => {
                        result.map_err(|source| crate::remote_error::read_error(source.into()))?;
                    }
                }
            }
            Ok(())
        };
        #[cfg(all(feature = "files", feature = "service"))]
        let result = match &self.retention {
            Some(retention) => receive_retained(receive, retention).await,
            None => receive.await,
        };
        #[cfg(not(all(feature = "files", feature = "service")))]
        let result = receive.await;
        if let Err(error) = result {
            let error = error.with_operation(self.id);
            return Err(match self.close().await {
                Ok(()) => error,
                Err(cleanup) => error.with_cleanup(cleanup),
            });
        }
        if self
            .task
            .as_ref()
            .is_some_and(OperationTask::caller_is_cancelled)
        {
            return self.finish_cancellation().await;
        }
        if let Some(entry) = self.pending.take() {
            return Ok(Some(entry));
        }
        let Some(task) = self.task.as_mut() else {
            return Ok(None);
        };
        let result = task.wait().await;
        let cancelled = task.caller_is_cancelled();
        self.clear();
        if cancelled {
            result?;
            return Err(self.cancellation_error());
        }
        match result? {
            End::Complete => Ok(None),
            End::Cancelled => Err(self.cancellation_error()),
        }
    }

    async fn finish_cancellation(&mut self) -> Result<Option<T>> {
        self.close().await?;
        Err(self.cancellation_error())
    }

    fn cancellation_error(&self) -> Error {
        Error::new(ErrorKind::Cancelled, "stream was cancelled").with_operation(self.id)
    }

    fn clear(&mut self) {
        self.task = None;
        self.pending = None;
        self.read_authority = None;
        #[cfg(all(feature = "files", feature = "service"))]
        {
            self.retention = None;
        }
    }

    /// Stop traversal and wait for session close without verifying unread entries.
    pub async fn close(&mut self) -> Result<()> {
        self.entries.close();
        let result = if let Some(task) = self.task.as_mut() {
            task.cancel();
            task.wait().await.map(|_| ())
        } else {
            Ok(())
        };
        self.clear();
        while self.entries.try_recv().is_ok() {}
        result
    }
}

#[cfg(all(feature = "files", feature = "service"))]
async fn receive_retained(
    receive: impl Future<Output = Result<()>>,
    retention: &RetainedRead,
) -> Result<()> {
    let retention_error = |source: crab_coordination::CoordinationError| {
        crate::remote_error::read_error(source.into())
    };
    let pin = retention.pin().map_err(retention_error)?;
    let result = tokio::select! {
        biased;
        () = pin.cancellation().cancelled() => Ok(()),
        result = receive => result,
    };
    // A queued frame may have been verified before the consumer stalled.
    // Check the claim at delivery and drop the pin before draining on failure.
    pin.ensure_valid().map_err(retention_error)?;
    result
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
