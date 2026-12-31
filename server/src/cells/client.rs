use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use cellule::sdk::{IngressHandle, IngressResponse};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Address, Error, OperationId, Result,
    application::{self, Mutation, MutationIdentity, Read},
    catalog::transaction::ReadView,
    loaded::{Publications, Publishing},
    quorum::Queries,
    recent::Recent,
    timing::{self, CommandTiming},
};
pub(super) const REQUEST_BUDGET: Duration = Duration::from_secs(30);
const OWNER_POLL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct CellClient {
    pub(crate) durability: crate::CellDurabilityMode,
    queries: Option<Arc<Queries>>,
    // Keep the SDK's recursive runtime graph inside this transport boundary;
    // HTTP handlers only need its bounded admission and cancellation contract.
    ingress: Arc<dyn Ingress>,
    publications: Arc<Publications>,
    owner: Arc<application::LocalOwner>,
    recent: Arc<Recent>,
    registry_reads: Arc<RegistryReads>,
    #[cfg(test)]
    sent: Arc<std::sync::Mutex<Vec<Sent>>>,
    /// Operation whose requests wait.
    #[cfg(test)]
    held: tokio::sync::watch::Sender<Option<u32>>,
}

// Serialize reads for one Cell, without making unrelated registries wait
// behind a long activity query. A waiter owns its queue even on cancellation.
#[derive(Default)]
struct RegistryReads {
    retries: AtomicU64,
    catalog: Arc<Mutex<()>>,
    registries: std::sync::Mutex<HashMap<Uuid, Weak<Mutex<()>>>>,
}

impl RegistryReads {
    fn queue(&self, target: Address) -> Option<Arc<Mutex<()>>> {
        let id = match target {
            Address::PackageRegistryCatalog => return Some(Arc::clone(&self.catalog)),
            Address::PackageRegistry(id) => id,
            _ => return None,
        };
        let mut queues = self
            .registries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(queue) = queues.get(&id).and_then(Weak::upgrade) {
            return Some(queue);
        }
        // Keep only active queues, so visiting new IDs never accumulates
        // a permanent entry per registry on the node.
        queues.retain(|_, queue| queue.strong_count() > 0);
        let queue = Arc::default();
        queues.insert(id, Arc::downgrade(&queue));
        Some(queue)
    }
}

/// One request that a [`CellClient`] sent. An answer from memory sends none.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sent {
    pub target: Address,
    pub operation: u32,
    pub is_mutation: bool,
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
    pub(crate) fn agent_wakes(
        &self,
        server: &Arc<crate::server::Server>,
    ) -> tokio::sync::broadcast::Receiver<super::agents::Wake> {
        // Cleanup must outlive profile removal and must not keep the server alive.
        let _ = self.owner.agent_server.set(Arc::downgrade(server));
        self.owner.agent_wakes.subscribe()
    }

    pub(super) fn new(
        ingress: IngressHandle,
        owner: Arc<application::LocalOwner>,
        publications: Arc<Publications>,
        durability: crate::CellDurabilityMode,
        queries: Option<Arc<Queries>>,
    ) -> Self {
        Self {
            durability,
            queries,
            ingress: Arc::new(ingress),
            publications,
            owner,
            recent: Arc::default(),
            registry_reads: Arc::default(),
            #[cfg(test)]
            sent: Arc::default(),
            #[cfg(test)]
            held: Default::default(),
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

    /// Cancelled once Cellar unloads the Cell of a repository that this process owns in
    /// `epoch`. Nothing if the Cell is not loaded here in that epoch.
    pub(crate) fn unloaded(&self, repository: Uuid, epoch: u64) -> Option<CancellationToken> {
        self.owner.loaded.unloaded(repository, epoch)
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
                        cellule::sdk::RuntimePolicy::default().handler_budget,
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

    pub(crate) fn registry_retries(&self) -> u64 {
        self.registry_reads.retries.load(Ordering::Relaxed)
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

    /// Prove which node owns a repository now.
    ///
    /// An ordinary local owner can answer immediately. Raft owners and remote
    /// owners wait until the newest commit of the repository's Cell is durable.
    pub(crate) async fn repository_owner(&self, id: Uuid) -> Result<application::OwnerProof> {
        // Only ordinary Cells can answer through the process-local shortcut.
        // Quorum lookups share a durable proof with identical waiting requests.
        let quorum = self.durability == crate::CellDurabilityMode::Quorum;
        let mut lookup = (!quorum).then(|| self.owner.lookup());
        let reply = self.call(
            Address::Repository(id),
            application::REPOSITORY_OWNER,
            Delivery::Once,
            lookup.as_ref().map(|lookup| lookup.id),
            None,
            REQUEST_BUDGET,
        );
        let reply = match &mut lookup {
            Some(lookup) => tokio::select! {
                biased;
                Ok(proof) = &mut lookup.proof => return Ok(proof),
                reply = reply => reply?,
            },
            None => reply.await?,
        };
        Ok(serde_json::from_value(reply.0.output)?)
    }

    /// Requests that this client has sent so far.
    #[cfg(test)]
    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    /// Stop requests for `operation` before they reach a Cell, or let all of them go on.
    #[cfg(test)]
    pub(crate) fn hold(&self, operation: Option<u32>) {
        self.held.send_replace(operation);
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

    #[cfg(test)]
    pub(super) async fn billing_batch(
        &self,
        first: MutationIdentity,
        items: impl Serialize,
    ) -> Result<(application::Reply, CommandTiming)> {
        self.call(
            Address::Billing,
            super::billing::batch::SUBMIT,
            Delivery::Mutation(first),
            items,
            None,
            REQUEST_BUDGET,
        )
        .await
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
        let snapshot = matches!(delivery, Delivery::Snapshot);
        let mutation = match delivery {
            Delivery::Mutation(identity) => Some(identity),
            _ => None,
        };
        let bytes = bytes::Bytes::from(serde_json::to_vec(&application::Request {
            target,
            operation,
            mutation,
            input,
            minimum,
        })?);
        if bytes.len() > crab_server_cell_protocol::MAX_REQUEST_BYTES {
            return Err(Error::Invalid("Cell request exceeds its byte limit"));
        }
        let is_mutation = mutation.is_some();
        // Every future that awaits a Cell would otherwise embed several copies.
        let deliver = |client: Self, bytes| {
            Box::pin(async move {
                #[cfg(test)]
                client.sent.lock().unwrap().push(Sent {
                    target,
                    operation,
                    is_mutation,
                });
                #[cfg(test)]
                {
                    let is_free = |held: &Option<u32>| *held != Some(operation);
                    client.held.subscribe().wait_for(is_free).await.unwrap();
                }
                let started = std::time::Instant::now();
                let result = client
                    .send(target, bytes, is_mutation, snapshot, operation, budget)
                    .await;
                tracing::debug!(
                    class = ?target.class(),
                    operation,
                    is_mutation,
                    elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                    failed = result.is_err(),
                    "Cell request completed"
                );
                result
            })
        };
        if is_mutation || minimum.is_some() {
            return deliver(self.clone(), bytes).await;
        }
        let owner = operation == application::REPOSITORY_OWNER;
        let quorum = self.durability == crate::CellDurabilityMode::Quorum;
        let catalog = matches!(target, Address::Catalog(_)) && operation == ReadView::ID;
        let reply = if !owner && Recent::applies() {
            let ask = || {
                let delivered = deliver(self.clone(), bytes.clone());
                async { Ok(delivered.await?.0) }
            };
            self.recent.answer(bytes.clone(), ask).await?
        } else if catalog || (quorum && (owner || Queries::supports(target, operation))) {
            // Avoid redundant quorum rounds. Close enrollment before dispatch,
            // with queue time inside each caller's deadline.
            let read = self.recent.fresh(bytes.clone(), async {
                Ok(deliver(self.clone(), bytes).await?.0)
            });
            tokio::time::timeout(budget, read)
                .await
                .map_err(Error::sdk)??
        } else {
            return deliver(self.clone(), bytes).await;
        };
        Ok((reply, CommandTiming::default()))
    }

    async fn send(
        &self,
        target: Address,
        bytes: bytes::Bytes,
        is_mutation: bool,
        snapshot: bool,
        operation: u32,
        budget: Duration,
    ) -> Result<(application::Reply, CommandTiming)> {
        let result = tokio::time::timeout(budget, async {
            if !is_mutation
                && let Some(queries) = &self.queries
                && Queries::supports(target, operation)
            {
                if self.ingress.is_closed() {
                    return Err(Error::Unavailable);
                }
                if let Some(reply) = queries.read(target, &bytes, budget).await? {
                    return Ok((reply, CommandTiming::default()));
                }
            }
            let queue = if is_mutation {
                None
            } else {
                self.registry_reads.queue(target)
            };
            let mut first = true;
            loop {
                let request = Request::post(format!("http://crab{}", target.path()))
                    .header("content-type", "application/json")
                    .body(Body::from(bytes.clone()))
                    .map_err(Error::sdk)?;
                // Include queueing in the original deadline. A delayed retry must
                // release its permit so the other readers can make progress.
                let slot = match &queue {
                    Some(queue) => Some(queue.lock().await),
                    None => None,
                };
                let start = timing::mark();
                let response = self.ingress.call(request).await;
                let timing = CommandTiming::read(start, response.headers()).unwrap_or_default();
                let status = response.status();
                let headers = response.headers();
                let overload = headers.get("x-cellule-overload");
                let overloaded = overload.is_some();
                let refused = status == StatusCode::SERVICE_UNAVAILABLE
                    && overload.is_some_and(|value| value == "cell");
                let retry_after = headers.contains_key(axum::http::header::RETRY_AFTER);
                let bytes = axum::body::to_bytes(
                    Body::new(response.into_body()),
                    crab_server_cell_protocol::MAX_RESULT_BYTES,
                )
                .await
                .map_err(Error::sdk)?;
                drop(slot);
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
                // Cellar refuses a full Cell before dispatch. Respect its one-second
                // Retry-After. Actions snapshots keep their narrower retry policy.
                let recovering = snapshot
                    && matches!(
                        status,
                        StatusCode::SERVICE_UNAVAILABLE | StatusCode::INTERNAL_SERVER_ERROR
                    )
                    && !overloaded
                    && !retry_after;
                if recovering || (refused && !snapshot) {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if self.ingress.is_closed() {
                        return result;
                    }
                } else if !is_mutation {
                    // Only a mutation has a receipt for an ambiguous failure.
                    return result;
                }
                if matches!(
                    target,
                    Address::PackageRegistryCatalog | Address::PackageRegistry(_)
                ) {
                    self.registry_reads.retries.fetch_add(1, Ordering::Relaxed);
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
            Ok(Err(source)) if is_mutation => Err(Error::Pending {
                source: Box::new(source),
            }),
            Err(source) if is_mutation => Err(Error::Pending {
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
