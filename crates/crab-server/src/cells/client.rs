use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use cellar::sdk::{IngressHandle, IngressResponse};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Address, Error, Result,
    application::{self, Mutation, MutationIdentity, Read},
    loaded::{Publications, Publishing},
    timing::{self, CommandTiming},
};
pub(super) const REQUEST_BUDGET: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct CellClient {
    // Keep the SDK's recursive runtime graph inside this transport boundary;
    // HTTP handlers only need its bounded admission and cancellation contract.
    ingress: Arc<dyn Ingress>,
    publications: Arc<Publications>,
    #[cfg(test)]
    commands: Arc<std::sync::atomic::AtomicUsize>,
}

trait Ingress: Send + Sync {
    fn close_admission(&self);

    fn is_closed(&self) -> bool;

    fn call(&self, request: Request<Body>)
    -> Pin<Box<dyn Future<Output = IngressResponse> + Send>>;
}

impl Ingress for IngressHandle {
    fn close_admission(&self) {
        IngressHandle::close_admission(self);
    }

    fn is_closed(&self) -> bool {
        IngressHandle::is_closed(self)
    }

    fn call(
        &self,
        request: Request<Body>,
    ) -> Pin<Box<dyn Future<Output = IngressResponse> + Send>> {
        // The SDK admits synchronously. Box its returned future so dropping it
        // still cancels the accepted call, even before its first poll.
        Box::pin(IngressHandle::call(self, request))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Receipt {
    pub target: Address,
    pub revision: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Committed<T> {
    pub output: T,
    pub receipt: Receipt,
}

pub(crate) struct Observed<T> {
    pub output: T,
    pub receipt: Receipt,
}

pub(crate) struct RepositoryCell {
    pub target: Uuid,
    pub client: CellClient,
}

enum Delivery {
    Once,
    Mutation(MutationIdentity),
    Snapshot,
}

impl CellClient {
    pub(crate) fn new(ingress: IngressHandle, publications: Arc<Publications>) -> Self {
        Self {
            ingress: Arc::new(ingress),
            publications,
            #[cfg(test)]
            commands: Arc::default(),
        }
    }

    pub(crate) fn repository(&self, repository: Uuid) -> Result<RepositoryCell> {
        if self.ingress.is_closed() {
            return Err(Error::Unavailable);
        }
        Ok(RepositoryCell {
            target: repository,
            client: self.clone(),
        })
    }

    /// Keeps the Cell of a repository loaded from its next request until the
    /// returned guard is dropped, unless too many others are kept already.
    pub(crate) fn publishing(&self, repository: Uuid) -> Option<Publishing> {
        self.publications.enter(repository)
    }

    pub(crate) async fn verify_repositories(&self, repositories: Vec<Uuid>) -> crate::Result<()> {
        let total = repositories.len();
        for (index, repository) in repositories.into_iter().enumerate() {
            let started = std::time::Instant::now();
            tracing::info!(event = "cell_verification", %repository, completed = index, total, phase = "checking", "verifying repository Cell");
            // Cellar restore is a sequence of bounded store requests whose total
            // scales with the replica. Startup must allow its native recovery
            // budget rather than cancel a healthy cold restore as a UI request.
            match self
                .query_with_budget::<super::repository::GetRepositoryLifecycle>(
                    Address::Repository(repository),
                    None,
                    (),
                    cellar::sdk::RuntimePolicy::default().handler_budget,
                )
                .await
            {
                Ok(state) => {
                    tracing::info!(event = "cell_verification", %repository, completed = index + 1, total, elapsed_ms = started.elapsed().as_millis(), revision = state.receipt.revision, phase = "verified", "repository Cell verified")
                }
                Err(source) => {
                    tracing::warn!(event = "cell_verification", %repository, completed = index, total, elapsed_ms = started.elapsed().as_millis(), error = ?source, phase = "failed", "repository Cell verification failed; inspect Cellar restore and output-gate timing");
                    return Err(crate::Error::CellVerification { repository, source });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn close_admission(&self) {
        self.ingress.close_admission();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.ingress.is_closed()
    }

    pub(crate) async fn initialize(&self, target: impl Into<Address>) -> Result<()> {
        self.call(
            target.into(),
            application::INITIALIZE,
            Delivery::Once,
            (),
            None,
            REQUEST_BUDGET,
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn repository_owner(&self, id: Uuid) -> Result<application::OwnerProof> {
        let (reply, _) = self
            .call(
                Address::Repository(id),
                application::REPOSITORY_OWNER,
                Delivery::Once,
                (),
                None,
                REQUEST_BUDGET,
            )
            .await?;
        Ok(serde_json::from_value(reply.output)?)
    }

    #[cfg(test)]
    pub(crate) fn command_count(&self) -> usize {
        self.commands.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) async fn command<C: Mutation>(
        &self,
        target: impl Into<Address>,
        identity: MutationIdentity,
        input: C::Input,
    ) -> Result<Committed<C::Output>> {
        Ok(self.timed_command::<C>(target, identity, input).await?.0)
    }

    pub(crate) async fn timed_command<C: Mutation>(
        &self,
        target: impl Into<Address>,
        identity: MutationIdentity,
        input: C::Input,
    ) -> Result<(Committed<C::Output>, CommandTiming)> {
        let target = target.into();
        if target.class() != C::CLASS {
            return Err(Error::Invalid("command belongs to another Cell authority"));
        }
        #[cfg(test)]
        self.commands
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (reply, timing) = self
            .call(
                target,
                C::ID,
                Delivery::Mutation(identity),
                input,
                None,
                REQUEST_BUDGET,
            )
            .await?;
        let output = serde_json::from_value(reply.output)?;
        Ok((
            Committed {
                output,
                receipt: Receipt {
                    target,
                    revision: reply.revision,
                },
            },
            timing,
        ))
    }

    pub(crate) async fn query<Q: Read>(
        &self,
        target: impl Into<Address>,
        minimum: Option<Receipt>,
        input: Q::Input,
    ) -> Result<Observed<Q::Output>> {
        self.query_with_budget::<Q>(target.into(), minimum, input, REQUEST_BUDGET)
            .await
    }

    async fn query_with_budget<Q: Read>(
        &self,
        target: Address,
        minimum: Option<Receipt>,
        input: Q::Input,
        budget: Duration,
    ) -> Result<Observed<Q::Output>> {
        if target.class() != Q::CLASS {
            return Err(Error::Invalid("query belongs to another Cell authority"));
        }
        if minimum.is_some_and(|receipt| receipt.target != target) {
            return Err(Error::Invalid("read receipt belongs to another Cell"));
        }
        let (reply, _) = self
            .call(
                target,
                Q::ID,
                if Q::RETRY_UNAVAILABLE {
                    Delivery::Snapshot
                } else {
                    Delivery::Once
                },
                input,
                minimum.map(|receipt| receipt.revision),
                budget,
            )
            .await?;
        let output = serde_json::from_value(reply.output)?;
        Ok(Observed {
            output,
            receipt: Receipt {
                target,
                revision: reply.revision,
            },
        })
    }

    async fn call(
        &self,
        target: Address,
        operation: u32,
        delivery: Delivery,
        input: impl Serialize,
        minimum: Option<u64>,
        budget: Duration,
    ) -> Result<(application::Reply, CommandTiming)> {
        let mutation = match delivery {
            Delivery::Mutation(identity) => Some(identity),
            _ => None,
        };
        let request = application::Request {
            target,
            operation,
            mutation,
            input: serde_json::to_value(input)?,
            minimum,
        };
        let bytes = bytes::Bytes::from(serde_json::to_vec(&request)?);
        if bytes.len() > 4 * 1024 * 1024 {
            return Err(Error::Invalid("Cell request exceeds its byte limit"));
        }
        let result = tokio::time::timeout(budget, async {
            let mut first = true;
            loop {
                let request = Request::post(format!("http://crab{}", target.path()))
                    .header("content-type", "application/json")
                    .body(Body::from(bytes.clone()))
                    .map_err(Error::sdk)?;
                let start = timing::mark();
                let response = self.ingress.call(request).await;
                let timing = CommandTiming::read(start, response.headers()).unwrap_or_default();
                let status = response.status();
                let headers = response.headers();
                let overloaded = headers.contains_key("x-cellar-overload");
                let retry_after = headers.contains_key(axum::http::header::RETRY_AFTER);
                let bytes = axum::body::to_bytes(Body::new(response.into_body()), 2 * 1024 * 1024)
                    .await
                    .map_err(Error::sdk)?;
                let result = match status {
                    StatusCode::OK => Ok((serde_json::from_slice(&bytes)?, timing)),
                    StatusCode::CONFLICT => Err(Error::RequestConflict),
                    StatusCode::FORBIDDEN => Err(Error::AccessDenied),
                    StatusCode::GONE => Err(Error::Expired),
                    StatusCode::PRECONDITION_FAILED => Err(Error::StaleRead),
                    StatusCode::PRECONDITION_REQUIRED => Err(Error::NotInitialized),
                    StatusCode::FAILED_DEPENDENCY => Err(Error::IndexUnavailable),
                    StatusCode::INSUFFICIENT_STORAGE => Err(Error::XetIndexFull),
                    StatusCode::LOCKED => Err(Error::SchemaUnavailable),
                    StatusCode::RANGE_NOT_SATISFIABLE => Err(Error::StaleSearch),
                    StatusCode::BAD_REQUEST => Err(Error::Invalid("Cell rejected the request")),
                    StatusCode::UNPROCESSABLE_ENTITY => Err(Error::AttachmentUnavailable),
                    _ => {
                        // The upstream body may contain operator or repository data.
                        // Identify the failed hop without exposing it or the payload.
                        tracing::warn!(
                            event = "cell_ingress_unavailable",
                            class = target.class(),
                            operation,
                            status = status.as_u16(),
                            elapsed_ms = (timing::mark() - start) / 1_000_000,
                            overloaded,
                            retry_after,
                            replay = !first,
                            "Cell ingress unavailable"
                        );
                        Err(Error::Unavailable)
                    }
                };
                if !first || !matches!(result, Err(Error::Unavailable)) || self.ingress.is_closed()
                {
                    return result;
                }
                match delivery {
                    // The atomic receipt protects a mutation whose reply was lost.
                    Delivery::Mutation(_) => {}
                    // Let a recovering owner settle. A 500 comes from work that
                    // Cellar does before the handler: a checkpoint can hold the
                    // database lock then. Explicit admission refusals must reach
                    // the caller without adding load to a saturated node.
                    Delivery::Snapshot
                        if matches!(
                            status,
                            StatusCode::SERVICE_UNAVAILABLE | StatusCode::INTERNAL_SERVER_ERROR
                        ) && !overloaded
                            && !retry_after =>
                    {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        if self.ingress.is_closed() {
                            return result;
                        }
                    }
                    _ => return result,
                }
                first = false;
            }
        })
        .await;
        match result {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(
                error @ (Error::XetIndexFull
                | Error::RequestConflict
                | Error::Expired
                | Error::AccessDenied
                | Error::Invalid(_)
                | Error::AttachmentUnavailable
                | Error::SchemaUnavailable
                | Error::NotInitialized
                | Error::IndexUnavailable
                | Error::StaleSearch),
            )) => Err(error),
            Ok(Err(source)) if mutation.is_some() => Err(Error::Pending {
                source: Box::new(source),
            }),
            Err(source) if mutation.is_some() => Err(Error::Pending {
                source: Box::new(source),
            }),
            Ok(Err(error)) => Err(error),
            Err(error) => Err(Error::sdk(error)),
        }
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
