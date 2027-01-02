//! Linearizable reads of established Cells. Only the immutable name-to-history
//! binding is cached. Each answer comes from a new quorum cut.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use cellule::{
    native::cell_id::Namespace,
    sdk::consensus::{
        CellDispatchError, CellHistory, CellId, GroupHistory, ProposalId, QueryOptions, RaftCells,
    },
};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::cells::{
    Address, Error, OperationId, Result,
    application::{self, Reply},
    catalog::{self, transaction::ReadView},
    organization::{self, rulesets::Applicable, tenant::GetBinding},
};

pub(super) const READ: &str = "Read";

// After a retained restart the SDK can admit traffic before the first
// quorum read barrier. Only retry read admission, inside the caller's budget.
async fn when_ready<T, F>(deadline: Instant, mut read: impl FnMut(QueryOptions) -> F) -> Result<T>
where
    F: Future<Output = std::result::Result<T, Arc<CellDispatchError>>>,
{
    let mut delay = Duration::from_millis(25);
    loop {
        let options = QueryOptions {
            timeout: deadline.saturating_duration_since(Instant::now()),
            ..Default::default()
        };
        match read(options).await {
            Err(error) if error.is_not_ready() && Instant::now() + delay < deadline => {
                sleep(delay).await;
                delay = (delay * 2).min(Duration::from_millis(500));
            }
            result => return result.map_err(Error::sdk),
        }
    }
}

pub(super) fn enabled(class: &str) -> bool {
    matches!(class, catalog::CLASS | organization::CLASS)
}

fn cell_id(target: Address) -> Result<CellId> {
    // Match the SDK's script-scoped get_by_name identity. The class alone
    // does not identify a binding when several applications share a node.
    let script = application::SCRIPT;
    let class = target.class();
    let key = format!("cells:v1:{}:{script}:{class}", script.len());
    let name = Namespace::new(class, key).id_from_name(&target.name());
    CellId::new(name.scope()).map_err(Error::sdk)
}

pub(in crate::cells) struct Queries {
    pub(super) cells: RaftCells,
    pub(super) groups: HashMap<&'static str, GroupHistory>,
    pub(super) histories: Mutex<HashMap<CellId, CellHistory>>,
}

impl Queries {
    pub(in crate::cells) fn supports(target: Address, operation: u32) -> bool {
        matches!(
            (target, operation),
            (Address::Catalog(_), ReadView::ID)
                | (Address::Organization(_), Applicable::ID | GetBinding::ID)
        )
    }

    pub(super) fn execute(
        class: &str,
        history: &CellHistory,
        storage: &cellule::sdk::Storage,
        input: &[u8],
    ) -> Result<Vec<u8>> {
        let request: application::Request = serde_json::from_slice(input)?;
        if request.mutation.is_some()
            || request.target.class() != class
            || !Self::supports(request.target, request.operation)
            || cell_id(request.target)? != history.cell
        {
            return Err(Error::Invalid("invalid quorum query target"));
        }
        let reply = application::read_image(storage, request)?;
        Ok(serde_json::to_vec(&reply)?)
    }
}

#[async_trait::async_trait]
pub(in crate::cells) trait QuorumRead: Send + Sync {
    async fn read(&self, target: Address, input: &[u8], timeout: Duration)
    -> Result<Option<Reply>>;
}

#[async_trait::async_trait]
impl QuorumRead for Queries {
    async fn read(
        &self,
        target: Address,
        input: &[u8],
        timeout: Duration,
    ) -> Result<Option<Reply>> {
        let group = self.groups.get(target.class()).ok_or(Error::Unavailable)?;
        let cell = cell_id(target)?;
        let histories = || {
            self.histories
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        let known = histories().get(&cell).cloned();
        let deadline = Instant::now() + timeout;
        let history = match known {
            Some(history) => history,
            None => {
                let resolved = when_ready(deadline, |options| {
                    self.cells.resolve_cell_history(
                        group.cluster,
                        group.namespace,
                        cell.clone(),
                        options,
                    )
                });
                let Some(history) = resolved.await? else {
                    // Only a native fetch enrolls a new name. Never manufacture
                    // an empty answer or treat a failed lookup as absence.
                    return Ok(None);
                };
                histories().insert(cell, history.clone());
                history
            }
        };
        let handle = self.cells.cell(history).map_err(Error::sdk)?;
        let contract = handle.contract(READ).map_err(Error::sdk)?;
        let id = ProposalId::new(*Uuid::now_v7().as_bytes()).map_err(Error::sdk)?;
        let answer = when_ready(deadline, |options| {
            handle.query(id, &contract, input.to_vec(), options)
        })
        .await?;
        Ok(Some(serde_json::from_slice(&answer.result)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellule::raft::verification::{
        RuntimeError,
        cell_groups::{DispatchFault, dispatch_error},
    };

    fn failure(error: RuntimeError) -> Arc<CellDispatchError> {
        Arc::new(dispatch_error(DispatchFault::Runtime(error)))
    }

    #[tokio::test]
    async fn a_read_refused_during_restart_shares_its_original_deadline() {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut budgets = Vec::new();
        let result = when_ready(deadline, |options| {
            budgets.push(options.timeout);
            let reply = match budgets.len() {
                1 => Err(failure(RuntimeError::NotReady)),
                _ => Ok(42),
            };
            std::future::ready(reply)
        })
        .await;
        assert_eq!(result.unwrap(), 42);
        assert_eq!(budgets.len(), 2);
        assert!(budgets[1] < budgets[0]);
    }

    #[tokio::test]
    async fn read_admission_does_not_retry_other_faults_or_outlive_its_budget() {
        for (fault, budget) in [
            (RuntimeError::Closed, Duration::from_secs(5)),
            (RuntimeError::NotReady, Duration::from_millis(1)),
        ] {
            let mut first = Some(failure(fault));
            let result = when_ready(Instant::now() + budget, |_| {
                std::future::ready(Err::<(), _>(first.take().unwrap()))
            })
            .await;
            assert!(result.is_err());
        }
    }

    #[test]
    fn quorum_read_ids_are_scoped_to_their_authority() {
        let catalog = Address::Catalog(catalog::Partition::Rows(1));
        let organization = Address::Organization(Uuid::from_u128(1));
        for (owner, other, actual, expected) in [
            (catalog, organization, ReadView::ID, 0xa7c5_a13c),
            (organization, catalog, Applicable::ID, 0xb15e_e392),
            (organization, catalog, GetBinding::ID, 0xa541_52f8),
        ] {
            assert_eq!(actual, expected);
            assert!(Queries::supports(owner, expected));
            assert!(!Queries::supports(other, expected));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quorum_image_enforces_the_minimum_revision_on_the_catalog_wire_request() {
        use crate::cells::runtime;
        use cellule::sdk::{
            Cell, Context, HandlerFuture, Invocation, Output, Registry, ShutdownMode,
            consensus::{ClusterId, IncarnationId, NamespaceId},
        };

        // Supply real Cell storage to the read-only entry point without starting
        // three voters. The ordinary client and Quorum must agree on the reply.
        struct Image;
        impl Cell for Image {
            fn invoke(
                self: Arc<Self>,
                context: Context,
                event: Invocation,
            ) -> HandlerFuture<Output> {
                Box::pin(async move {
                    let Invocation::Fetch(_) = event else {
                        return Ok(Output::Done);
                    };
                    let target = Address::Catalog(catalog::Partition::Rows(1));
                    let history = CellHistory {
                        cluster: ClusterId::new([1; 16])?,
                        namespace: NamespaceId::new([2; 16])?,
                        cell: cell_id(target)?,
                        incarnation: IncarnationId::new([3; 16])?,
                    };
                    let storage = context.storage()?;
                    let input = br#"{"target":{"kind":"catalog","id":{"rows":1}},"operation":2814746940,"mutation":null,"input":null,"minimum":0}"#;
                    let mut request: application::Request = serde_json::from_slice(input)?;
                    assert_eq!(serde_json::to_vec(&request)?, input);
                    let read = |bytes: &[u8]| {
                        Queries::execute("CatalogPartition", &history, &storage, bytes)
                    };
                    let reply = read(input)?;
                    request.minimum = Some(1);
                    assert!(matches!(
                        read(&serde_json::to_vec(&request)?),
                        Err(Error::StaleRead)
                    ));
                    request.target = Address::Catalog(catalog::Partition::Rows(2));
                    assert!(matches!(
                        read(&serde_json::to_vec(&request)?),
                        Err(Error::Invalid(_))
                    ));
                    let response = cellule::sdk::http::Response::new(200, reply, vec![]);
                    Ok(Output::Http(response.into_http(&context)?))
                })
            }
        }

        let app = application::compiled(None).unwrap();
        let worker = app.clone();
        let mut registry = Registry::new(move |ctx, event| worker.clone().invoke(ctx, event));
        for &(_, class) in runtime::CELL_BINDINGS {
            let app = app.clone();
            registry = registry
                .cell(class, move |ctx, identity| {
                    if class == catalog::CLASS {
                        return Ok(Arc::new(Image) as Arc<dyn Cell>);
                    }
                    app.create_cell(ctx, identity)
                })
                .unwrap();
        }
        let path = tempfile::tempdir().unwrap();
        let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node = runtime::test_node_with_application(
            path.path(),
            public.local_addr().unwrap(),
            Arc::new(registry),
        )
        .await;
        let target = Address::Catalog(catalog::Partition::Rows(1));
        let result = node.client.query::<ReadView>(target, None, ()).await;
        runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap())
            .unwrap();
        let read = result.unwrap();
        assert_eq!(read.receipt.revision, 0);
        assert_eq!(read.output.head.generation, 0);
    }
}
