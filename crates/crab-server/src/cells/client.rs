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
    timing::{self, CommandTiming},
};
pub(super) const REQUEST_BUDGET: Duration = Duration::from_secs(30);
const OWNER_POLL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct CellClient {
    // Keep the SDK's recursive runtime graph inside this transport boundary;
    // HTTP handlers only need its bounded admission and cancellation contract.
    ingress: Arc<dyn Ingress>,
    owner: Arc<application::LocalOwner>,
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

impl CellClient {
    pub(crate) fn new(ingress: IngressHandle, owner: Arc<application::LocalOwner>) -> Self {
        Self {
            ingress: Arc::new(ingress),
            owner,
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

    /// Prove that this node can reach the Cell of every repository.
    ///
    /// A stopped node keeps its repositories until its lease expires. `patience`
    /// bounds the wait for a repository whose owner cannot be reached.
    pub(crate) async fn verify_repositories(
        &self,
        repositories: Vec<Uuid>,
        patience: Duration,
    ) -> crate::Result<()> {
        let total = repositories.len();
        for (index, repository) in repositories.into_iter().enumerate() {
            let started = std::time::Instant::now();
            tracing::info!(event = "cell_verification", %repository, completed = index, total, phase = "checking", "verifying repository Cell");
            let state = loop {
                // Cellar restore is a sequence of bounded store requests whose total
                // scales with the replica. Startup must allow its native recovery
                // budget rather than cancel a healthy cold restore as a UI request.
                let state = self
                    .query_with_budget::<super::repository::GetRepositoryLifecycle>(
                        Address::Repository(repository),
                        None,
                        (),
                        cellar::sdk::RuntimePolicy::default().handler_budget,
                    )
                    .await;
                if !matches!(state, Err(Error::Unavailable)) || started.elapsed() >= patience {
                    break state;
                }
                tracing::info!(event = "cell_verification", %repository, completed = index, total, phase = "waiting", "repository Cell has no reachable owner yet");
                tokio::time::sleep(OWNER_POLL).await;
            };
            match state {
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
            None,
            (),
            None,
            REQUEST_BUDGET,
        )
        .await?;
        Ok(())
    }

    /// Prove which node owns a repository now.
    ///
    /// An owner in this process answers at once. The answer of another node
    /// also waits until the newest commit of the repository's Cell is durable.
    pub(crate) async fn repository_owner(&self, id: Uuid) -> Result<application::OwnerProof> {
        let mut lookup = self.owner.lookup();
        let reply = self.call(
            Address::Repository(id),
            application::REPOSITORY_OWNER,
            None,
            lookup.id,
            None,
            REQUEST_BUDGET,
        );
        tokio::select! {
            biased;
            Ok(proof) = &mut lookup.proof => Ok(proof),
            reply = reply => Ok(serde_json::from_value(reply?.0.output)?),
        }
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
            .call(target, C::ID, Some(identity), input, None, REQUEST_BUDGET)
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
                None,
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
        mutation: Option<MutationIdentity>,
        input: impl Serialize,
        minimum: Option<u64>,
        budget: Duration,
    ) -> Result<(application::Reply, CommandTiming)> {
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
        let attempt = || async {
            let request = Request::post(format!("http://crab{}", target.path()))
                .header("content-type", "application/json")
                .body(Body::from(bytes.clone()))
                .map_err(Error::sdk)?;
            let start = timing::mark();
            let response = self.ingress.call(request).await;
            let timing = CommandTiming::read(start, response.headers()).unwrap_or_default();
            let status = response.status();
            let bytes = axum::body::to_bytes(Body::new(response.into_body()), 2 * 1024 * 1024)
                .await
                .map_err(Error::sdk)?;
            match status {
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
                _ => Err(Error::Unavailable),
            }
        };
        let result = tokio::time::timeout(budget, async {
            let result = attempt().await;
            // Cellar cannot replay ambiguous peer failures. Crab's atomic receipt
            // permits one identical mutation retry, within the original deadline,
            // without duplicating a write whose response was lost during handoff.
            if matches!(result, Err(Error::Unavailable))
                && mutation.is_some()
                && !self.ingress.is_closed()
            {
                return attempt().await;
            }
            result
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
