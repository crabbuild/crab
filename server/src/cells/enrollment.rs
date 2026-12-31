//! Operator authority for pinned workflows and a Cellar executor.
use super::{
    Error, Result,
    action_logs::Visible,
    actions::Run,
    approvals::{Approvals, Directory, Terms, hex},
};
use crate::{ActionsExecutorConfig, actions::plan::Plan};
use cellule::sdk::{Application, DeploymentGraph, ExternalNodeServices};
use ed25519_dalek::{Signature, SigningKey, VerifyingKey, pkcs8::DecodePrivateKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

// A new instance shape requires a new approval profile. Check the SDK's
// actual shape before reserving local capacity or declaring a sandbox.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct ActionCapacity {
    pub(crate) instance: &'static str,
    pub(crate) slots: u8,
    pub(crate) cpus: u64,
    pub(crate) memory_bytes: u64,
    pub(crate) overlay_bytes_per_slot: u64,
}

impl ActionCapacity {
    pub(crate) fn new(slots: u8) -> Option<Self> {
        let instance = "memory-4";
        let (cpus, memory) = cellule::container::instance_resources(instance)?;
        if cpus != 4.0 || memory != 20 << 30 || !(1..=2).contains(&slots) {
            return None;
        }
        Some(Self {
            instance,
            slots,
            cpus: cpus as u64 * u64::from(slots),
            memory_bytes: memory * u64::from(slots),
            overlay_bytes_per_slot: 64 << 30,
        })
    }

    // The dedicated AgentSandbox pool has a separate signed release and one slot.
    pub(crate) fn agent() -> Option<Self> {
        let instance = "compute-2";
        let (cpus, memory_bytes) = cellule::container::instance_resources(instance)?;
        if cpus != 2.0 || memory_bytes != 4 << 30 {
            return None;
        }
        Some(Self {
            instance,
            slots: 1,
            cpus: cpus as u64,
            memory_bytes,
            overlay_bytes_per_slot: 128 << 20,
        })
    }

    pub(crate) fn fits_memory(self, memory: u64) -> bool {
        // Cellule adds the full reservation before applying the high watermark.
        cellule::sdk::PressureConfig::from_limits(Some(memory), None)
            .high_bytes
            .is_some_and(|high| high >= self.memory_bytes + (1 << 30))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    digest: String,
    size: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema: String,
    source: String,
    expires: i64,
    platform: String,
    inventory_sha256: String,
    labels: Vec<String>,
    image_sha256: String,
    manifest: Descriptor,
    image: String,
    fence_sha256: String,
    fence_manifest: Descriptor,
    fence_image: String,
}

fn architecture() -> Result<&'static str> {
    match std::env::consts::ARCH {
        "aarch64" => Ok("arm64"),
        "x86_64" => Ok("amd64"),
        _ => Err(Error::Invalid("Unsupported Actions architecture")),
    }
}

fn image(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|s| hex(s, 64))
}

impl Descriptor {
    fn valid(&self) -> bool {
        image(&self.digest) && (1..=1024 * 1024).contains(&self.size)
    }
}

fn public(key: &str) -> Result<VerifyingKey> {
    let key = blake3::Hash::from_hex(key).map_err(Error::sdk)?;
    VerifyingKey::from_bytes(key.as_bytes()).map_err(Error::sdk)
}

async fn signed(
    path: &std::path::Path,
    signature: &std::path::Path,
    signer: &VerifyingKey,
) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await.map_err(Error::sdk)?;
    let mut bytes = Vec::new();
    file.take(16385)
        .read_to_end(&mut bytes)
        .await
        .map_err(Error::sdk)?;
    if bytes.len() > 16384 {
        return Err(Error::Invalid("Oversized Actions document"));
    }
    let signature = tokio::fs::read(signature).await.map_err(Error::sdk)?;
    let signature = Signature::from_slice(&signature).map_err(Error::sdk)?;
    signer
        .verify_strict(&bytes, &signature)
        .map_err(Error::sdk)?;
    Ok(bytes)
}

pub(crate) struct Enrollment {
    // The server owns the Cell node. A strong reference here would keep
    // both alive during shutdown. Until installation checkout fails closed.
    pub server: Arc<std::sync::OnceLock<std::sync::Weak<crate::server::Server>>>,
    /// Operators can change these while the server runs.
    pub approvals: Arc<Directory>,
    slots: u8,
    /// Every repository can use all slots, so their runs take turns.
    pub turns: super::turns::Turns,
    executor: String,
    image: String,
    fence_image: String,
    pub key: SigningKey,
    /// Cancel this before stopping the node. Cellar waits for the events that
    /// keep the Cells of running sandboxes loaded.
    pub closing: tokio_util::sync::CancellationToken,
}

// Synchronous commands may consult live policy and share turns. They must
// not be able to install executors, stop the node or sign job reports.
pub(crate) trait ExecutionPolicy: Sync {
    fn approvals(&self) -> Arc<Approvals>;

    fn turns(&self) -> &super::turns::Turns;

    fn slots(&self) -> u8;

    fn executor(&self) -> &str;

    fn revoked(&self, run: &Run, now: i64) -> bool;

    #[cfg(test)]
    fn sign_report(&self, message: &[u8]) -> Vec<u8>;

    /// The approval that covers this run of a plan for the longest time, and
    /// its end.
    fn approve(&self, run: &Run, plan: &Plan, now: i64) -> Option<(String, i64)> {
        let approvals = self.approvals();
        approvals.approve(run, &plan.labels(), now)
    }

    /// When the approval of this run ends, if it still covers the run.
    fn authorized_until(&self, run: &Run, now: i64) -> Option<i64> {
        self.approvals().authorized_until(run, now)
    }

    fn authorizes(&self, run: &Run, now: i64) -> bool {
        self.authorized_until(run, now).is_some()
    }
}

impl ExecutionPolicy for Enrollment {
    fn approvals(&self) -> Arc<Approvals> {
        self.approvals.current()
    }

    fn turns(&self) -> &super::turns::Turns {
        &self.turns
    }

    #[cfg(test)]
    fn sign_report(&self, message: &[u8]) -> Vec<u8> {
        use ed25519_dalek::Signer;
        self.key.sign(message).to_bytes().to_vec()
    }

    /// Whether this run must end, because its approval has expired or is gone or
    /// its repository has a newer owner. A deleted repository has none yet.
    fn revoked(&self, run: &Run, now: i64) -> bool {
        let server = self.server.get().and_then(std::sync::Weak::upgrade);
        let repo = server.and_then(|server| server.repositories.by_id(run.key.repository));
        !self.authorizes(run, now) || repo.is_some_and(|r| r.ownership_epoch > run.owner_epoch)
    }

    fn slots(&self) -> u8 {
        self.slots
    }

    fn executor(&self) -> &str {
        &self.executor
    }
}

impl Enrollment {
    pub async fn load(config: &ActionsExecutorConfig) -> Result<Self> {
        let signer = public(&config.release_key)?;
        let release = signed(&config.catalog, &config.catalog_signature, &signer).await?;
        let secret = tokio::fs::read(&config.signing_key)
            .await
            .map_err(Error::sdk)?;
        let key = SigningKey::from_pkcs8_der(&secret).map_err(Error::sdk)?;
        let executor = blake3::Hash::from_bytes(key.verifying_key().to_bytes()).to_string();
        let catalog: Catalog = serde_json::from_slice(&release)?;
        let expires_ms = catalog.expires.checked_mul(1000).ok_or(Error::Expired)?;
        if key.verifying_key() == signer
            || catalog.schema != "crab.actions.v2"
            || !hex(&catalog.source, 40)
            || catalog.source != config.server_source
            || catalog.platform != format!("linux/{}", architecture()?)
            || catalog.labels != ["ubuntu-24.04", "ubuntu-latest"]
            || catalog.inventory_sha256 != crate::actions::plan::inventory_digest()
            || !hex(&catalog.image_sha256, 64)
            || !hex(&catalog.fence_sha256, 64)
            || !catalog.manifest.valid()
            || !catalog.fence_manifest.valid()
            || !image(&catalog.image)
            || !image(&catalog.fence_image)
            || catalog.image == catalog.fence_image
        {
            return Err(Error::Invalid("Invalid Actions release catalog"));
        }
        let issuer = public(&config.issuer)?;
        if issuer == signer || issuer == key.verifying_key() {
            return Err(Error::Invalid(
                "The issuer of Actions approvals needs a key of its own",
            ));
        }
        if !config.valid_slots() {
            return Err(Error::Invalid("Actions slots must be 1 or 2"));
        }
        // The deployment authority can approve an image with more tools than
        // the released one, and then vouches for it. A Cell class has a single
        // image, so all approvals must name the one that this server starts with.
        let own = config.image.as_ref();
        if own.is_some_and(|own| !image(own) || *own == catalog.fence_image) {
            return Err(Error::Invalid("Invalid Actions runner image"));
        }
        let image = own.unwrap_or(&catalog.image).clone();
        if image != catalog.image {
            tracing::info!(%image, "Actions jobs run in an approved image that is not part of the release");
        }
        let terms = Terms {
            issuer,
            catalog_sha256: format!("{:x}", Sha256::digest(&release)),
            executor: executor.clone(),
            image: image.clone(),
            fence_image: catalog.fence_image.clone(),
            slots: config.slots,
            expires_ms,
        };
        Ok(Self {
            server: Default::default(),
            approvals: Arc::new(Directory::open(config.approvals.clone(), terms).await?),
            slots: config.slots,
            turns: super::turns::Turns::new(config.slots),
            executor,
            image,
            fence_image: catalog.fence_image,
            key,
            closing: Default::default(),
        })
    }

    // The catalog records a deletion or transfer before the Repository Cell
    // hears of it. A job that nobody drives loses its lease. Before the server
    // is attached, the steps that need it refuse on their own.
    pub fn installed(&self, run: &Run) -> bool {
        let Some(server) = self.server.get().and_then(std::sync::Weak::upgrade) else {
            return true;
        };
        let repo = server.repositories.by_id(run.key.repository);
        repo.is_some_and(|repo| repo.ownership_epoch == run.owner_epoch)
    }

    pub(super) fn visible(&self, run: &Run) -> Visible {
        self.approvals.current().visible(run)
    }

    /// The proxy for the jobs of this run, if its approval opens any server.
    pub(super) fn proxy(&self, run: &Run) -> Option<&'static str> {
        let approvals = self.approvals.current();
        let network = approvals.network(run.enrollment.as_ref()?)?;
        (!network.is_empty()).then_some(super::network::PROXY)
    }

    pub async fn install(
        &self,
        services: &mut ExternalNodeServices,
        graph: &mut DeploymentGraph,
        application: Arc<dyn Application>,
        local: bool,
    ) -> Result<Arc<dyn Application>> {
        if !local {
            super::sandbox::declare(graph, super::sandbox::ACTIONS);
            return Ok(super::sandbox::application(
                application,
                Arc::new(Remote(super::sandbox::configuration())),
                super::sandbox::ACTIONS,
            ));
        }
        if !cfg!(target_os = "linux") {
            return Err(Error::Invalid(
                "Actions execution requires Linux with runsc",
            ));
        }
        let capacity =
            ActionCapacity::new(self.slots()).ok_or(Error::Invalid("Invalid Actions capacity"))?;
        services.containers = Some(
            super::sandbox::engine(
                graph,
                self.image.clone(),
                self.fence_image.clone(),
                super::sandbox::Resources {
                    instance: capacity.instance,
                    slots: u64::from(capacity.slots),
                    memory_bytes: capacity.memory_bytes,
                },
                super::sandbox::ACTIONS,
            )
            .map_err(Error::sdk)?,
        );
        let executor = super::watchdog::Watchdog::install(
            super::watchdog::Authority::Actions(self.approvals.clone()),
            self.key.verifying_key(),
            &self.image,
            &self.fence_image,
            architecture()?,
            capacity,
            self.server.clone(),
            self.closing.clone(),
        )
        .await?;
        Ok(super::sandbox::application(
            application,
            executor,
            super::sandbox::ACTIONS,
        ))
    }
}

// Cellar reads the parent's executor digest and native capacity requirement
// to authorize placement. A controller never owns an engine, even for cleanup.
struct Remote(String);

impl cellule::sdk::containers::SandboxExecutor for Remote {
    fn configuration_digest(&self) -> &str {
        &self.0
    }

    fn requires_native_capacity(&self) -> bool {
        true
    }

    fn execute(
        self: Arc<Self>,
        _: cellule::sdk::Context,
        _: String,
        _: serde_json::Value,
    ) -> cellule::sdk::HandlerFuture<serde_json::Value> {
        use cellule::sdk::containers::{SandboxFailure, SandboxFailureKind};
        Box::pin(async {
            Err(SandboxFailure {
                kind: SandboxFailureKind::Refused,
            }
            .into())
        })
    }
}

// AgentSandbox uses its own release domain. Actions approvals never grant
// model-selected commands or network access to an AgentSession.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentCatalog {
    #[serde(default)]
    browser_preview: bool,
    schema: String,
    source: String,
    platform: String,
    expires: i64,
    image: String,
    fence_image: String,
}

pub(crate) struct AgentHost {
    pub server: Arc<std::sync::OnceLock<std::sync::Weak<crate::server::Server>>>,
    pub closing: tokio_util::sync::CancellationToken,
    pub(super) key: SigningKey,
    pub(super) digest: String,
    pub(super) expires_ms: i64,
    release: AgentCatalog,
}

impl AgentHost {
    pub(super) async fn load(
        config: &crate::AgentExecutorConfig,
        profiles: &[crate::AgentProfile],
    ) -> Result<Self> {
        let signer = public(&config.release_key)?;
        let bytes = signed(&config.catalog, &config.catalog_signature, &signer).await?;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let release: AgentCatalog = serde_json::from_slice(&bytes)?;
        let expires_ms = release.expires.checked_mul(1000).ok_or(Error::Expired)?;
        let secret = tokio::fs::read(&config.signing_key)
            .await
            .map_err(Error::sdk)?;
        let key = SigningKey::from_pkcs8_der(&secret).map_err(Error::sdk)?;
        let mut approvals = profiles
            .iter()
            .filter_map(|p| p.execution.as_ref()?.sandbox_catalog.as_ref());
        if key.verifying_key() == signer
            || release.schema != "crab.agent.v1"
            || !hex(&release.source, 40)
            || release.source != config.server_source
            || release.platform != format!("linux/{}", architecture()?)
            || expires_ms <= super::unix_now_ms()?
            || !image(&release.image)
            || !image(&release.fence_image)
            || release.image == release.fence_image
            || (!release.browser_preview
                && profiles
                    .iter()
                    .any(|p| p.execution.as_ref().is_some_and(|e| e.browser_preview)))
            || approvals.any(|id| id != &digest)
        {
            return Err(Error::Invalid(
                "Invalid AgentSandbox release or profile pin",
            ));
        }
        Ok(Self {
            server: Default::default(),
            closing: Default::default(),
            key,
            digest,
            expires_ms,
            release,
        })
    }

    pub(super) async fn install(
        &self,
        services: &mut ExternalNodeServices,
        graph: &mut DeploymentGraph,
        application: Arc<dyn Application>,
    ) -> Result<Arc<dyn Application>> {
        use super::{
            agents::POOL,
            sandbox,
            watchdog::{Authority, Watchdog},
        };
        if services.containers.is_some() || !cfg!(target_os = "linux") {
            return Err(Error::Invalid(
                "AgentSandbox requires a dedicated Linux runsc host",
            ));
        }
        let capacity =
            ActionCapacity::agent().ok_or(Error::Invalid("Invalid AgentSandbox capacity"))?;
        services.containers = Some(
            sandbox::engine(
                graph,
                self.release.image.clone(),
                self.release.fence_image.clone(),
                sandbox::Resources {
                    instance: capacity.instance,
                    slots: u64::from(capacity.slots),
                    memory_bytes: capacity.memory_bytes,
                },
                POOL,
            )
            .map_err(Error::sdk)?,
        );
        let executor = Watchdog::install(
            Authority::Agent {
                digest: self.digest.clone(),
                expires_ms: self.expires_ms,
            },
            self.key.verifying_key(),
            &self.release.image,
            &self.release.fence_image,
            architecture()?,
            capacity,
            self.server.clone(),
            self.closing.clone(),
        )
        .await?;
        Ok(sandbox::application(application, executor, POOL))
    }
}
