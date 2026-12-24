//! Operator authority for a pinned workflow and a Cellar executor.
use super::{Error, Result, action_logs::Visible, actions::Run, unix_now_ms};
use crate::ActionsExecutorConfig;
use cellar::sdk::{Application, DeploymentGraph, ExternalNodeServices};
use ed25519_dalek::{Signature, SigningKey, VerifyingKey, pkcs8::DecodePrivateKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

// The scheduler and the local Cellar resource profile share this bound.
// Retained output keeps a slot occupied through confirmed retirement.
pub(crate) fn executor_memory_bytes(slots: u8) -> u64 {
    u64::from(slots) * (4 << 30)
}

pub(crate) fn has_executor_memory(memory: u64, slots: u8) -> bool {
    // Cellar accounts for the entire reservation. Keep at least 1 GiB
    // for the server below the high watermark on both host and cgroup.
    cellar::sdk::PressureConfig::from_limits(Some(memory), None)
        .high_bytes
        .is_some_and(|high| high >= executor_memory_bytes(slots) + (1 << 30))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    #[serde(default = "crate::config::default_actions_slots")]
    slots: u8,
    profile: String,
    catalog_sha256: String,
    #[serde(default)]
    log_lines: Vec<String>,
    #[serde(default)]
    log_text: bool,
    repository: uuid::Uuid,
    owner_epoch: u32,
    commit: Option<String>,
    trusted_branch: Option<TrustedBranch>,
    plan_digest: String,
    executor: String,
    image: String,
    fence_image: String,
    expires_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustedBranch {
    reference: String,
    path: String,
    #[serde(default)]
    on_push: bool,
    #[serde(default)]
    on_pull_request: bool,
    #[serde(default)]
    include_updates: bool,
    push_plan_digest: Option<String>,
    merge_group_plan_digest: Option<String>,
}

impl Approval {
    fn valid_source(&self) -> bool {
        match (&self.commit, &self.trusted_branch) {
            (Some(commit), None) => hex(commit, 40),
            (None, Some(branch)) => {
                // Keep the primary digest on the PR whenever it is enabled.
                // Each additional event must have its own reviewed plan.
                let combined = branch.on_push && branch.on_pull_request;
                let distinct = |digest: &String| hex(digest, 64) && digest != &self.plan_digest;
                branch.push_plan_digest.is_some() == combined
                    && branch.push_plan_digest.as_ref().is_none_or(distinct)
                    && (!branch.include_updates || branch.on_pull_request)
                    && branch
                        .merge_group_plan_digest
                        .as_ref()
                        .is_none_or(|digest| {
                            branch.include_updates
                                && distinct(digest)
                                && Some(digest) != branch.push_plan_digest.as_ref()
                        })
                    && branch.reference.starts_with("refs/heads/")
                    && crab_git::validate_push_refname(&branch.reference).is_ok()
                    && branch
                        .path
                        .strip_prefix(".github/workflows/")
                        .is_some_and(crate::actions::workflow_filename)
            }
            _ => false,
        }
    }

    fn plan_for(&self, run: &Run) -> Option<&str> {
        let Some(branch) = &self.trusted_branch else {
            return (!run.automatic() && self.commit.as_ref() == Some(&run.commit))
                .then_some(&self.plan_digest);
        };
        if run.path != branch.path || !hex(&run.commit, 40) {
            return None;
        }
        // Match the captured full ref, never a prefix or a live branch lookup.
        // Reject mixed provenance even when both events have signed plans.
        match (&run.push, &run.pull) {
            (Some(_), None) if branch.on_push && run.reference == branch.reference => {
                if branch.on_pull_request {
                    branch.push_plan_digest.as_deref()
                } else {
                    Some(&self.plan_digest)
                }
            }
            (None, Some(pull))
                if branch.on_pull_request
                    && pull.base_ref == branch.reference
                    && run.reference == pull.reference()
                    && (branch.include_updates
                        || pull.activity == super::repository::actions::pull::Activity::Opened) =>
            {
                if pull.group().is_some() {
                    branch.merge_group_plan_digest.as_deref()
                } else {
                    Some(&self.plan_digest)
                }
            }
            (None, None)
                if !branch.on_push
                    && !branch.on_pull_request
                    && run.reference == branch.reference =>
            {
                Some(&self.plan_digest)
            }
            _ => None,
        }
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

fn hex(value: &str, n: usize) -> bool {
    value.len() == n
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn image(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|s| hex(s, 64))
}

impl Descriptor {
    fn valid(&self) -> bool {
        image(&self.digest) && (1..=1024 * 1024).contains(&self.size)
    }
}

async fn signed(
    path: &std::path::Path,
    signature: &std::path::Path,
    signer: &str,
) -> Result<(Vec<u8>, VerifyingKey)> {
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
    let key = blake3::Hash::from_hex(signer).map_err(Error::sdk)?;
    let key = VerifyingKey::from_bytes(key.as_bytes()).map_err(Error::sdk)?;
    key.verify_strict(
        &bytes,
        &Signature::from_slice(&signature).map_err(Error::sdk)?,
    )
    .map_err(Error::sdk)?;
    Ok((bytes, key))
}

pub(crate) struct Enrollment {
    // The server owns the Cell node. A strong reference here would keep
    // both alive during shutdown. Until installation checkout fails closed.
    pub server: std::sync::OnceLock<std::sync::Weak<crate::server::Server>>,
    approval: Approval,
    digest: String,
    pub key: SigningKey,
    /// Cancel this before stopping the node. Cellar waits for the events that
    /// keep the Cells of running sandboxes loaded.
    pub closing: tokio_util::sync::CancellationToken,
}

impl Enrollment {
    pub async fn load(config: &ActionsExecutorConfig) -> Result<Self> {
        let (document, issuer) = signed(&config.policy, &config.signature, &config.issuer).await?;
        let (release, signer) = signed(
            &config.catalog,
            &config.catalog_signature,
            &config.release_key,
        )
        .await?;
        let secret = tokio::fs::read(&config.signing_key)
            .await
            .map_err(Error::sdk)?;
        let key = SigningKey::from_pkcs8_der(&secret).map_err(Error::sdk)?;
        let approval: Approval = serde_json::from_slice(&document)?;
        if !config.valid_slots() || approval.slots != config.slots {
            return Err(Error::Invalid(
                "Actions slot count must match signed approval and be 1 or 2",
            ));
        }
        let catalog: Catalog = serde_json::from_slice(&release)?;
        let expiry = catalog.expires.checked_mul(1000).ok_or(Error::Expired)?;
        if issuer == signer
            || key.verifying_key() == signer
            || approval.catalog_sha256 != format!("{:x}", Sha256::digest(&release))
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
            || catalog.image != approval.image
            || catalog.fence_image != approval.fence_image
            || approval.expires_ms > expiry
        {
            return Err(Error::Invalid("Invalid Actions release catalog"));
        }
        if approval.profile != "crab-steps-v6"
            || approval.log_lines.len() > 16
            || approval
                .log_lines
                .iter()
                .any(|s| s.is_empty() || s.len() > 128 || s.chars().any(char::is_control))
            || (approval.log_text && !approval.log_lines.is_empty())
            || approval.repository.is_nil()
            || approval.executor
                != blake3::Hash::from_bytes(key.verifying_key().to_bytes()).to_string()
            || key.verifying_key() == issuer
            || !image(&approval.image)
            || !image(&approval.fence_image)
            || approval.image == approval.fence_image
            || blake3::Hash::from_hex(&approval.plan_digest).is_err()
            || !approval.valid_source()
        {
            return Err(Error::Invalid("Invalid Actions executor approval"));
        }
        // An approval can expire while the server runs, so every use of it
        // checks the time. Refusing it here would also stop Git after a restart
        // and leave the sandboxes of the last process without cleanup.
        if approval.expires_ms <= unix_now_ms()? {
            tracing::warn!(repository = %approval.repository, "the Actions approval has expired; no workflow can run until an operator renews it");
        }
        Ok(Self {
            server: Default::default(),
            approval,
            digest: format!("{:x}", Sha256::digest(document)),
            key,
            closing: Default::default(),
        })
    }

    pub fn automatic_policy(&self) -> Option<super::repository::actions::push::Policy> {
        let branch = self
            .approval
            .trusted_branch
            .as_ref()
            .filter(|b| b.on_push || b.on_pull_request)?;
        Some(super::repository::actions::push::Policy {
            on_push: branch.on_push,
            on_pull_request: branch.on_pull_request,
            include_updates: branch.include_updates,
            merge_group: branch.merge_group_plan_digest.is_some(),
            repository: self.approval.repository,
            epoch: self.approval.owner_epoch,
            reference: branch.reference.clone(),
            path: branch.path.clone(),
            enrollment: self.digest.clone(),
            expires_ms: self.expires_ms(),
        })
    }

    pub fn approve(&self, run: &Run, now: i64) -> Option<&str> {
        let policy = &self.approval;
        (run.key.repository == policy.repository
            && run.owner_epoch == policy.owner_epoch
            && policy.plan_for(run) == Some(run.plan_digest.as_str())
            && policy.expires_ms > now)
            .then_some(&self.digest)
    }

    pub fn authorizes(&self, run: &Run, now: i64) -> bool {
        self.approve(run, now)
            .is_some_and(|digest| run.enrollment.as_deref() == Some(digest))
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

    /// Whether this run can never start another job: its approval was replaced
    /// or its repository has a newer owner. A deleted one has no owner yet.
    pub fn revoked(&self, run: &Run, now: i64) -> bool {
        let server = self.server.get().and_then(std::sync::Weak::upgrade);
        let repo = server.and_then(|server| server.repositories.by_id(run.key.repository));
        !self.authorizes(run, now) || repo.is_some_and(|r| r.ownership_epoch > run.owner_epoch)
    }

    pub fn slots(&self) -> u8 {
        self.approval.slots
    }

    pub(super) fn digest(&self) -> &str {
        &self.digest
    }

    pub fn executor(&self) -> &str {
        &self.approval.executor
    }

    pub fn expires_ms(&self) -> i64 {
        self.approval.expires_ms
    }

    pub(super) fn visible(&self) -> Visible {
        if self.approval.log_text {
            return Visible::Text;
        }
        Visible::Lines(self.approval.log_lines.clone())
    }

    pub async fn install(
        &self,
        services: &mut ExternalNodeServices,
        graph: &mut DeploymentGraph,
        application: Arc<dyn Application>,
        local: bool,
    ) -> Result<Arc<dyn Application>> {
        if !local {
            super::sandbox::declare(graph);
            return Ok(super::sandbox::application(
                application,
                Arc::new(Remote(super::sandbox::configuration())),
            ));
        }
        if !cfg!(target_os = "linux") {
            return Err(Error::Invalid(
                "Actions execution requires Linux with runsc",
            ));
        }
        services.containers = Some(
            super::sandbox::engine(
                graph,
                self.approval.image.clone(),
                self.approval.fence_image.clone(),
                super::sandbox::Resources {
                    instance: "compute-2",
                    slots: u64::from(self.slots()),
                    memory_bytes: executor_memory_bytes(self.slots()),
                },
            )
            .map_err(Error::sdk)?,
        );
        let executor = super::watchdog::Watchdog::install(
            self.digest.clone(),
            self.key.verifying_key(),
            &self.approval.image,
            &self.approval.fence_image,
            architecture()?,
            self.slots(),
            self.closing.clone(),
        )
        .await?;
        Ok(super::sandbox::application(application, executor))
    }
}

// Cellar reads the parent's executor digest and native capacity requirement
// to authorize placement. A controller never owns an engine, even for cleanup.
struct Remote(String);

impl cellar::sdk::containers::SandboxExecutor for Remote {
    fn configuration_digest(&self) -> &str {
        &self.0
    }

    fn requires_native_capacity(&self) -> bool {
        true
    }

    fn execute(
        self: Arc<Self>,
        _: cellar::sdk::Context,
        _: String,
        _: serde_json::Value,
    ) -> cellar::sdk::HandlerFuture<serde_json::Value> {
        use cellar::sdk::containers::{SandboxFailure, SandboxFailureKind};
        Box::pin(async {
            Err(SandboxFailure {
                kind: SandboxFailureKind::Refused,
            }
            .into())
        })
    }
}
