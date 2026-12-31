use openidconnect::IssuerUrl;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use url::{Host, Url};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

pub(crate) const MAX_OUTBOUND_WEBHOOKS: usize = 20;

/// Server listeners, object-storage root, and browser identity configuration.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub management_listen: SocketAddr,
    pub storage: StorageConfig,
    pub cells: CellsConfig,
    #[serde(default)]
    pub import: ImportConfig,
    pub auth: Option<OidcConfig>,
    pub downloads: Option<DownloadConfig>,
    #[serde(default)]
    pub pipelines: Vec<PipelineBinding>,
    #[serde(default)]
    pub agent_profiles: Vec<AgentProfile>,
    pub notification_email: Option<NotificationEmailConfig>,
    #[serde(default)]
    pub outbound_webhooks: Vec<WebhookDestination>,
    /// S3 gateway configuration this process serves beside the application.
    /// The gateway keeps its own listeners, logical repositories, and access
    /// keys, exactly as when it runs standalone.
    pub s3_gateway: Option<PathBuf>,
    pub s3: Option<S3Config>,
    pub huggingface: Option<HuggingFaceConfig>,
    /// Per-replica background dataset slots. Zero leaves all dataset work to peers.
    pub dataset_workers: Option<usize>,
    pub billing: Option<crate::BillingConfig>,
}

/// Operator approval for a single private repository and ownership epoch.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentProfile {
    pub id: String,
    pub repository: uuid::Uuid,
    pub owner_epoch: u32,
    pub provider: AgentProvider,
    pub credential_file: PathBuf,
    pub retention: String,
    pub max_input_tokens: u32,
    pub max_output_tokens: u32,
    pub max_spend_microusd: u64,
    pub max_tool_calls: u8,
    pub execution: Option<AgentExecution>,
}

/// Shared spending policy for all approved repositories in one organization.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentOrganizationBudget {
    pub id: uuid::Uuid,
    pub version: u64,
    pub spend_microusd: u64,
    pub actor_spend_microusd: u64,
}

/// Explicit paid execution approval. Rates bound all billable input and output.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentExecution {
    /// Allow private text edits and a separately reviewed branch and draft PR.
    #[serde(default)]
    pub review_edits: bool,
    /// Allow author-controlled Chromium previews in a browser-approved offline image.
    #[serde(default)]
    pub browser_preview: bool,
    /// SHA-256 of the approved offline catalog. Allows command output in model requests.
    pub sandbox_catalog: Option<String>,
    /// Lifetime from admission, including human review. Defaults to ten minutes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_minutes: Option<u16>,
    /// Wall time per offline command. Requires an approved sandbox catalog.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_seconds: Option<u16>,
    /// Permit explicit selection of published review feedback and failed job logs.
    #[serde(default)]
    pub review_context: bool,
    pub node: PathBuf,
    pub worker_directory: PathBuf,
    pub rate_version: String,
    pub input_microusd_per_million: u64,
    pub output_microusd_per_million: u64,
    pub actor_spend_microusd: u64,
    pub repository_spend_microusd: u64,
    /// Required only for an organization-owned repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_budget: Option<AgentOrganizationBudget>,
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) fixture_port: Option<u16>,
}

/// Fixed API and model pairs. The browser can select only an approved profile.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub enum AgentProvider {
    #[serde(rename = "deepseek-flash")]
    DeepSeekFlash,
    #[serde(rename = "gpt-5.3-codex")]
    Gpt53Codex,
    #[serde(rename = "claude-sonnet-4-6")]
    ClaudeSonnet46,
}

/// Viewer origin for the CDN-fronted logical-file download service.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadConfig {
    pub url: Url,
}

/// The S3 listener serving catalog repositories to accounts' S3 access keys.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Config {
    pub listen: SocketAddr,
    /// The root URL S3 clients use. Hosts below it select a bucket with
    /// virtual-hosted addressing; every other host uses path-style addressing.
    pub url: Option<Url>,
}

/// The Hugging Face Hub listener serving catalog repositories to Hub clients
/// with accounts' personal access tokens.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HuggingFaceConfig {
    pub listen: SocketAddr,
    /// The root URL Hub clients use as their endpoint. URLs the listener
    /// returns start with it; without it they follow the request's host.
    pub url: Option<Url>,
}

/// Operator-approved outbound receiver for one repository UUID.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookDestination {
    pub repository: uuid::Uuid,
    pub url: Url,
}

/// Explicit sender and credentials for the notification email provider.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationEmailConfig {
    pub from: String,
    pub api_key_file: PathBuf,
}

/// One trusted CI pipeline available to a repository administrator.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum PipelineBinding {
    Buildkite(BuildkiteBinding),
    GithubActions(GitHubActionsBinding),
    External(ExternalBinding),
}

impl PipelineBinding {
    /// Binding ID and the Crab repository whose administrators may connect it.
    pub(crate) fn scope(&self) -> (uuid::Uuid, uuid::Uuid) {
        match self {
            Self::Buildkite(binding) => (binding.id, binding.crab_repository),
            Self::GithubActions(binding) => (binding.id, binding.crab_repository),
            Self::External(binding) => (binding.id, binding.crab_repository),
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Buildkite(binding) => {
                binding.settings.valid() && !binding.token_file.as_os_str().is_empty()
            }
            Self::GithubActions(binding) => {
                binding.settings.valid() && !binding.private_key_file.as_os_str().is_empty()
            }
            Self::External(binding) => {
                binding.settings.valid() && !binding.token_file.as_os_str().is_empty()
            }
        }
    }
}

pub(crate) fn pinned(branch: &str, commit: &str) -> bool {
    branch.len() <= 255
        && valid_repository_branch(branch)
        && commit.len() == 40
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && commit.bytes().any(|byte| byte != b'0')
}

/// An operator-approved job served by an external CI connector.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalBinding {
    pub id: uuid::Uuid,
    pub crab_repository: uuid::Uuid,
    pub token_file: PathBuf,
    #[serde(flatten)]
    pub settings: ExternalJob,
}

/// Job identity shared by operator and repository configurations.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalJob {
    pub label: String,
    pub endpoint: Url,
    pub job: String,
    pub revision: String,
}

impl ExternalJob {
    pub(crate) fn valid(&self) -> bool {
        !self.label.is_empty()
            && self.label.len() <= 100
            && self.label.trim() == self.label
            && !self.label.chars().any(char::is_control)
            && self.endpoint.as_str().len() <= 2048
            && self.endpoint.query().is_none()
            && validate_identity_url(&self.endpoint, true).is_ok()
            && [&self.job, &self.revision].into_iter().all(|value| {
                !value.is_empty()
                    && value.len() <= 128
                    && value.bytes().all(|byte| byte.is_ascii_graphic())
            })
    }
}

/// A Buildkite pipeline that Crab starts on a pinned control commit.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildkiteBinding {
    pub id: uuid::Uuid,
    pub crab_repository: uuid::Uuid,
    pub token_file: PathBuf,
    #[serde(flatten)]
    pub settings: BuildkiteJob,
}

/// Job identity shared by operator and repository configurations.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BuildkiteJob {
    pub organization: String,
    pub pipeline: String,
    pub pipeline_id: uuid::Uuid,
    pub branch: String,
    pub commit: String,
}

impl BuildkiteJob {
    pub(crate) fn valid_slug(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 100
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }

    pub(crate) fn valid(&self) -> bool {
        !self.pipeline_id.is_nil()
            && Self::valid_slug(&self.organization)
            && Self::valid_slug(&self.pipeline)
            && pinned(&self.branch, &self.commit)
    }
}

/// A GitHub Actions workflow that Crab dispatches with the operator's GitHub
/// App on a pinned control commit.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubActionsBinding {
    pub id: uuid::Uuid,
    pub crab_repository: uuid::Uuid,
    pub private_key_file: PathBuf,
    #[serde(flatten)]
    pub settings: GitHubActionsJob,
}

/// Job identity shared by operator and repository configurations.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubActionsJob {
    pub app_id: u64,
    pub installation: u64,
    /// `owner/name` of the GitHub repository that holds the workflow.
    pub repository: String,
    pub repository_id: u64,
    pub workflow: u64,
    pub branch: String,
    pub commit: String,
}

impl GitHubActionsJob {
    pub(crate) fn valid(&self) -> bool {
        [
            self.app_id,
            self.installation,
            self.repository_id,
            self.workflow,
        ]
        .into_iter()
        .all(|value| crate::app::number(value).is_ok())
            && self
                .repository
                .split_once('/')
                .is_some_and(|(owner, name)| {
                    [owner, name].into_iter().all(valid_repository_component)
                })
            && pinned(&self.branch, &self.commit)
    }
}

/// Outbound Git source policy for the browser import service.
///
/// Hosts are matched exactly after lower-casing. An explicit allowlist keeps
/// the server from becoming an unrestricted internal-network fetch proxy while
/// still allowing operators to import from GitHub, GitLab, Gitea, or a private
/// Git service.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportConfig {
    #[serde(default = "default_import_allowed_hosts")]
    pub allowed_hosts: Vec<String>,
}

impl Default for ImportConfig {
    fn default() -> Self {
        Self {
            allowed_hosts: default_import_allowed_hosts(),
        }
    }
}

fn default_import_allowed_hosts() -> Vec<String> {
    vec!["github.com".to_owned()]
}

/// Provider-neutral object-storage root containing the repository catalog.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    pub url: String,
    /// S3 signing region; when absent, use the provider environment configuration.
    #[serde(default)]
    pub region: Option<String>,
    /// Delegate large LFS payload transfers to short-lived HTTPS S3 URLs.
    #[serde(default)]
    pub lfs_transfer_origin: Option<Url>,
    /// Operator routes indexed by exact physical repository prefix.
    #[cfg(feature = "provider-cdn")]
    #[serde(default)]
    pub cdn: std::collections::BTreeMap<String, crab_auth_store::operator_cdn::OperatorCdn>,
}

/// Local Cell storage and private fleet identity configuration.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellsConfig {
    /// Optional signed approval for the dedicated Actions sandbox.
    pub actions_executor: Option<ActionsExecutorConfig>,
    /// A dedicated, single-slot offline AgentSandbox host.
    pub agent_executor: Option<AgentExecutorConfig>,
    pub data_dir: PathBuf,
    pub local_disk_limit_bytes: u64,
    pub peer_advertise: Url,
    #[serde(default)]
    pub failure_zone: Option<String>,
    #[serde(default)]
    pub peer_tls_server_name: Option<String>,
    pub peer_certificate: PathBuf,
    pub peer_private_key: PathBuf,
    pub peer_ca: PathBuf,
    #[serde(default)]
    pub durability: CellDurabilityMode,
    /// Path to the local voter manifest for an explicitly provisioned cluster.
    pub quorum: Option<PathBuf>,
}

/// Signed offline image pair and the local executor signing identity.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentExecutorConfig {
    pub release_key: String,
    pub catalog: PathBuf,
    pub catalog_signature: PathBuf,
    pub server_source: String,
    pub signing_key: PathBuf,
}

impl CellsConfig {
    pub(crate) fn local_action_slots(&self) -> u8 {
        self.actions_executor
            .as_ref()
            .filter(|executor| executor.placement == ActionsPlacement::Local)
            .map_or(0, |executor| executor.slots)
    }
}

/// Whether this peer advertises native sandbox capacity.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ActionsPlacement {
    #[default]
    Local,
    Remote,
}

/// Local trust root and key material for one signed Actions deployment.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionsExecutorConfig {
    #[serde(default)]
    pub placement: ActionsPlacement,
    #[serde(default = "default_actions_slots")]
    pub slots: u8,
    pub release_key: String,
    pub server_source: String,
    pub catalog: PathBuf,
    pub catalog_signature: PathBuf,
    pub issuer: String,
    /// The directory of the documents that the issuer signed. The server
    /// follows its changes.
    pub approvals: PathBuf,
    /// The image that jobs run in, if it is not the one of the release.
    pub image: Option<String>,
    pub signing_key: PathBuf,
}

pub(crate) fn default_actions_slots() -> u8 {
    1
}

impl ActionsExecutorConfig {
    pub(crate) fn valid_slots(&self) -> bool {
        (1..=crate::cells::actions::JOB_LIMIT).contains(&usize::from(self.slots))
    }
}

/// Proof required before the Cell runtime acknowledges a mutation.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CellDurabilityMode {
    /// Require Cellule to publish the transaction to the bucket before acknowledging it.
    #[default]
    // Container setup reads the previous server.toml before refreshing a persisted volume.
    #[serde(alias = "object")]
    Bucket,
    /// Allow Cellule to acknowledge a transaction after follower log flushes.
    Fleet,
    /// Commit Cell changes to a majority of the three Raft voters.
    Quorum,
}

/// One resolved repository from the durable application catalog.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryConfig {
    pub owner: String,
    pub name: String,
    pub bucket: String,
    pub prefix: String,
    #[serde(default = "default_repository_branch")]
    pub default_branch: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub members: Vec<RepositoryMember>,
    #[serde(default)]
    pub groups: Vec<RepositoryGroup>,
    #[serde(default)]
    pub protected_branches: Vec<BranchProtection>,
}

/// An exact branch whose direct updates are disabled.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BranchProtection {
    pub branch: String,
    #[serde(default)]
    pub required_approvals: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub required_code_owner_reviews: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub require_last_push_approval: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub require_conversation_resolution: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub require_up_to_date: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub require_merge_queue: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub require_linear_history: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub allow_deletions: bool,
    #[serde(default)]
    pub required_checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub required_integrations: Vec<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub required_workflows: Vec<uuid::Uuid>,
}

/// A provider subject's explicit repository permission.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RepositoryMember {
    pub subject: String,
    pub name: String,
    pub access: RepositoryAccess,
}

impl RepositoryMember {
    pub(crate) fn access_for(members: &[Self], subject: &str) -> Option<RepositoryAccess> {
        members
            .iter()
            .find(|member| member.subject == subject)
            .map(|member| member.access)
    }
}

/// An exact signed OIDC group identifier's repository permission.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RepositoryGroup {
    pub group: String,
    pub access: RepositoryAccess,
}

/// Repository access, ordered from read-only through repository administration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum RepositoryAccess {
    Read,
    Triage,
    Moderate,
    Write,
    Maintain,
    Admin,
}

impl Config {
    /// Read and validate configuration without loading or exposing credentials.
    pub fn read(path: &Path) -> Result<Self> {
        let config: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        config.validate()?;
        Ok(config)
    }

    /// Reads the S3 gateway configuration this process hosts, if any.
    pub fn s3_gateway(&self) -> Result<Option<crab_s3_gateway::Config>> {
        let Some(path) = &self.s3_gateway else {
            return Ok(None);
        };
        let gateway = crab_s3_gateway::Config::read(path)?;
        // Report a shared address as configuration, not as a bind failure
        // midway through startup.
        let own = [
            Some(self.listen),
            Some(self.management_listen),
            self.s3.as_ref().map(|s3| s3.listen),
            self.huggingface.as_ref().map(|hub| hub.listen),
        ];
        if [gateway.listen, gateway.management_listen]
            .iter()
            .any(|address| own.contains(&Some(*address)))
        {
            return Err(Error::Config(
                "S3 gateway listeners must differ from the server's own listeners",
            ));
        }
        Ok(Some(gateway))
    }

    /// Replaces the node-specific host advertised by the Cell peer listener.
    pub fn set_peer_advertise_host(&mut self, host: &str) -> Result<()> {
        let ipv6 = host
            .parse::<std::net::Ipv6Addr>()
            .ok()
            .map(|address| format!("[{address}]"));
        self.cells
            .peer_advertise
            .set_host(Some(ipv6.as_deref().unwrap_or(host)))
            .map_err(|_| Error::Config("Cell peer advertise host is invalid"))?;
        self.validate()
    }

    /// Overrides the region advertised by the native Cellar node.
    pub fn set_cell_failure_zone(&mut self, zone: Option<&str>) -> Result<()> {
        if let Some(zone) = zone {
            self.cells.failure_zone = Some(zone.into());
        }
        self.validate()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if !self.agent_profiles.is_empty() {
            if self.auth.is_none() {
                return Err(Error::Config(
                    "agent profiles require browser authentication",
                ));
            }
            crate::api::agents::validate(&self.agent_profiles)?;
            if self.cells.agent_executor.is_none()
                && self.agent_profiles.iter().any(|p| {
                    p.execution
                        .as_ref()
                        .is_some_and(|e| e.sandbox_catalog.is_some())
                })
            {
                return Err(Error::Config(
                    "sandbox_catalog requires cells.agent_executor",
                ));
            }
        }
        if self.dataset_workers.is_some_and(|n| n > 4)
            || (self.dataset_workers == Some(0)
                && self.cells.durability != crate::CellDurabilityMode::Fleet)
        {
            return Err(Error::Config(
                "dataset_workers accepts 1–4 slots, or 0 on a fleet replica",
            ));
        }
        if !self.outbound_webhooks.is_empty() {
            let mut receivers = HashSet::new();
            let mut counts = HashMap::new();
            if !self
                .auth
                .as_ref()
                .is_some_and(|auth| auth.state_key_file.is_some())
                || !self.outbound_webhooks.iter().all(|hook| {
                    let count = counts.entry(hook.repository).or_insert(0);
                    *count += 1;
                    !hook.repository.is_nil()
                        && receivers.insert((hook.repository, hook.url.as_str()))
                        && *count <= MAX_OUTBOUND_WEBHOOKS
                        && hook.url.as_str().len() <= 1024
                        && hook.url.scheme() == "https"
                        && hook.url.host().is_some()
                        && hook.url.username().is_empty()
                        && hook.url.password().is_none()
                        && hook.url.query().is_none()
                        && hook.url.fragment().is_none()
                })
            {
                return Err(Error::Config(
                    "outbound webhooks require a shared auth state key and up to 20 distinct HTTPS receivers without credentials, query, or fragment per repository",
                ));
            }
        }
        if !self.pipelines.is_empty() {
            let mut bindings = HashSet::new();
            if self
                .auth
                .as_ref()
                .is_none_or(|auth| auth.state_key_file.is_none())
                || !self.pipelines.iter().all(|binding| {
                    let (id, repository) = binding.scope();
                    !id.is_nil() && bindings.insert(id) && !repository.is_nil() && binding.valid()
                })
            {
                return Err(Error::Config(
                    "CI pipelines require a shared auth state key and unique, exact bindings",
                ));
            }
        }
        if self.listen == self.management_listen {
            return Err(Error::Config(
                "public and management listeners must be different",
            ));
        }
        if self.billing.is_some()
            && (self.huggingface.is_some() || self.downloads.is_some() || self.s3_gateway.is_some())
        {
            return Err(Error::Config(
                "Managed billing requires the Hugging Face, CDN download, and standalone S3 gateway listeners to be disabled",
            ));
        }
        if let Some(s3) = &self.s3 {
            validate_s3(s3, self)?;
        }
        if let Some(hub) = &self.huggingface {
            validate_huggingface(hub, self)?;
        }
        if let Some(downloads) = &self.downloads {
            validate_identity_url(&downloads.url, false)?;
            if downloads.url.path() != "/"
                || downloads.url.query().is_some()
                || self.auth.as_ref().is_none_or(|auth| {
                    auth.state_key_file.is_none()
                        || auth.public_url.origin() == downloads.url.origin()
                })
            {
                return Err(Error::Config(
                    "downloads.url requires a separate HTTPS origin and auth.state_key_file",
                ));
            }
        }
        validate_cells(
            &self.cells,
            self.management_listen,
            env!("CRAB_SERVICE_SOURCE_SHA"),
        )?;
        validate_import(&self.import)?;
        let storage = crab_git::url::ObjectUrl::parse(&self.storage.url)
            .map_err(|_| Error::Config("storage.url must be a valid raw cloud URL"))?;
        if storage.form != crab_git::url::UrlForm::Raw
            || storage.cloud == crab_git::url::Cloud::Local
            || storage.prefix.is_empty()
        {
            return Err(Error::Config(
                "storage.url must use s3://, gs://, or az:// with a nonempty root prefix",
            ));
        }
        if let Some(origin) = &self.storage.lfs_transfer_origin
            && (storage.cloud != crab_storage::StorageProviderKind::S3
                || !root_url(origin)
                || origin.scheme() != "https"
                || self
                    .auth
                    .as_ref()
                    .is_none_or(|auth| auth.public_url.origin() == origin.origin()))
        {
            return Err(Error::Config(
                "storage.lfs_transfer_origin requires S3 storage, authentication and a separate HTTPS origin",
            ));
        }
        if let Some(region) = &self.storage.region
            && (storage.cloud != crab_storage::StorageProviderKind::S3
                || region.is_empty()
                || region.len() > 63
                || !region
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
        {
            return Err(Error::Config("storage.region must be an S3 signing region"));
        }
        #[cfg(feature = "provider-cdn")]
        {
            if self.billing.is_some() && !self.storage.cdn.is_empty() {
                return Err(Error::Config(
                    "Managed billing requires provider CDN routes to be disabled",
                ));
            }
            let selection = crate::storage_root::StorageRoot::selection(&self.storage)?;
            let parent = format!("{}/", selection.repo_prefix);
            let mut viewer_paths = HashSet::new();
            for (prefix, binding) in &self.storage.cdn {
                if !prefix.starts_with(&parent) {
                    return Err(Error::Config(
                        "CDN repository must be under the configured storage root",
                    ));
                }
                if !viewer_paths.insert(binding.validate(prefix)?) {
                    return Err(Error::Config("CDN viewer path is bound more than once"));
                }
            }
        }
        if let Some(auth) = &self.auth {
            validate_identity_url(&auth.public_url, true)?;
            validate_identity_url(auth.issuer.url(), auth.public_url.scheme() == "http")?;
            if auth.public_url.path() != "/"
                || auth.public_url.query().is_some()
                || auth.issuer.url().query().is_some()
                || auth.client_id.is_empty()
            {
                return Err(Error::Config(
                    "browser authentication requires a client ID, an issuer without query parameters, and a public URL without a path or query",
                ));
            }
            if auth.scim_token_file.is_some() && auth.provider != AuthProvider::Oidc {
                return Err(Error::Config(
                    "SCIM user provisioning requires OIDC sign-in",
                ));
            }
            if auth.provider == AuthProvider::GitHub {
                if auth.client_secret_file.is_none() {
                    return Err(Error::Config(
                        "GitHub OAuth requires auth.client_secret_file",
                    ));
                }
                let github = auth.github.clone().unwrap_or_default();
                for endpoint in [
                    github.authorize_url.as_str(),
                    github.token_url.as_str(),
                    github.api_url.as_str(),
                ] {
                    let endpoint = Url::parse(endpoint).map_err(|_| {
                        Error::Config("GitHub OAuth endpoints must be valid identity URLs")
                    })?;
                    validate_identity_url(&endpoint, auth.public_url.scheme() == "http")?;
                }
                let api_url = Url::parse(&github.api_url).map_err(|_| {
                    Error::Config("GitHub OAuth endpoints must be valid identity URLs")
                })?;
                if !api_url.path().ends_with('/') {
                    return Err(Error::Config("GitHub OAuth api_url must end with a slash"));
                }
            }
            if auth.public_url.scheme() == "http" && !self.listen.ip().is_loopback() {
                return Err(Error::Config(
                    "HTTP identity development requires a loopback listener",
                ));
            }
            if !self.listen.ip().is_loopback() && auth.state_key_file.is_none() {
                return Err(Error::Config(
                    "browser authentication beyond loopback requires auth.state_key_file",
                ));
            }
        } else if !self.listen.ip().is_loopback() {
            return Err(Error::Config(
                "browser authentication is required beyond loopback",
            ));
        }
        if let Some(email) = &self.notification_email
            && (self.auth.is_none()
                || email.api_key_file.as_os_str().is_empty()
                || !crate::cells::directory::notifications::email::valid_address(&email.from))
        {
            return Err(Error::Config(
                "notification email requires browser authentication, a sender address, and an API-key file",
            ));
        }
        Ok(())
    }
}

fn validate_import(import: &ImportConfig) -> Result<()> {
    if import.allowed_hosts.is_empty() || import.allowed_hosts.len() > 128 {
        return Err(Error::Config(
            "import.allowed_hosts must contain between 1 and 128 hosts",
        ));
    }
    let mut seen = HashSet::new();
    for value in &import.allowed_hosts {
        let normalized = value.trim().to_ascii_lowercase();
        if normalized != *value
            || normalized.is_empty()
            || normalized.len() > 253
            || !seen.insert(normalized.clone())
        {
            return Err(Error::Config(
                "import.allowed_hosts must contain unique lower-case host names",
            ));
        }
        let host = Host::parse(&normalized)
            .map_err(|_| Error::Config("import.allowed_hosts contains an invalid host"))?;
        if matches!(host, Host::Domain(domain) if domain.is_empty()) {
            return Err(Error::Config(
                "import.allowed_hosts contains an invalid host",
            ));
        }
    }
    Ok(())
}

fn validate_s3(s3: &S3Config, config: &Config) -> Result<()> {
    if [config.listen, config.management_listen].contains(&s3.listen) {
        return Err(Error::Config(
            "s3.listen must differ from listen and management_listen",
        ));
    }
    // Access key secrets derive from the shared state key, so every replica
    // verifies the same signatures.
    if config
        .auth
        .as_ref()
        .is_none_or(|auth| auth.state_key_file.is_none())
    {
        return Err(Error::Config(
            "S3 access requires browser authentication with a shared state key",
        ));
    }
    if s3.url.as_ref().is_some_and(|url| !root_url(url)) {
        return Err(Error::Config(
            "s3.url must be an HTTP or HTTPS root URL without credentials",
        ));
    }
    Ok(())
}

fn validate_huggingface(hub: &HuggingFaceConfig, config: &Config) -> Result<()> {
    if [
        Some(config.listen),
        Some(config.management_listen),
        config.s3.as_ref().map(|s3| s3.listen),
    ]
    .contains(&Some(hub.listen))
    {
        return Err(Error::Config(
            "huggingface.listen must differ from the server's other listeners",
        ));
    }
    // Personal access tokens need sign-in, and Xet access tokens derive from
    // the shared state key, so every replica verifies them.
    if config
        .auth
        .as_ref()
        .is_none_or(|auth| auth.state_key_file.is_none())
    {
        return Err(Error::Config(
            "Hugging Face access requires browser authentication with a shared state key",
        ));
    }
    if hub.url.as_ref().is_some_and(|url| !root_url(url)) {
        return Err(Error::Config(
            "huggingface.url must be an HTTP or HTTPS root URL without credentials",
        ));
    }
    Ok(())
}

/// Whether `url` is an HTTP or HTTPS root URL without credentials.
fn root_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn validate_cells(
    cells: &CellsConfig,
    management_listen: SocketAddr,
    build_source: &str,
) -> Result<()> {
    match (&cells.quorum, cells.durability) {
        (Some(path), CellDurabilityMode::Quorum)
            if path.is_absolute()
                && cells.actions_executor.is_none()
                && cells.agent_executor.is_none() => {}
        (_, CellDurabilityMode::Quorum) => {
            return Err(Error::Config(
                "quorum requires an absolute cells.quorum voter manifest and no Actions or Agent executor",
            ));
        }
        (Some(_), _) => return Err(Error::Config("cells.quorum requires quorum durability")),
        _ => {}
    }
    // Enrollment independently matches the signed catalog to this pin. A
    // controller without Docker must run the same revision as its runners.
    if let Some(agent) = &cells.agent_executor
        && (cells.actions_executor.is_some()
            || build_source.len() != 40
            || agent.server_source != build_source
            || !agent.signing_key.is_absolute()
            || !agent.catalog.is_absolute()
            || !agent.catalog_signature.is_absolute())
    {
        return Err(Error::Config(
            "AgentSandbox needs a dedicated host, absolute paths and the full server build revision",
        ));
    }
    if let Some(executor) = &cells.actions_executor {
        if !executor.valid_slots() {
            return Err(Error::Config("cells.actions_executor.slots must be 1 or 2"));
        }
        // service_metadata emits lowercase hex (40 or 64 digits) or "unknown".
        if build_source.len() != 40 {
            return Err(Error::Config(
                "Actions requires crab-server built with GIT_SHA set to the full 40-digit server commit",
            ));
        }
        if executor.server_source != build_source {
            return Err(Error::Config(
                "cells.actions_executor.server_source must match the crab-server build revision",
            ));
        }
    }
    if !cells.data_dir.is_absolute()
        || !cells.peer_certificate.is_absolute()
        || !cells.peer_private_key.is_absolute()
        || !cells.peer_ca.is_absolute()
    {
        return Err(Error::Config(
            "Cell data and peer identity paths must be absolute",
        ));
    }
    if cells.local_disk_limit_bytes == 0 {
        return Err(Error::Config(
            "cells.local_disk_limit_bytes must be greater than zero",
        ));
    }
    let endpoint = &cells.peer_advertise;
    if endpoint.scheme() != "https"
        || endpoint.host().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.path() != "/"
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || endpoint.port_or_known_default() != Some(management_listen.port())
        || endpoint.as_str().len() > 512
    {
        return Err(Error::Config(
            "cells.peer_advertise must be a root HTTPS URL on management_listen",
        ));
    }
    if let Some(name) = cells.peer_tls_server_name.as_deref()
        && (name.trim() != name
            || name.is_empty()
            || name.len() > 253
            || !matches!(Host::parse(name), Ok(Host::Domain(_))))
    {
        return Err(Error::Config(
            "cells.peer_tls_server_name must be a DNS name without a port",
        ));
    }
    if let Some(label) = cells.failure_zone.as_deref()
        && (label.is_empty()
            || label.len() > 256
            || label.trim() != label
            || label.chars().any(char::is_control))
    {
        return Err(Error::Config(
            "Cell region labels must be nonempty text of at most 256 bytes",
        ));
    }
    Ok(())
}

pub(crate) fn validate_repository(repository: &RepositoryConfig) -> Result<()> {
    let mut groups = HashSet::new();
    if repository.groups.len() > 100
        || repository
            .groups
            .iter()
            .any(|grant| !valid_group(&grant.group) || !groups.insert(&grant.group))
    {
        return Err(Error::Config(
            "repository groups require at most 100 unique exact OIDC group identifiers of at most 512 bytes",
        ));
    }
    let mut subjects = HashSet::new();
    let mut member_names = HashSet::new();
    for member in &repository.members {
        if member.subject.trim() != member.subject
            || member.subject.is_empty()
            || member.subject.chars().count() > 512
            || member.subject.chars().any(char::is_control)
            || !subjects.insert(&member.subject)
            || member.name.trim() != member.name
            || member.name.is_empty()
            || member.name.chars().count() > 160
            || member.name.chars().any(char::is_control)
            || !member_names.insert(member.name.to_lowercase())
        {
            return Err(Error::Config(
                "repository members require unique OIDC subjects of at most 512 characters and unique names of at most 160 characters",
            ));
        }
    }
    if !valid_branch_protections(&repository.protected_branches) {
        return Err(Error::Config(
            "protected branches require at most 100 unique valid names, at most 20 approvals, and at most 50 unique check names",
        ));
    }
    if reserved_owner(&repository.owner) {
        return Err(Error::Config(
            "repository owner conflicts with a server route",
        ));
    }
    for value in [&repository.owner, &repository.name] {
        if !valid_repository_component(value) {
            return Err(Error::Config(
                "repository owner and name must be URL-safe identifiers",
            ));
        }
    }
    if repository.bucket.is_empty() || repository.prefix.is_empty() {
        return Err(Error::Config("repository bucket and prefix are required"));
    }
    if !valid_repository_branch(&repository.default_branch) {
        return Err(Error::Config(
            "repository default_branch must be a valid short branch name",
        ));
    }
    Ok(())
}

pub(crate) fn valid_repository_description(value: &str) -> bool {
    value.chars().count() <= 350 && !value.chars().any(char::is_control)
}

/// Whether a repository owner would shadow a top-level server route, or an
/// S3 bucket the server keeps for a repository's table storage.
pub(crate) fn reserved_owner(owner: &str) -> bool {
    matches!(
        owner,
        "api" | "assets" | "auth" | "git" | "-" | "healthz" | "readyz" | "integrityz" | "livez"
    ) || crate::iceberg::tree::bucket_repository(&owner.to_ascii_lowercase()).is_some()
}

pub(crate) fn valid_repository_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

pub(crate) fn valid_group(group: &str) -> bool {
    !group.is_empty()
        && group.len() <= 512
        && group.trim() == group
        && !group.chars().any(char::is_control)
}

pub(crate) fn valid_branch_protections(rules: &[BranchProtection]) -> bool {
    if rules.len() > 100 {
        return false;
    }
    let mut protected = HashSet::new();
    rules.iter().all(|rule| {
        let reference = format!("refs/heads/{}", rule.branch);
        !rule.branch.is_empty()
            && !rule.branch.starts_with("refs/")
            && crab_git::validate_push_refname(&reference).is_ok()
            && valid_protection_requirements(
                rule.required_approvals,
                rule.require_up_to_date || rule.require_merge_queue,
                &rule.required_checks,
                &rule.required_integrations,
                &rule.required_workflows,
            )
            && protected.insert(&rule.branch)
    })
}

pub(crate) fn valid_protection_requirements(
    approvals: u8,
    require_up_to_date: bool,
    required_checks: &[String],
    required_integrations: &[uuid::Uuid],
    required_workflows: &[uuid::Uuid],
) -> bool {
    let mut checks = HashSet::new();
    let valid_ids = |ids: &[uuid::Uuid]| {
        let mut unique = HashSet::new();
        ids.len() <= 16 && ids.iter().all(|id| !id.is_nil() && unique.insert(id))
    };
    approvals <= 20
        && (!require_up_to_date
            || !required_checks.is_empty()
            || !required_integrations.is_empty()
            || !required_workflows.is_empty())
        && required_checks.len() <= 50
        && required_checks.iter().all(|check| {
            check.trim() == check
                && !check.is_empty()
                && check.chars().count() <= 100
                && !check.chars().any(char::is_control)
                && checks.insert(check.to_lowercase())
        })
        && valid_ids(required_integrations)
        && valid_ids(required_workflows)
}

pub(crate) const DEFAULT_REPOSITORY_BRANCH: &str = "main";

pub(crate) fn default_repository_branch() -> String {
    DEFAULT_REPOSITORY_BRANCH.to_owned()
}

pub(crate) fn valid_repository_branch(branch: &str) -> bool {
    !branch.starts_with("refs/")
        && crab_git::validate_push_refname(&format!("refs/heads/{branch}")).is_ok()
}

/// Browser identity provider and the application's canonical external origin.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    #[serde(default)]
    pub provider: AuthProvider,
    pub issuer: IssuerUrl,
    pub client_id: String,
    pub public_url: Url,
    pub client_secret_file: Option<PathBuf>,
    pub state_key_file: Option<PathBuf>,
    pub scim_token_file: Option<PathBuf>,
    #[serde(default)]
    pub github: Option<GitHubConfig>,
}

/// Browser authentication protocol selected for the configured identity client.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthProvider {
    #[default]
    Oidc,
    #[serde(rename = "github")]
    GitHub,
}

/// GitHub OAuth endpoints. Defaults target github.com; loopback endpoints are
/// useful for deterministic integration tests and local provider proxies.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubConfig {
    #[serde(default = "default_github_authorize_url")]
    pub authorize_url: String,
    #[serde(default = "default_github_token_url")]
    pub token_url: String,
    #[serde(default = "default_github_api_url")]
    pub api_url: String,
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self {
            authorize_url: default_github_authorize_url(),
            token_url: default_github_token_url(),
            api_url: default_github_api_url(),
        }
    }
}

fn default_github_authorize_url() -> String {
    "https://github.com/login/oauth/authorize".to_owned()
}

fn default_github_token_url() -> String {
    "https://github.com/login/oauth/access_token".to_owned()
}

fn default_github_api_url() -> String {
    "https://api.github.com/".to_owned()
}

pub(crate) fn validate_identity_url(url: &Url, allow_loopback_http: bool) -> Result<()> {
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || (allow_loopback_http && url.scheme() == "http" && loopback))
    {
        return Err(Error::Config(
            "identity URLs require HTTPS without credentials or fragments; development HTTP is loopback-only",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
