use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::{Error, ErrorKind, OperationId, OperationOptions, Result};

#[derive(Clone, Copy)]
enum Completion {
    Read,
    #[cfg(any(feature = "publish", feature = "service"))]
    Mutation,
}

pub(crate) struct Operations {
    closed: Mutex<bool>,
    cancellation: CancellationToken,
    tasks: TaskTracker,
    unobserved: Arc<UnobservedFailure>,
}

impl Default for Operations {
    fn default() -> Self {
        Self {
            closed: Mutex::new(false),
            cancellation: CancellationToken::new(),
            tasks: TaskTracker::new(),
            unobserved: Arc::default(),
        }
    }
}

impl Operations {
    #[cfg(any(feature = "publish", feature = "service"))]
    pub(crate) async fn run_mutation<T, F, Fut>(
        &self,
        options: OperationOptions,
        operation: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let options = options.with_owner_deadline()?;
        self.start_with_completion(options, operation, Completion::Mutation)?
            .wait()
            .await
    }

    pub(crate) async fn run<T, F, Fut>(&self, options: OperationOptions, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.start(options, operation)?.wait().await
    }

    pub(crate) fn start<T, F, Fut>(
        &self,
        options: OperationOptions,
        operation: F,
    ) -> Result<OperationTask<T>>
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.start_with_completion(options, operation, Completion::Read)
    }

    fn start_with_completion<T, F, Fut>(
        &self,
        options: OperationOptions,
        operation: F,
        completion: Completion,
    ) -> Result<OperationTask<T>>
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let id = OperationId::allocate()?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|source| {
            Error::with_source(
                ErrorKind::InvalidInput,
                "a Tokio runtime is required",
                source,
            )
            .with_operation(id)
        })?;
        let cancellation = self.cancellation.child_token();
        let caller_cancellation = options.cancellation.token().clone();
        let deadline = options.deadline;
        let (send, receive) = oneshot::channel();
        let progress = options.progress.clone();
        let worker_cancellation = cancellation.clone();
        let unobserved = self.unobserved.clone();
        {
            let closed = self.closed.lock().map_err(|_| {
                Error::new(ErrorKind::Io, "operation admission is unavailable").with_operation(id)
            })?;
            if *closed {
                return Err(Error::new(ErrorKind::Cancelled, "client is closed").with_operation(id));
            }
            // Registration and admission closure share this lock. Close cannot
            // observe an empty tracker while an admitted worker is unregistered.
            self.tasks.spawn_on(
                async move {
                    let result = execute(id, options, worker_cancellation, operation, completion)
                        .await
                        .map_err(|error| error.with_operation(id));
                    if let Err(result) = send.send(result) {
                        unobserved.record(result);
                    }
                },
                &runtime,
            );
        }
        Ok(OperationTask {
            id,
            progress,
            receive,
            cancellation,
            caller_cancellation,
            deadline,
            unobserved: self.unobserved.clone(),
        })
    }

    pub(crate) async fn drain(&self) {
        {
            let mut closed = self
                .closed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *closed = true;
            self.cancellation.cancel();
            self.tasks.close();
        }
        self.tasks.wait().await;
    }

    pub(crate) fn take_failure(&self) -> Result<()> {
        self.unobserved.take().map_or(Ok(()), Err)
    }
}

async fn execute<T, F, Fut>(
    id: OperationId,
    options: OperationOptions,
    cancellation: CancellationToken,
    operation: F,
    completion: Completion,
) -> Result<T>
where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let caller = options.cancellation.token();
    if caller.is_cancelled() || cancellation.is_cancelled() {
        return Err(Error::new(
            ErrorKind::Cancelled,
            "operation cancelled before starting",
        ));
    }
    if options
        .deadline
        .is_some_and(|deadline| deadline <= std::time::Instant::now())
    {
        return Err(Error::new(
            ErrorKind::Timeout,
            "operation deadline expired before starting",
        ));
    }
    if let Some(progress) = &options.progress {
        progress.emit(id, crate::ProgressUpdate::Started);
    }
    let worker = operation(cancellation.clone());
    tokio::pin!(worker);
    let expired = tokio::select! {
        biased;
        () = caller.cancelled() => false,
        () = cancellation.cancelled() => false,
        () = wait_deadline(options.deadline) => true,
        result = &mut worker => return result,
    };
    if let Some(progress) = &options.progress {
        progress.emit(id, crate::ProgressUpdate::Cancelling);
    }
    cancellation.cancel();
    // Cancellation requests cleanup; it never drops the worker future that owns
    // sessions. Terminal results are returned only after that cleanup completes.
    let result = worker.await;
    let kind = if expired {
        ErrorKind::Timeout
    } else {
        ErrorKind::Cancelled
    };
    match result {
        Ok(value) if !expired => Ok(value),
        Ok(value)
            if match completion {
                Completion::Read => false,
                #[cfg(any(feature = "publish", feature = "service"))]
                Completion::Mutation => true,
            } =>
        {
            // Only mutation workers enter this mode: their result records durable
            // evidence, which a later deadline cannot turn into a failed write.
            Ok(value)
        }
        Ok(_) => Err(Error::new(kind, "operation interrupted")),
        Err(error) if expired && error.kind() == ErrorKind::Cancelled => {
            Err(error.with_deadline_kind())
        }
        Err(error) => Err(error),
    }
}

async fn wait_deadline(deadline: Option<std::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

#[derive(Default)]
struct UnobservedFailure(Mutex<Option<Error>>);

impl UnobservedFailure {
    fn record<T>(&self, result: Result<T>) {
        let Err(error) = result else { return };
        if error.kind() == ErrorKind::Cancelled && error.cleanup_error().is_none() {
            return;
        }
        // Retain one diagnostic regardless of abandoned operation count. Normal
        // drop cancellation is expected; a cleanup failure must remain visible.
        let mut first = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if first.is_none() {
            *first = Some(error);
        }
    }

    fn take(&self) -> Option<Error> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

pub(crate) struct OperationTask<T> {
    progress: Option<crate::Progress>,
    id: OperationId,
    receive: oneshot::Receiver<Result<T>>,
    unobserved: Arc<UnobservedFailure>,
    cancellation: CancellationToken,
    caller_cancellation: CancellationToken,
    deadline: Option<std::time::Instant>,
}

impl<T> OperationTask<T> {
    pub(crate) fn progress(&self) -> Option<crate::Progress> {
        self.progress.clone()
    }

    pub(crate) fn id(&self) -> OperationId {
        self.id
    }

    pub(crate) fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub(crate) fn caller_is_cancelled(&self) -> bool {
        self.caller_cancellation.is_cancelled()
    }

    pub(crate) async fn delivery_interruption(&self) -> Error {
        tokio::select! {
            biased;
            () = wait_deadline(self.deadline) => Error::new(ErrorKind::Timeout, "stream deadline expired"),
            () = self.caller_cancellation.cancelled() => Error::new(ErrorKind::Cancelled, "stream was cancelled"),
            () = self.cancellation.cancelled() => Error::new(ErrorKind::Cancelled, "stream was cancelled"),
        }
    }

    pub(crate) async fn wait(&mut self) -> Result<T> {
        (&mut self.receive).await.map_err(|source| {
            Error::with_source(ErrorKind::Io, "operation ended without a result", source)
                .with_operation(self.id)
        })?
    }
}

impl<T> Drop for OperationTask<T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
        // Closing first makes every racing send either fail back to the worker
        // or remain available here; a completed but unread result cannot vanish.
        self.receive.close();
        if let Ok(result) = self.receive.try_recv() {
            self.unobserved.record(result);
        }
    }
}

impl Drop for Operations {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
