//! Explicit RF3 deployment for the native Crab Cell application.
use std::{collections::HashSet, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use cellule::{
    raft::hosting::*,
    sdk::{Application, ExecutionDomain, Node, Storage, consensus::*},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use uuid::Uuid;

use super::{Error, Result, application, runtime, xet_index};
use crate::{CellDurabilityMode, Config};

mod authority;
mod limits;
mod queries;
pub(super) use authority::check_ordinary;
pub(super) use queries::{Queries, QuorumRead};

// Maximum encoded command result accepted by Cellule 0.5.
pub(super) const RESULT_BYTES: usize = 1024 * 1024;

pub(super) fn definition(class: &str) -> Result<RaftClass> {
    let digest = |role| Sha256::digest(format!("crab/{class}/{role}/v1")).into();
    let definition = RaftClass::new(class, 1, digest("schema"))
        .and_then(|class| class.initializer(digest("empty"), |_, _| Ok(())))
        .and_then(RaftClass::durable_callbacks)
        .and_then(|class| class.cell_fetch(digest("fetch")))
        .map_err(Error::sdk)?;
    if !queries::enabled(class) {
        return Ok(definition);
    }
    let name = class.to_owned();
    definition
        .query(queries::READ, digest("read"), move |query, input| {
            Ok(Queries::execute(
                &name,
                &query.version().version.history,
                &query.storage(),
                input,
            )?)
        })
        .map_err(Error::sdk)
}

#[derive(Serialize, Deserialize)]
struct Generation {
    activation: Uuid,
    epoch: u64,
}

// Raft routing epochs outlive leaders. Read the replicated generation on every
// invocation so an aborted proposal cannot leave a process-local epoch behind.
pub(super) fn owner_epoch(storage: &Storage, activation: Uuid) -> Result<u64> {
    const KEY: &str = "crab/repository/owner";
    let previous: Option<Generation> = storage
        .get_json(KEY)
        .map_err(Error::sdk)?
        .map(serde_json::from_value)
        .transpose()?;
    let epoch = match previous {
        Some(old) if old.activation == activation => return Ok(old.epoch),
        Some(old) => old.epoch.checked_add(1).ok_or(Error::Unavailable)?,
        None => 1,
    };
    storage
        .put_json(
            KEY,
            &serde_json::to_value(Generation { activation, epoch })?,
        )
        .map_err(Error::sdk)?;
    Ok(epoch)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Voter {
    node: Uuid,
    disk: Uuid,
    process: Uuid,
    advertise: url::Url,
    server_name: String,
    control: SocketAddr,
    data: SocketAddr,
    query: SocketAddr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    cluster: Uuid,
    version_key: PathBuf,
    voters: [Voter; 3],
}

impl Manifest {
    pub(super) async fn load(config: &Config) -> Result<Self> {
        let cells = &config.cells;
        let path = cells
            .quorum
            .as_ref()
            .ok_or(Error::Invalid("missing voter manifest"))?;
        let manifest: Self =
            serde_json::from_slice(&tokio::fs::read(path).await.map_err(Error::sdk)?)?;
        let mut ids = HashSet::new();
        let mut endpoints = HashSet::new();
        let mut addresses = HashSet::new();
        if cells.durability != CellDurabilityMode::Quorum
            || !manifest.version_key.is_absolute()
            || manifest.cluster.is_nil()
            || manifest.voters.iter().any(|v| {
                !addresses.insert(&v.advertise)
                    || v.server_name.is_empty()
                    || [v.node, v.disk, v.process]
                        .iter()
                        .any(|id| id.is_nil() || !ids.insert(*id))
                    || [v.control, v.data, v.query]
                        .iter()
                        .any(|a| a.port() == 0 || a.ip().is_unspecified() || !endpoints.insert(*a))
            })
            || !addresses.contains(&cells.peer_advertise)
        {
            return Err(Error::Invalid(
                "invalid quorum voter identities or endpoints",
            ));
        }
        Ok(manifest)
    }

    fn peers(&self) -> Result<Vec<RaftPeerNode>> {
        self.voters
            .iter()
            .map(|v| {
                Ok(RaftPeerNode {
                    node: NodeId::new(*v.node.as_bytes()).map_err(Error::sdk)?,
                    disk: DiskLineage::new(*v.disk.as_bytes()).map_err(Error::sdk)?,
                    process: ProcessGeneration::new(*v.process.as_bytes()).map_err(Error::sdk)?,
                    label: crate::server::cell_node_label(&v.advertise),
                    server_name: v.server_name.clone(),
                    control_address: v.control,
                    data_address: v.data,
                    query_address: v.query,
                })
            })
            .collect()
    }

    fn namespace(
        &self,
        app: &dyn Application,
        class: &str,
        initialize: bool,
    ) -> Result<(RaftNamespaceConfig, GroupHistory)> {
        // Only placement is fixed. Cellule enrolls each new name on its first
        // native fetch and resolves concurrent creators to the selected history.
        let id = |role| {
            let hash = Sha256::digest(format!("crab/{}/{class}/{role}/v1", self.cluster));
            let mut bytes = [0; 16];
            bytes.copy_from_slice(&hash[..16]);
            bytes
        };
        let history = GroupHistory {
            cluster: ClusterId::new(*self.cluster.as_bytes()).map_err(Error::sdk)?,
            namespace: NamespaceId::new(id("namespace")).map_err(Error::sdk)?,
            group: GroupId::new(id("group")).map_err(Error::sdk)?,
            incarnation: IncarnationId::new(id("incarnation")).map_err(Error::sdk)?,
        };
        let schema = app
            .resolve_raft_class(class)
            .map_err(Error::sdk)?
            .schema_digest();
        let mut namespace = NamespaceConfig::new(
            history.cluster,
            history.namespace,
            NamespaceMode::Raft,
            schema,
        );
        namespace.minimum_durability = Durability::Quorum;
        namespace.voters = VoterPolicy::ThreeVoters;
        namespace.image_storage = RaftImageStorage::Extents;
        let initialize = if initialize {
            let voters = self
                .peers()?
                .iter()
                .zip(1..=3)
                .map(|(peer, index)| {
                    Ok(InitialMember {
                        member: MemberId::new(index).map_err(Error::sdk)?,
                        node: peer.node,
                    })
                })
                .collect::<Result<_>>()?;
            Some(RaftNamespaceInitialization {
                operation: ProposalId::new(id("ranges")).map_err(Error::sdk)?,
                groups: vec![CellGroupBirthSpec {
                    history,
                    range: CellRange::all(),
                    voters,
                    learners: Vec::new(),
                    epoch: RouteEpoch::new(1).map_err(Error::sdk)?,
                    creation: ProposalId::new(id("birth")).map_err(Error::sdk)?,
                }],
            })
        } else {
            None
        };
        Ok((
            RaftNamespaceConfig {
                namespace,
                class: class.to_owned(),
                initialize,
            },
            history,
        ))
    }
}

fn catalog() -> CatalogOptions {
    CatalogOptions {
        prefix: "crab-quorum/".into(),
        ..Default::default()
    }
}

/// Provision initial namespace ranges and one-use archive identities before serving.
pub async fn provision_quorum(config: &Config) -> crate::Result<()> {
    config.validate()?;
    let manifest = Manifest::load(config).await?;
    let app = application::register(None, xet_index::INDEX_BYTES, true)?;
    app.validate_deployment(&runtime::graph().primary)
        .map_err(Error::sdk)?;
    let bucket = runtime::bucket(config, "crab-quorum-provision")?;
    let store = bucket.raft_store();
    let journal = config.cells.data_dir.join("quorum-initialization");
    tokio::fs::create_dir_all(&journal).await?;
    let domain = ExecutionDomain::new(tokio::runtime::Handle::current());
    let result = async {
        domain
            .run(manifest.verify_root(&bucket, true))
            .await
            .map_err(Error::sdk)??;
        for &(_, class) in runtime::CELL_BINDINGS {
            let (namespace, history) = manifest.namespace(app.as_ref(), class, true)?;
            let setup = RaftNamespaceProvisioning::open(
                &domain,
                store.clone(),
                catalog(),
                namespace,
                limits::directory(),
                CellGroupArchiveLimits::default(),
            )
            .await
            .map_err(Error::sdk)?;
            let path = journal.join(class);
            if tokio::fs::try_exists(&path).await? {
                // An ambiguous commit must be reconciled against the original
                // archive nonce. Never prepare a second one on a retry.
                setup
                    .open_archive(&domain, history)
                    .await
                    .map_err(Error::sdk)?;
                continue;
            }
            let archive = setup
                .prepare_archive(&domain, history)
                .await
                .map_err(Error::sdk)?;
            let bytes = archive.encoded_intent().to_vec();
            let parent = journal.clone();
            tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                use std::io::Write;
                let mut file = std::fs::File::create_new(path)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
                std::fs::File::open(&parent)?.sync_all()?;
                std::fs::File::open(parent.join(".."))?.sync_all()
            })
            .await
            .map_err(Error::sdk)??;
            archive.commit(&domain).await.map_err(Error::sdk)?;
        }
        Ok(())
    }
    .await;
    domain.shutdown().await;
    result
}

pub(super) async fn start(
    config: &Config,
    manifest: Manifest,
    node: &Node,
    application: Arc<dyn Application>,
    bucket: cellule::bucket::Bucket,
) -> Result<Arc<dyn QuorumRead>> {
    let peers = manifest.peers()?;
    let local = peers
        .iter()
        .find(|p| p.label == config.cell_node_name())
        .ok_or(Error::Invalid("local voter is absent"))?;
    let listeners = NodeRaftListeners {
        control: TcpListener::bind(local.control_address)
            .await
            .map_err(Error::sdk)?,
        data: TcpListener::bind(local.data_address)
            .await
            .map_err(Error::sdk)?,
        query: TcpListener::bind(local.query_address)
            .await
            .map_err(Error::sdk)?,
    };
    let cells = config.cells.clone();
    let tls = tokio::task::spawn_blocking(move || {
        use crate::peer::tls::{load_certificates, load_private_key};
        RaftTls::new(
            load_certificates(&cells.peer_ca).map_err(Error::sdk)?,
            load_certificates(&cells.peer_certificate).map_err(Error::sdk)?,
            load_private_key(&cells.peer_private_key).map_err(Error::sdk)?,
        )
        .map_err(Error::sdk)
    })
    .await
    .map_err(Error::sdk)??;
    let key = tokio::fs::read(&manifest.version_key)
        .await
        .map_err(Error::sdk)?;
    let key = key
        .try_into()
        .map_err(|_| Error::Invalid("expected 32-byte quorum version key"))?;
    let versions = VersionKeys::new(
        VersionSigningKey::new(key, u64::MAX).map_err(Error::sdk)?,
        vec![],
        Duration::from_secs(86400),
    )
    .map_err(Error::sdk)?;
    let mut namespaces = Vec::new();
    let mut groups = Vec::new();
    let mut command_origins = Vec::new();
    let mut query_origins = Vec::new();
    let mut routes = std::collections::HashMap::new();
    for &(_, class) in runtime::CELL_BINDINGS {
        let (namespace, history) = manifest.namespace(application.as_ref(), class, false)?;
        if queries::enabled(class) {
            routes.insert(class, history);
        }
        namespaces.push(namespace);
        groups.push(RaftGroupAssignment {
            history,
            placement: RaftGroupPlacement::Replica,
        });
        for peer in peers.iter().filter(|p| p.node != local.node) {
            if queries::enabled(class) {
                query_origins.push(NamespaceQueryOrigin {
                    cluster: history.cluster,
                    namespace: history.namespace,
                    revision: 1,
                    peer: peer.clone(),
                });
            }
            command_origins.push(NamespaceCommandOrigin {
                cluster: history.cluster,
                namespace: history.namespace,
                revision: 1,
                peer: peer.clone(),
            });
        }
    }
    let path = node.info().data_dir.join("raft");
    let retained = tokio::fs::try_exists(&path).await.map_err(Error::sdk)?;
    let voter = manifest
        .voters
        .iter()
        .find(|v| v.advertise == config.cells.peer_advertise)
        .ok_or(Error::Invalid("missing local voter"))?;
    let domain = ExecutionDomain::new(tokio::runtime::Handle::current());
    let mode = domain.run(voter.log_mode(&bucket, retained)).await;
    domain.shutdown().await;
    let mode = mode.map_err(Error::sdk)??;
    let mut log = ReplicaLogOptions::new(path, local.node, local.disk, local.process, mode);
    log.max_groups = groups.len();
    let consensus = RaftRuntimeOptions {
        max_groups: groups.len(),
        tick_interval_ms: Some(100),
        ..Default::default()
    };
    let (host, shared) = limits::profile();
    let settings = RaftCellsConfig {
        infrastructure: NodeRaftConfig {
            log,
            consensus,
            transport: limits::transport(),
        },
        catalog: catalog(),
        namespaces,
        groups,
        peers,
        command_origins,
        query_origins,
        host,
        shared,
    };
    let cells = NodeRaft::new(node)
        .start_raft_cells(
            settings,
            RaftCellsServices {
                recovery: None,
                listeners,
                tls,
                store: bucket.raft_store(),
                application,
                versions,
            },
        )
        .await
        .map_err(Error::sdk)?;
    Ok(Arc::new(Queries {
        cells,
        groups: routes,
        histories: Default::default(),
    }))
}

#[cfg(test)]
mod tests;
