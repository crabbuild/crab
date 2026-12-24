//! Operator authority for pinned workflows and a Cellar executor.
use super::{
    Error, Result,
    action_logs::Visible,
    actions::Run,
    network::Endpoint,
    repository::actions::push::{Policy, Workflow},
    unix_now_ms,
};
use crate::ActionsExecutorConfig;
use cellar::sdk::{Application, DeploymentGraph, ExternalNodeServices};
use ed25519_dalek::{Signature, SigningKey, VerifyingKey, pkcs8::DecodePrivateKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use uuid::Uuid;

/// One event charges a queue place for each workflow that it starts, and a
/// branch rule can require as many of them.
const MAX_WORKFLOWS: usize = 16;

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
    #[serde(default)]
    network: Vec<Endpoint>,
    repository: Uuid,
    owner_epoch: u32,
    commit: Option<String>,
    trusted_branch: Option<TrustedBranch>,
    plan_digest: String,
    executor: String,
    image: String,
    fence_image: String,
    expires_ms: i64,
    /// SHA-256 of the signed document. Runs and sandboxes name it.
    #[serde(skip)]
    digest: String,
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
    /// The trusted branch, if its events start runs without a request.
    fn automatic(&self) -> Option<&TrustedBranch> {
        let branch = self.trusted_branch.as_ref()?;
        (branch.on_push || branch.on_pull_request).then_some(branch)
    }

    fn covers(&self, run: &Run, now: i64) -> bool {
        run.key.repository == self.repository
            && run.owner_epoch == self.owner_epoch
            && self.plan_for(run) == Some(run.plan_digest.as_str())
            && self.expires_ms > now
    }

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

// Publications match one trusted branch of a repository. Each of its events must
// find a single approval for a workflow, so that a run has only one plan to match.
fn compatible(approvals: &[Approval]) -> bool {
    let mut repositories: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for approval in approvals {
        let group = repositories.entry(approval.repository);
        group.or_default().push(approval);
    }
    repositories.values().all(|approvals| {
        let owners: BTreeSet<_> = approvals.iter().map(|a| a.owner_epoch).collect();
        let automatic: Vec<_> = approvals.iter().filter_map(|a| a.automatic()).collect();
        let paths: BTreeSet<_> = automatic.iter().map(|branch| &branch.path).collect();
        let references: BTreeSet<_> = automatic.iter().map(|branch| &branch.reference).collect();
        approvals.len() <= MAX_WORKFLOWS
            && owners.len() == 1
            && references.len() <= 1
            && paths.len() == automatic.len()
    })
}

fn policies(approvals: &[Approval]) -> BTreeMap<Uuid, Policy> {
    let mut policies = BTreeMap::new();
    for approval in approvals {
        let Some(branch) = approval.automatic() else {
            continue;
        };
        let policy = policies
            .entry(approval.repository)
            .or_insert_with(|| Policy {
                repository: approval.repository,
                epoch: approval.owner_epoch,
                reference: branch.reference.clone(),
                workflows: Vec::new(),
            });
        policy.workflows.push(Workflow {
            path: branch.path.clone(),
            enrollment: approval.digest.clone(),
            on_push: branch.on_push,
            on_pull_request: branch.on_pull_request,
            include_updates: branch.include_updates,
            merge_group: branch.merge_group_plan_digest.is_some(),
            expires_ms: approval.expires_ms,
        });
    }
    policies
}

pub(crate) struct Enrollment {
    // The server owns the Cell node. A strong reference here would keep
    // both alive during shutdown. Until installation checkout fails closed.
    pub server: Arc<std::sync::OnceLock<std::sync::Weak<crate::server::Server>>>,
    approvals: Vec<Approval>,
    /// What starts runs of a repository without a request.
    pub policies: BTreeMap<Uuid, Policy>,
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

impl Enrollment {
    pub async fn load(config: &ActionsExecutorConfig) -> Result<Self> {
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
        let executor = blake3::Hash::from_bytes(key.verifying_key().to_bytes()).to_string();
        let catalog: Catalog = serde_json::from_slice(&release)?;
        let expiry = catalog.expires.checked_mul(1000).ok_or(Error::Expired)?;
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
        let mut approvals = Vec::new();
        for files in &config.approvals {
            let (document, issuer) =
                signed(&files.policy, &files.signature, &config.issuer).await?;
            let mut approval: Approval = serde_json::from_slice(&document)?;
            if !config.valid_slots() || approval.slots != config.slots {
                return Err(Error::Invalid(
                    "Actions slot count must match every signed approval and be 1 or 2",
                ));
            }
            if issuer == signer
                || issuer == key.verifying_key()
                || approval.catalog_sha256 != format!("{:x}", Sha256::digest(&release))
                // The deployment authority can approve an image with more tools
                // than the released one, and then vouches for it.
                || !image(&approval.image)
                || approval.image == catalog.fence_image
                || approval.fence_image != catalog.fence_image
                || approval.expires_ms > expiry
                || approval.profile != "crab-steps-v6"
                || approval.log_lines.len() > 16
                || approval
                    .log_lines
                    .iter()
                    .any(|s| s.is_empty() || s.len() > 128 || s.chars().any(char::is_control))
                || (approval.log_text && !approval.log_lines.is_empty())
                || approval.repository.is_nil()
                || approval.executor != executor
                || blake3::Hash::from_hex(&approval.plan_digest).is_err()
                || !approval.valid_source()
            {
                return Err(Error::Invalid("Invalid Actions executor approval"));
            }
            if approval.network.len() > 16 || !approval.network.iter().all(Endpoint::valid) {
                return Err(Error::Invalid(
                    "An Actions approval can name up to 16 HTTPS servers by their full host names, none of them of GitHub",
                ));
            }
            // An approval can expire while the server runs, so every use of it
            // checks the time. Refusing it here would also stop Git after a restart
            // and leave the sandboxes of the last process without cleanup.
            if approval.expires_ms <= unix_now_ms()? {
                tracing::warn!(policy = %files.policy.display(), "the Actions approval has expired; its workflow cannot run until an operator renews it");
            }
            approval.digest = format!("{:x}", Sha256::digest(document));
            approvals.push(approval);
        }
        if approvals.is_empty() || !compatible(&approvals) {
            return Err(Error::Invalid(
                "Actions approvals of a repository must name one owner and trusted branch, at most 16 workflows, and each automatic workflow once",
            ));
        }
        // A Cell class has one image, and it serves the jobs of all workflows.
        let image = approvals[0].image.clone();
        if approvals.iter().any(|a| a.image != image) {
            return Err(Error::Invalid(
                "Every Actions approval of a server must name the same runner image",
            ));
        }
        if image != catalog.image {
            tracing::info!(%image, "Actions jobs run in an approved image that is not part of the release");
        }
        Ok(Self {
            server: Default::default(),
            policies: policies(&approvals),
            approvals,
            slots: config.slots,
            turns: super::turns::Turns::new(config.slots),
            executor,
            image,
            fence_image: catalog.fence_image,
            key,
            closing: Default::default(),
        })
    }

    /// The approval that covers this run for the longest time, and its end.
    pub fn approve(&self, run: &Run, now: i64) -> Option<(&str, i64)> {
        let covering = self.approvals.iter().filter(|a| a.covers(run, now));
        let approval = covering.max_by_key(|a| a.expires_ms)?;
        Some((&approval.digest, approval.expires_ms))
    }

    // The approval that admitted this run, unless the server has another now.
    fn approval(&self, run: &Run) -> Option<&Approval> {
        let digest = run.enrollment.as_ref()?;
        self.approvals.iter().find(|a| a.digest == *digest)
    }

    /// When the approval of this run ends, if it still covers the run.
    pub fn authorized_until(&self, run: &Run, now: i64) -> Option<i64> {
        let approval = self.approval(run).filter(|a| a.covers(run, now))?;
        Some(approval.expires_ms)
    }

    pub fn authorizes(&self, run: &Run, now: i64) -> bool {
        self.authorized_until(run, now).is_some()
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
        self.slots
    }

    pub fn executor(&self) -> &str {
        &self.executor
    }

    // Without its approval nothing says which text of a run may be shown.
    pub(super) fn visible(&self, run: &Run) -> Visible {
        match self.approval(run) {
            Some(approval) if approval.log_text => Visible::Text,
            Some(approval) => Visible::Lines(approval.log_lines.clone()),
            None => Visible::Lines(Vec::new()),
        }
    }

    /// The proxy for the jobs of this run, if its approval opens any server.
    pub(super) fn proxy(&self, run: &Run) -> Option<&'static str> {
        let network = &self.approval(run)?.network;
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
                self.image.clone(),
                self.fence_image.clone(),
                super::sandbox::Resources {
                    instance: "compute-2",
                    slots: u64::from(self.slots()),
                    memory_bytes: executor_memory_bytes(self.slots()),
                },
            )
            .map_err(Error::sdk)?,
        );
        let executor = super::watchdog::Watchdog::install(
            self.approvals
                .iter()
                .map(|a| (a.digest.clone(), a.network.clone().into()))
                .collect(),
            self.key.verifying_key(),
            &self.image,
            &self.fence_image,
            architecture()?,
            self.slots(),
            self.server.clone(),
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
