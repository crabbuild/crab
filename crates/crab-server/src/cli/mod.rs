use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use crab_server::catalog::CatalogStore;
use crab_server::{RepositoryAccess, RepositoryMember};
use crab_storage::cdn::{CdnConsumer, is_read_evidence_target, observe_service_build};
use serde::Deserialize;
use tracing_subscriber::{
    EnvFilter, Layer as _, filter::filter_fn, layer::SubscriberExt as _,
    util::SubscriberInitExt as _,
};

mod assignments;
mod ecs;
mod import_recovery;
mod lifecycle;
mod provisioning;
mod repository_upgrade;
mod security_audit;
mod setup;
#[cfg(unix)]
mod supervise;
mod teams;
mod tenants;

#[derive(Parser)]
#[command(
    version = option_env!("CRAB_SERVER_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    about = "Serve and administer Crab repositories"
)]
struct Arguments {
    #[arg(long, required_unless_present = "container_setup")]
    config: Option<PathBuf>,
    /// Prepare the private single-container profile from AWS_BUCKET and AWS credentials.
    #[arg(long, exclusive = true)]
    container_setup: bool,
    #[arg(long, global = true)]
    peer_advertise_host: Option<String>,
    #[arg(
        long,
        global = true,
        conflicts_with = "peer_advertise_host",
        help = "Read this task's awsvpc address from ECS metadata"
    )]
    peer_advertise_host_from_ecs_metadata: bool,
    #[arg(long, global = true)]
    cell_failure_zone: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

impl Arguments {
    fn validate(&self) -> crab_server::Result<()> {
        // Clap's exclusive arguments do not exclude subcommands. Reject this
        // combination before setup can suppress an intended runtime command.
        if self.container_setup && self.command.is_some() {
            return Err(crab_server::Error::Config(
                "--container-setup cannot be combined with a command",
            ));
        }
        Ok(())
    }
}

#[derive(Subcommand)]
enum Command {
    /// Run the public application and private management listeners.
    Serve,
    /// Run a private Actions executor with the management and Cellar peer listener.
    Runner,
    /// Supervise a standalone serving process and replace it after lease fencing.
    #[cfg(unix)]
    Supervise,
    /// Check private readiness, or native domain liveness when selected.
    Healthcheck {
        #[arg(long)]
        liveness: bool,
    },
    /// Validate required storage reads, lists, writes, coordination, and deletes.
    StorageProbe,
    /// Check a configured team deployment after bootstrapping its first organization.
    TeamPreflight,
    /// Bootstrap and administer tenants through private management.
    Tenants {
        #[command(subcommand)]
        command: tenants::Command,
    },
    /// Inspect or change an account's sign-in and Git access through private management.
    Accounts {
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// Prepare the issuer snapshot after draining old provisioning writers.
    Provisioning {
        #[command(subcommand)]
        command: ProvisioningCommand,
    },
    /// Create, adopt, or list cataloged repositories.
    Repository {
        #[command(subcommand)]
        command: RepositoryCommand,
    },
    /// Manage collection and audit billing coverage through private management.
    Billing {
        #[command(subcommand)]
        command: BillingCommand,
    },
    /// Inspect or administer the embedded Cell runtime.
    Cells {
        #[command(subcommand)]
        command: CellsCommand,
    },
    /// Administer the S3 gateway this server hosts.
    S3Gateway {
        #[command(subcommand)]
        command: S3GatewayCommand,
    },
}

#[derive(Subcommand)]
enum BillingCommand {
    /// Copy and verify a paused PostgreSQL ledger in Cellar without switching writers.
    StageCellar,
    /// Inspect, pause, or resume Stripe draft collection.
    Collection {
        #[arg(value_enum, default_value = "status")]
        action: CollectionAction,
    },
    /// Reconcile a Stripe invoice or draft while collection is paused.
    RecoverInvoice {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        period_start: i64,
        #[arg(long)]
        invoice: String,
    },
    /// Inspect or approve the metering deployment for enrollment.
    Deployment {
        #[arg(long, requires = "audit_digest")]
        fingerprint: Option<String>,
        #[arg(long, requires = "fingerprint")]
        audit_digest: Option<String>,
    },
    /// Inspect reserved storage or set the organization's capacity in bytes.
    Storage {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        max_bytes: Option<i64>,
    },
    /// Inspect shared upload capacity or set both organization limits.
    Uploads {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long, requires = "staging_bytes", value_parser = clap::value_parser!(i32).range(1..))]
        max_concurrent: Option<i32>,
        #[arg(long, requires = "max_concurrent", value_parser = clap::value_parser!(i64).range(1..))]
        staging_bytes: Option<i64>,
    },
    /// Inspect a worker's oldest active upload or recover one attempt after fencing the worker.
    RecoverUpload {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        worker: Option<uuid::Uuid>,
        #[arg(long, requires_all = ["worker", "reserved_bytes", "audit_digest"])]
        attempt: Option<uuid::Uuid>,
        #[arg(long, requires = "attempt", value_parser = clap::value_parser!(i64).range(0..))]
        reserved_bytes: Option<i64>,
        #[arg(long, requires = "attempt")]
        multipart: Option<uuid::Uuid>,
        #[arg(long, requires = "attempt")]
        audit_digest: Option<String>,
    },
    /// Inspect or set the organization's shared outgoing payload rate.
    Egress {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        bytes_per_second: Option<i64>,
    },
    /// Inspect the oldest fenced download or waive its unconfirmed tail after review.
    DeliveryWaiver {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        period_start: i64,
        #[arg(long, requires_all = ["confirmed_bytes", "audit_digest"])]
        attempt: Option<uuid::Uuid>,
        #[arg(long, requires = "attempt")]
        confirmed_bytes: Option<u64>,
        #[arg(long, requires = "attempt")]
        audit_digest: Option<String>,
    },
    /// Inspect a delivery month, or approve its independently audited route coverage.
    DeliveryCoverage {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        period_start: i64,
        #[arg(long)]
        audit_digest: Option<String>,
    },
    /// Inspect a storage month, or apply its independently audited manifest.
    StorageCoverage {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        period_start: i64,
        #[arg(long)]
        audit_manifest: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum CollectionAction {
    Status,
    Pause,
    Resume,
}

#[derive(Subcommand)]
enum S3GatewayCommand {
    /// Initialize the hosted gateway's configured repository prefixes.
    Initialize,
}

#[derive(Subcommand)]
enum ProvisioningCommand {
    Status,
    Prepare,
    Seal {
        #[arg(long)]
        group: uuid::Uuid,
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        team: uuid::Uuid,
        #[arg(long)]
        generation: uuid::Uuid,
        #[arg(long)]
        digest: String,
    },
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct AccountTarget {
    #[arg(long)]
    subject: Option<String>,
    #[arg(long)]
    account: Option<uuid::Uuid>,
}

#[derive(Subcommand)]
enum AccountCommand {
    /// Inspect direct member mappings, or allocate missing UUIDs for a reviewed page.
    Members {
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        expected_revision: Option<u64>,
        #[arg(long, requires = "expected_revision")]
        prepare_for_issuer: Option<String>,
    },
    /// Inspect durable PAT/S3 source preparation and state-key binding.
    CredentialStatus,
    /// Convert PAT/S3 sources after stopping old writers and backing up root and keys.
    PrepareCredentials,
    /// Inspect explicit account security-event preparation.
    SecurityAuditStatus,
    /// Convert legacy account records after stopping old writers.
    PrepareSecurityAudit,
    /// Attempt one bounded account outbox reconciliation frame.
    ReconcileSecurityAudit,
    /// Inspect suspension state for a subject from the configured identity provider.
    Status {
        #[command(flatten)]
        target: AccountTarget,
    },
    /// Revoke existing credentials and deny new sign-ins for a subject.
    Suspend {
        #[command(flatten)]
        target: AccountTarget,
        #[arg(long)]
        expected_revision: u64,
    },
    /// Permit a suspended subject to sign in again with new credentials.
    Reactivate {
        #[command(flatten)]
        target: AccountTarget,
        #[arg(long)]
        expected_revision: u64,
    },
}

#[derive(Subcommand)]
enum CellsCommand {
    /// Export bounded legacy assignment records as JSON Lines for explicit mapping.
    AssignmentInventory {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Migrate subject assignments to stable actors using explicit JSON Lines mappings.
    MigrateAssignments {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        mappings_file: Option<PathBuf>,
    },
    /// Initialize the shared native actor directory without changing repositories.
    InitializeDirectory,
    /// Print the shared Directory schema and migration state.
    DirectoryStatus,
    /// Inspect the private permanent security-event sink.
    SecurityAuditStatus,
    /// Prepare the private security-event sink without historical events.
    PrepareSecurityAudit,
    /// Prepare deploy-token audit while old writers are stopped.
    PrepareDeployAudit {
        #[arg(long)]
        repository: uuid::Uuid,
    },
    /// Inspect deploy-token audit preparation and pending delivery.
    DeployAuditStatus {
        #[arg(long)]
        repository: uuid::Uuid,
    },
    /// Stream a captured security-event export through private management.
    ExportSecurityAudit {
        #[arg(long, requires = "subject")]
        issuer: Option<String>,
        #[arg(long, requires = "issuer")]
        subject: Option<String>,
        #[arg(long)]
        csv: bool,
    },
    /// Explicitly migrate the shared Directory in restartable bounded batches.
    MigrateDirectory,
    /// Register stable private account identities without creating public profiles or grants.
    RegisterAccounts {
        #[arg(long)]
        identities_file: PathBuf,
    },
    /// Initialize the Directory and bootstrap an organization with a qualified owner.
    BootstrapOrganization {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Prepare team authority for an existing organization using its current owner.
    PrepareOrganizationTeams {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        actor: uuid::Uuid,
    },
    /// Inspect native membership preparation and canonical journal admission.
    OrganizationMembershipStatus {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        actor: uuid::Uuid,
    },
    /// Prepare manual and managed source authority in bounded native frames.
    PrepareOrganizationMembership {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        actor: uuid::Uuid,
    },
    /// Prepare shared projects for an existing organization using its current owner.
    PrepareOrganizationProjects {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        actor: uuid::Uuid,
    },
    /// Inspect project preparation without changing organization data.
    OrganizationProjectsStatus {
        #[arg(long)]
        organization: uuid::Uuid,
        #[arg(long)]
        actor: uuid::Uuid,
    },
    /// Admit UUID-bound file commands with old writers stopped and backups retained.
    PrepareFileCommands {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Prepare canonical issue closure metadata in restartable bounded frames.
    PrepareIssueState {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Prepare canonical PR close/merge times in restartable bounded frames.
    PreparePullState {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Prepare project and sub-issue storage for an existing repository.
    PrepareProjects {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Rebuild derived Git projection storage with snapshot-owned collection.
    PrepareProjectionState {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Prepare release-asset receipts after stopping old writers and backing up the root.
    PrepareReleaseAssets {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Inspect release-asset receipt preparation without changing data.
    ReleaseAssetsStatus {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Prepare canonical review dismissal storage before reopening traffic.
    PrepareReviewState {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Print the resource-derived Cell admission envelope.
    Capacity {
        #[arg(long, required = true)]
        json: bool,
        #[arg(long, help = "Read the running server's startup envelope")]
        live: bool,
    },
    /// Print the running server's private Prometheus sample.
    Metrics,
    /// Print the durable control state for one repository Cell.
    Status {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Build or resume the authoritative issue/PR search index.
    RebuildSearch {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Inspect the compiled Cellar application version.
    Runtime,
}

#[derive(Subcommand)]
enum RepositoryCommand {
    /// Initialize a repository and publish it to the catalog.
    Create(CreateRepository),
    /// Publish an existing canonical Crab repository to the catalog.
    Adopt(AdoptRepository),
    /// Upgrade a cataloged Git format with all serving and direct writers stopped.
    UpgradeFormat {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
    },
    /// Inspect or queue a managed repository's retained-history cutover.
    RetireHistory {
        #[arg(long)]
        repository: uuid::Uuid,
        #[arg(long, requires = "keep_last")]
        expect_root: Option<String>,
        #[arg(long, requires = "expect_root")]
        keep_last: Option<usize>,
    },
    /// Inspect one failed import with every serving/direct/old writer stopped.
    InspectImportRecovery {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Retire only a proved unpublished import; retain its job and physical data.
    AbandonUnpublishedImport {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Replace a cataloged repository's membership.
    SetMembers(SetRepositoryMembers),
    /// Bind a repository to an organization or replace its team grants.
    SetOrganization {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Print the durable repository catalog as JSON.
    List,
}

#[derive(Args)]
struct RepositoryIdentity {
    #[arg(long)]
    owner: String,
    #[arg(long)]
    name: String,
    #[arg(long, help = "Path below storage.url, normally OWNER/NAME")]
    prefix: String,
    #[arg(long, default_value = "")]
    description: String,
    #[arg(long, help = "TOML file containing a members array, or - for stdin")]
    members_file: Option<PathBuf>,
}

#[derive(Args)]
struct CreateRepository {
    #[command(flatten)]
    identity: RepositoryIdentity,
    #[arg(long, default_value = "main")]
    default_branch: String,
}

#[derive(Args)]
struct AdoptRepository {
    #[command(flatten)]
    identity: RepositoryIdentity,
    /// Require the capsule state_digest reported by crab storage copy-content.
    #[arg(long)]
    expected_state: Option<String>,
    /// Stage a live direct repository while its current publication generation stays active.
    #[arg(long, conflicts_with = "expected_state")]
    from_generation: Option<uuid::Uuid>,
}

#[derive(Args)]
struct SetRepositoryMembers {
    #[arg(long)]
    owner: String,
    #[arg(long)]
    name: String,
    #[arg(long, help = "TOML file containing a members array, or - for stdin")]
    members_file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MembersFile {
    members: Vec<RepositoryMember>,
}

impl RepositoryIdentity {
    fn members(&self, authenticated: bool) -> crab_server::Result<Vec<RepositoryMember>> {
        let members = match &self.members_file {
            None => Vec::new(),
            Some(path) => members_from_path(path)?,
        };
        validate_members(members, authenticated)
    }
}

fn members_from_path(path: &Path) -> crab_server::Result<Vec<RepositoryMember>> {
    if path == Path::new("-") {
        return read_members(std::io::stdin().lock());
    }
    read_members(std::fs::File::open(path)?)
}

fn validate_members(
    members: Vec<RepositoryMember>,
    authenticated: bool,
) -> crab_server::Result<Vec<RepositoryMember>> {
    if authenticated
        && !members
            .iter()
            .any(|member| member.access == RepositoryAccess::Admin)
    {
        return Err(crab_server::Error::Config(
            "authenticated repositories require at least one admin member",
        ));
    }
    Ok(members)
}

fn read_members(mut reader: impl Read) -> crab_server::Result<Vec<RepositoryMember>> {
    let mut source = String::new();
    reader.read_to_string(&mut source)?;
    Ok(toml::from_str::<MembersFile>(&source)?.members)
}

pub(super) async fn run() -> crab_server::Result<()> {
    let output = tracing_subscriber::fmt::layer()
        .with_target(false)
        .with_writer(std::io::stderr)
        .with_filter(filter_fn(|event| {
            !is_read_evidence_target(event.target())
                && crab_s3_gateway::log_event_is_safe(event.target(), event.level())
        }));
    let evidence = tracing_subscriber::fmt::layer()
        .json()
        .with_current_span(false)
        .with_span_list(false)
        .with_writer(std::io::stderr)
        .with_filter(filter_fn(|event| is_read_evidence_target(event.target())));
    tracing_subscriber::registry()
        .with(output)
        .with(evidence)
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .try_init()
        .map_err(|source| crab_server::Error::Logging {
            source: Box::new(source),
        })?;
    let arguments = Arguments::parse();
    arguments.validate()?;
    if arguments.container_setup {
        setup::run().await?;
        return Ok(());
    }
    let path = arguments
        .config
        .as_deref()
        .ok_or(crab_server::Error::Config("--config is required"))?;
    let mut config = crab_server::Config::read(path)?;
    if let Some(host) = arguments.peer_advertise_host.as_deref() {
        config.set_peer_advertise_host(host)?;
    } else if arguments.peer_advertise_host_from_ecs_metadata {
        config.set_peer_advertise_host(&ecs::peer_advertise_host().await?)?;
    }
    config.set_cell_failure_zone(arguments.cell_failure_zone.as_deref())?;
    match arguments.command.unwrap_or(Command::Serve) {
        Command::Serve => {
            let observe = |consumer| {
                observe_service_build(
                    consumer,
                    env!("CRAB_SERVICE_SOURCE_SHA"),
                    env!("CRAB_SERVICE_TARGET"),
                    env!("CRAB_SERVICE_PROFILE"),
                    env!("CRAB_SERVICE_FEATURES"),
                );
            };
            observe(CdnConsumer::Server);
            if config.s3_gateway.is_some() {
                observe(CdnConsumer::S3Gateway);
            }
            crab_server::serve(config).await
        }
        Command::Runner => crab_server::runner(config).await,
        #[cfg(unix)]
        Command::Supervise => supervise::run(path, &config).await,
        Command::Healthcheck { liveness } => healthcheck(&config, liveness).await,
        Command::StorageProbe => crab_server::probe_storage(&config).await,
        Command::TeamPreflight => team_preflight(&config).await,
        Command::Tenants { command } => tenants::run(&config, command).await,
        Command::Accounts { command } => accounts(&config, command).await,
        Command::Provisioning { command } => provisioning::run(&config, command).await,
        Command::Repository { command } => repository(&config, command).await,
        Command::Billing {
            command: BillingCommand::StageCellar,
        } => {
            let response = management_request(
                &config,
                reqwest::Method::POST,
                "/internal/billing/stage-cellar",
                None,
            )
            .await?;
            println!(
                "{}",
                response
                    .text()
                    .await
                    .map_err(|source| crab_server::Error::Healthcheck { source })?
            );
            Ok(())
        }
        Command::Billing {
            command: BillingCommand::Collection { action },
        } => {
            let path = "/internal/billing/collection";
            let (method, paused) = match action {
                CollectionAction::Status => (reqwest::Method::GET, None),
                CollectionAction::Pause => (reqwest::Method::PUT, Some(true)),
                CollectionAction::Resume => (reqwest::Method::PUT, Some(false)),
            };
            let input = paused.map(|paused| serde_json::json!({"paused": paused}));
            let response = management_request(&config, method, path, input.as_ref()).await?;
            println!(
                "{}",
                response
                    .text()
                    .await
                    .map_err(|source| crab_server::Error::Healthcheck { source })?
            );
            Ok(())
        }
        Command::Billing {
            command:
                BillingCommand::RecoverInvoice {
                    organization,
                    period_start,
                    invoice,
                },
        } => {
            let path = format!(
                "/internal/organizations/{organization}/billing/recover-invoice/{period_start}"
            );
            let input = serde_json::json!({"invoice": invoice});
            management_request(&config, reqwest::Method::POST, &path, Some(&input)).await?;
            Ok(())
        }
        Command::Billing {
            command:
                BillingCommand::Deployment {
                    fingerprint,
                    audit_digest,
                },
        } => {
            let path = "/internal/billing/deployment";
            let input = fingerprint.zip(audit_digest).map(|(fingerprint, audit_digest)| {
                serde_json::json!({"fingerprint": fingerprint, "audit_digest": audit_digest})
            });
            let method = if input.is_some() {
                reqwest::Method::PUT
            } else {
                reqwest::Method::GET
            };
            let response = management_request(&config, method, path, input.as_ref()).await?;
            println!(
                "{}",
                response
                    .text()
                    .await
                    .map_err(|source| crab_server::Error::Healthcheck { source })?
            );
            Ok(())
        }
        Command::Billing {
            command:
                BillingCommand::Storage {
                    organization,
                    max_bytes,
                },
        } => {
            let input = max_bytes.map(|bytes| serde_json::json!({"max_bytes":bytes}));
            billing_resource(&config, organization, "storage", input).await
        }
        Command::Billing {
            command:
                BillingCommand::Uploads {
                    organization,
                    max_concurrent,
                    staging_bytes,
                },
        } => {
            let input = max_concurrent.zip(staging_bytes).map(
                |(count, bytes)| serde_json::json!({"max_concurrent":count,"staging_bytes":bytes}),
            );
            billing_resource(&config, organization, "uploads", input).await
        }
        Command::Billing {
            command:
                BillingCommand::RecoverUpload {
                    organization,
                    worker,
                    attempt,
                    reserved_bytes,
                    multipart,
                    audit_digest,
                },
        } => {
            let resource = match (attempt, worker) {
                (None, Some(id)) => format!("recover-upload?worker={id}"),
                _ => "recover-upload".to_owned(),
            };
            let input = attempt.map(|attempt| {
                serde_json::json!({
                    "worker": worker, "attempt":attempt, "reserved_bytes":reserved_bytes,
                    "multipart":multipart, "audit_digest":audit_digest
                })
            });
            billing_resource(&config, organization, &resource, input).await
        }
        Command::Billing {
            command:
                BillingCommand::Egress {
                    organization,
                    bytes_per_second,
                },
        } => {
            let input = bytes_per_second.map(|rate| serde_json::json!({"bytes_per_second":rate}));
            billing_resource(&config, organization, "egress", input).await
        }
        Command::Billing {
            command:
                BillingCommand::DeliveryWaiver {
                    organization,
                    period_start,
                    attempt,
                    confirmed_bytes,
                    audit_digest,
                },
        } => {
            let path = format!(
                "/internal/organizations/{organization}/billing/delivery-waiver/{period_start}"
            );
            let input = attempt.map(|attempt| serde_json::json!({
                "attempt": attempt, "confirmed_bytes": confirmed_bytes, "audit_digest": audit_digest
            }));
            let method = if input.is_some() {
                reqwest::Method::POST
            } else {
                reqwest::Method::GET
            };
            let response = management_request(&config, method, &path, input.as_ref()).await?;
            println!(
                "{}",
                response
                    .text()
                    .await
                    .map_err(|source| crab_server::Error::Healthcheck { source })?
            );
            Ok(())
        }
        Command::Billing {
            command:
                BillingCommand::DeliveryCoverage {
                    organization,
                    period_start,
                    audit_digest,
                },
        } => {
            let path = format!("/internal/organizations/{organization}/billing/delivery-coverage");
            let output = if let Some(audit_digest) = audit_digest {
                let input =
                    serde_json::json!({"period_start": period_start, "audit_digest": audit_digest});
                management_request(&config, reqwest::Method::POST, &path, Some(&input))
                    .await?
                    .bytes()
                    .await
                    .map_err(|source| crab_server::Error::Healthcheck { source })?
                    .to_vec()
            } else {
                management_body(&config, &format!("{path}/{period_start}")).await?
            };
            let status: serde_json::Value = serde_json::from_slice(&output)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            Ok(())
        }
        Command::Billing {
            command:
                BillingCommand::StorageCoverage {
                    organization,
                    period_start,
                    audit_manifest,
                },
        } => {
            let path = format!("/internal/organizations/{organization}/billing/storage-coverage");
            let output = if let Some(manifest) = audit_manifest {
                let mut bytes = Vec::new();
                std::fs::File::open(manifest)?
                    .take(1_048_577)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > 1_048_576 {
                    return Err(crab_server::Error::Config(
                        "Storage audit manifest exceeds 1 MiB",
                    ));
                }
                let input: serde_json::Value = serde_json::from_slice(&bytes)?;
                if input["period_start"].as_i64() != Some(period_start) {
                    return Err(crab_server::Error::Config(
                        "Storage audit manifest covers a different month",
                    ));
                }
                management_request(&config, reqwest::Method::POST, &path, Some(&input))
                    .await?
                    .bytes()
                    .await
                    .map_err(|source| crab_server::Error::Healthcheck { source })?
                    .to_vec()
            } else {
                management_body(&config, &format!("{path}/{period_start}")).await?
            };
            let status: serde_json::Value = serde_json::from_slice(&output)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            Ok(())
        }
        Command::Cells { command } => cells(&config, command).await,
        Command::S3Gateway {
            command: S3GatewayCommand::Initialize,
        } => {
            let gateway = config
                .s3_gateway()?
                .ok_or(crab_server::Error::Config("s3_gateway is not configured"))?;
            Ok(crab_s3_gateway::initialize(gateway).await?)
        }
    }
}

async fn cells(config: &crab_server::Config, command: CellsCommand) -> crab_server::Result<()> {
    let bytes = match command {
        CellsCommand::AssignmentInventory { owner, name } => {
            return assignments::inventory(config, &owner, &name).await;
        }
        CellsCommand::MigrateAssignments {
            owner,
            name,
            mappings_file,
        } => assignments::migrate(config, &owner, &name, mappings_file.as_deref()).await?,
        CellsCommand::PrepareDeployAudit { repository } => {
            security_audit::post(
                config,
                &format!("/internal/security-audit/repositories/{repository}"),
            )
            .await?
        }
        CellsCommand::DeployAuditStatus { repository } => {
            management_body(
                config,
                &format!("/internal/security-audit/repositories/{repository}"),
            )
            .await?
        }
        CellsCommand::InitializeDirectory => {
            management_request(config, reqwest::Method::POST, "/internal/directory", None)
                .await?
                .bytes()
                .await
                .map_err(|source| crab_server::Error::Healthcheck { source })?
                .to_vec()
        }
        CellsCommand::BootstrapOrganization {
            organization,
            input_file,
        } => {
            let mut bytes = Vec::new();
            std::fs::File::open(input_file)?
                .take(32 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 32 * 1024 {
                return Err(crab_server::Error::Config(
                    "Organization bootstrap input exceeds 32 KiB",
                ));
            }
            let input: serde_json::Value = serde_json::from_slice(&bytes)?;
            let path = format!("/internal/organizations/{organization}");
            management_request(config, reqwest::Method::POST, &path, Some(&input))
                .await?
                .bytes()
                .await
                .map_err(|source| crab_server::Error::Healthcheck { source })?
                .to_vec()
        }
        CellsCommand::PrepareOrganizationTeams {
            organization,
            actor,
        } => teams::prepare(config, organization, actor).await?,
        CellsCommand::OrganizationMembershipStatus {
            organization,
            actor,
        } => {
            management_body(
                config,
                &format!("/internal/organizations/{organization}/membership?actor={actor}"),
            )
            .await?
        }
        CellsCommand::PrepareOrganizationMembership {
            organization,
            actor,
        } => teams::prepare_membership(config, organization, actor).await?,
        CellsCommand::PrepareOrganizationProjects {
            organization,
            actor,
        } => lifecycle::prepare_organization_projects(config, organization, actor).await?,
        CellsCommand::OrganizationProjectsStatus {
            organization,
            actor,
        } => {
            management_body(
                config,
                &format!("/internal/organizations/{organization}/projects?actor={actor}"),
            )
            .await?
        }
        CellsCommand::PrepareFileCommands { owner, name } => {
            lifecycle::prepare(config, &owner, &name, lifecycle::Scope::File).await?
        }
        CellsCommand::PrepareIssueState { owner, name } => {
            lifecycle::prepare(config, &owner, &name, lifecycle::Scope::Issue).await?
        }
        CellsCommand::PreparePullState { owner, name } => {
            lifecycle::prepare(config, &owner, &name, lifecycle::Scope::Pull).await?
        }
        CellsCommand::PrepareProjects { owner, name } => {
            lifecycle::prepare(config, &owner, &name, lifecycle::Scope::Project).await?
        }
        CellsCommand::PrepareProjectionState { owner, name } => {
            lifecycle::prepare(config, &owner, &name, lifecycle::Scope::Projection).await?
        }
        CellsCommand::PrepareReleaseAssets { owner, name } => {
            lifecycle::prepare(config, &owner, &name, lifecycle::Scope::ReleaseAsset).await?
        }
        CellsCommand::ReleaseAssetsStatus { owner, name } => {
            let owner = url::form_urlencoded::byte_serialize(owner.as_bytes()).collect::<String>();
            let name = url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>();
            management_body(
                config,
                &format!("/internal/repositories/{owner}/{name}/release-asset-state"),
            )
            .await?
        }
        CellsCommand::PrepareReviewState { owner, name } => {
            lifecycle::prepare(config, &owner, &name, lifecycle::Scope::Review).await?
        }
        CellsCommand::ExportSecurityAudit {
            issuer,
            subject,
            csv,
        } => return security_audit::export(config, issuer, subject, csv).await,
        CellsCommand::SecurityAuditStatus => {
            management_body(config, "/internal/security-audit").await?
        }
        CellsCommand::PrepareSecurityAudit => {
            security_audit::post(config, "/internal/security-audit").await?
        }
        CellsCommand::DirectoryStatus => management_body(config, "/internal/directory").await?,
        CellsCommand::MigrateDirectory => migrate_directory(config).await?,
        CellsCommand::RegisterAccounts { identities_file } => {
            let mut bytes = Vec::new();
            std::fs::File::open(identities_file)?
                .take(256 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 256 * 1024 {
                return Err(crab_server::Error::Config(
                    "account identity file exceeds 256 KiB",
                ));
            }
            let identities: serde_json::Value = serde_json::from_slice(&bytes)?;
            management_request(
                config,
                reqwest::Method::POST,
                "/internal/directory/accounts",
                Some(&identities),
            )
            .await?
            .bytes()
            .await
            .map_err(|source| crab_server::Error::Healthcheck { source })?
            .to_vec()
        }
        CellsCommand::Capacity {
            json: true,
            live: true,
        } => live_capacity(config).await?,
        CellsCommand::Capacity {
            json: true,
            live: false,
        } => crab_server::cell_capacity(config)?,
        CellsCommand::Capacity { json: false, .. } => {
            return Err(crab_server::Error::Config("--json is required"));
        }
        CellsCommand::Metrics => management_body(config, "/metrics").await?,
        CellsCommand::Status { owner, name } => {
            let path = format!("/internal/repositories/{owner}/{name}/cell");
            management_body(config, &path).await?
        }
        CellsCommand::RebuildSearch { owner, name } => {
            rebuild_search(config, &owner, &name).await?
        }
        CellsCommand::Runtime => serde_json::to_vec(&serde_json::json!({
            "runtime": "cellar", "version": crab_server::CELLAR_VERSION,
            "build": {
                "source_revision": env!("CRAB_SERVICE_SOURCE_SHA"),
                "target": env!("CRAB_SERVICE_TARGET"),
                "profile": env!("CRAB_SERVICE_PROFILE"),
                "features": env!("CRAB_SERVICE_FEATURES"),
                "ui_manifest_sha256": env!("CRAB_UI_MANIFEST_SHA256"),
            }
        }))?,
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&bytes)?;
    stdout.write_all(b"\n")?;
    Ok(())
}

async fn healthcheck(config: &crab_server::Config, liveness: bool) -> crab_server::Result<()> {
    let path = if liveness { "/healthz" } else { "/readyz" };
    management_request(config, reqwest::Method::GET, path, None).await?;
    // The hosted gateway reports liveness, as its standalone container does;
    // repository readiness stays on its own management listener.
    if let Some(gateway) = config.s3_gateway()? {
        crab_s3_gateway::check_liveness(&gateway).await?;
    }
    Ok(())
}

async fn team_preflight(config: &crab_server::Config) -> crab_server::Result<()> {
    if config.auth.is_none() {
        return Err(crab_server::Error::Config(
            "team deployments need sign-in configuration",
        ));
    }
    let directory: serde_json::Value =
        serde_json::from_slice(&management_body(config, "/internal/directory").await?)?;
    match directory["state"].as_str() {
        Some("ready") => (),
        Some("missing") => {
            return Err(crab_server::Error::TeamPreflight(
                "Directory is missing. Run cells bootstrap-organization with the first owner's qualified identity",
            ));
        }
        Some("outdated" | "migrating") => {
            return Err(crab_server::Error::TeamPreflight(
                "Directory is outdated. Run cells migrate-directory",
            ));
        }
        _ => {
            return Err(crab_server::Error::TeamPreflight(
                "Directory reported an unknown state",
            ));
        }
    }
    let source: serde_json::Value = serde_json::from_slice(
        &management_body(config, "/internal/accounts/security-audit").await?,
    )?;
    if source["state"] != "ready" {
        return Err(crab_server::Error::TeamPreflight(
            "Authentication audit sources are not prepared. Stop old writers; run cells prepare-security-audit then accounts prepare-security-audit before public ingress",
        ));
    }
    if config
        .auth
        .as_ref()
        .is_some_and(|auth| auth.state_key_file.is_some())
    {
        let credentials: serde_json::Value = serde_json::from_slice(
            &management_body(config, "/internal/accounts/credentials").await?,
        )?;
        if credentials["state"] != "ready" {
            return Err(crab_server::Error::TeamPreflight(
                "Durable PAT/S3 credential sources are not prepared. Stop old writers, back up the root and state key, then run accounts prepare-credentials",
            ));
        }
    }
    if config
        .auth
        .as_ref()
        .is_some_and(|auth| auth.scim_token_file.is_some())
    {
        let provisioning: serde_json::Value =
            serde_json::from_slice(&management_body(config, "/internal/provisioning").await?)?;
        if provisioning["ready"] != true {
            return Err(crab_server::Error::TeamPreflight(
                "SCIM issuer source is not prepared. Stop old provisioning writers, back up the root and external keys, then run provisioning prepare before public ingress",
            ));
        }
    }
    let sink: serde_json::Value =
        serde_json::from_slice(&management_body(config, "/internal/security-audit").await?)?;
    if sink["state"] != "ready" {
        return Err(crab_server::Error::TeamPreflight(
            "Security audit sink is not prepared. Run cells prepare-security-audit",
        ));
    }
    healthcheck(config, false).await?;
    crab_server::probe_storage(config).await?;
    println!("Directory, private readiness, and workload storage access passed.");
    Ok(())
}

async fn accounts(
    config: &crab_server::Config,
    command: AccountCommand,
) -> crab_server::Result<()> {
    let (path, input) = match command {
        AccountCommand::CredentialStatus => {
            println!(
                "{}",
                String::from_utf8_lossy(
                    &management_body(config, "/internal/accounts/credentials").await?
                )
            );
            return Ok(());
        }
        AccountCommand::PrepareCredentials => {
            return security_audit::prepare_credentials(config).await;
        }
        AccountCommand::SecurityAuditStatus => {
            println!(
                "{}",
                String::from_utf8_lossy(
                    &management_body(config, "/internal/accounts/security-audit").await?
                )
            );
            return Ok(());
        }
        AccountCommand::PrepareSecurityAudit => {
            return security_audit::prepare_accounts(config).await;
        }
        AccountCommand::ReconcileSecurityAudit => {
            println!(
                "{}",
                String::from_utf8_lossy(
                    &security_audit::post(config, "/internal/accounts/security-audit/reconcile")
                        .await?
                )
            );
            return Ok(());
        }
        AccountCommand::Members {
            offset,
            expected_revision,
            prepare_for_issuer,
        } => (
            "/internal/accounts/members",
            serde_json::json!({ "offset":offset, "expected_revision":expected_revision, "prepare_for_issuer":prepare_for_issuer }),
        ),
        AccountCommand::Status { target } => (
            "/internal/accounts/status",
            serde_json::json!({"subject": target.subject,"account":target.account}),
        ),
        AccountCommand::Suspend {
            target,
            expected_revision,
        } => (
            "/internal/accounts/state",
            serde_json::json!({"subject": target.subject,"account":target.account, "expected_revision": expected_revision, "suspended": true}),
        ),
        AccountCommand::Reactivate {
            target,
            expected_revision,
        } => (
            "/internal/accounts/state",
            serde_json::json!({"subject": target.subject,"account":target.account, "expected_revision": expected_revision, "suspended": false}),
        ),
    };
    let response = management_request(config, reqwest::Method::POST, path, Some(&input)).await?;
    println!(
        "{}",
        response
            .text()
            .await
            .map_err(|source| crab_server::Error::Healthcheck { source })?
    );
    Ok(())
}

async fn live_capacity(config: &crab_server::Config) -> crab_server::Result<Vec<u8>> {
    management_body(config, "/capacity").await
}

async fn management_body(config: &crab_server::Config, path: &str) -> crab_server::Result<Vec<u8>> {
    Ok(management_request(config, reqwest::Method::GET, path, None)
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?
        .to_vec())
}

async fn billing_resource(
    config: &crab_server::Config,
    organization: uuid::Uuid,
    resource: &str,
    input: Option<serde_json::Value>,
) -> crab_server::Result<()> {
    let path = format!("/internal/organizations/{organization}/billing/{resource}");
    let method = if input.is_some() {
        reqwest::Method::PUT
    } else {
        reqwest::Method::GET
    };
    let response = management_request(config, method, &path, input.as_ref()).await?;
    println!(
        "{}",
        response
            .text()
            .await
            .map_err(|source| crab_server::Error::Healthcheck { source })?
    );
    Ok(())
}

async fn management_request(
    config: &crab_server::Config,
    method: reqwest::Method,
    path: &str,
    body: Option<&serde_json::Value>,
) -> crab_server::Result<reqwest::Response> {
    let mut identity = std::fs::read(&config.cells.peer_certificate)?;
    identity.extend_from_slice(&std::fs::read(&config.cells.peer_private_key)?);
    let identity = reqwest::Identity::from_pem(&identity)
        .map_err(|source| crab_server::Error::Healthcheck { source })?;
    let authorities = reqwest::Certificate::from_pem_bundle(&std::fs::read(&config.cells.peer_ca)?)
        .map_err(|source| crab_server::Error::Healthcheck { source })?;
    let (url, resolution) = management_target(config, path)?;
    let timeout = if path == "/internal/billing/stage-cellar" {
        3600
    } else {
        35
    };
    let mut client = reqwest::Client::builder()
        // PEM identities use Rustls; additive workspace features can select
        // Native TLS by default, which rejects this identity before connecting.
        .use_rustls_tls()
        // A native operation may use its full 30-second budget before returning
        // a terminal or pending result. Do not abandon that answer at ten seconds.
        .timeout(Duration::from_secs(timeout))
        .https_only(true)
        .identity(identity)
        .tls_built_in_root_certs(false);
    if let Some((name, address)) = resolution {
        client = client.resolve(&name, address);
    }
    for authority in authorities {
        client = client.add_root_certificate(authority);
    }
    let mut request = client
        .build()
        .map_err(|source| crab_server::Error::Healthcheck { source })?
        .request(method, url);
    if let Some(body) = body {
        request = request.json(body);
    }
    request
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|source| crab_server::Error::Healthcheck { source })
}

async fn migrate_directory(config: &crab_server::Config) -> crab_server::Result<Vec<u8>> {
    loop {
        let bytes = management_request(
            config,
            reqwest::Method::POST,
            "/internal/directory/migrate",
            None,
        )
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?;
        let progress: crab_server::DirectoryState = serde_json::from_slice(&bytes)?;
        match progress {
            crab_server::DirectoryState::Ready { .. } => return Ok(bytes.to_vec()),
            crab_server::DirectoryState::Migrating { copied } => {
                tracing::info!(copied, "migrating Directory accounts")
            }
            crab_server::DirectoryState::Outdated { .. } => {
                return Err(crab_server::Error::Config(
                    "Directory migration did not start",
                ));
            }
        }
    }
}

async fn rebuild_search(
    config: &crab_server::Config,
    owner: &str,
    name: &str,
) -> crab_server::Result<Vec<u8>> {
    let path = format!("/internal/repositories/{owner}/{name}/discussion-index");
    let initial = management_body(config, &path).await?;
    let status: crab_server::SearchIndexStatus = serde_json::from_slice(&initial)?;
    let begin = match status {
        crab_server::SearchIndexStatus::Missing => Some(None),
        crab_server::SearchIndexStatus::Ready { generation, .. }
        | crab_server::SearchIndexStatus::Outdated { generation, .. } => Some(Some(generation)),
        crab_server::SearchIndexStatus::Building { .. } => None,
    };
    let mut status = if let Some(expected) = begin {
        let input = serde_json::to_value(crab_server::RebuildSearchInput::Begin {
            expected,
            generation: uuid::Uuid::now_v7(),
        })?;
        serde_json::from_slice(
            &management_request(config, reqwest::Method::POST, &path, Some(&input))
                .await?
                .bytes()
                .await
                .map_err(|source| crab_server::Error::Healthcheck { source })?,
        )?
    } else {
        status
    };
    loop {
        match status {
            crab_server::SearchIndexStatus::Ready { .. } => {
                return Ok(serde_json::to_vec(&status)?);
            }
            crab_server::SearchIndexStatus::Missing
            | crab_server::SearchIndexStatus::Outdated { .. } => {
                return Err(crab_server::Error::Config(
                    "discussion index preparation did not start",
                ));
            }
            crab_server::SearchIndexStatus::Building {
                generation,
                ref progress,
            } => {
                tracing::info!(phase = ?progress.phase, processed = progress.processed, "preparing discussion index");
                let input = serde_json::to_value(crab_server::RebuildSearchInput::Step {
                    generation,
                    version: progress.version,
                })?;
                status = serde_json::from_slice(
                    &management_request(config, reqwest::Method::POST, &path, Some(&input))
                        .await?
                        .bytes()
                        .await
                        .map_err(|source| crab_server::Error::Healthcheck { source })?,
                )?;
            }
        }
    }
}

fn management_target(
    config: &crab_server::Config,
    path: &str,
) -> crab_server::Result<(url::Url, Option<(String, std::net::SocketAddr)>)> {
    let mut url = config.cells.peer_advertise.clone();
    let tls_name = config
        .cells
        .peer_tls_server_name
        .as_deref()
        .or_else(|| url.host_str())
        .ok_or(crab_server::Error::Config(
            "Cell peer TLS server name is invalid",
        ))?
        .to_owned();
    url.set_host(Some(&tls_name))
        .map_err(|_| crab_server::Error::Config("Cell peer TLS server name is invalid"))?;
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(path, query)| (path, Some(query)));
    url.set_path(path);
    url.set_query(query);
    let resolution = if tls_name.parse::<std::net::IpAddr>().is_err() {
        let listen_ip = config.management_listen.ip();
        let local_ip = if listen_ip.is_unspecified() {
            match listen_ip {
                std::net::IpAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                std::net::IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            }
        } else {
            listen_ip
        };
        Some((
            tls_name,
            std::net::SocketAddr::new(local_ip, config.management_listen.port()),
        ))
    } else {
        None
    };
    Ok((url, resolution))
}

async fn repository(
    config: &crab_server::Config,
    command: RepositoryCommand,
) -> crab_server::Result<()> {
    match command {
        RepositoryCommand::Create(arguments) => {
            let identity = arguments.identity;
            let members = identity.members(config.auth.is_some())?;
            let ready = CatalogStore::with_config(config, async move |catalog| {
                let record = catalog
                    .create_repository(
                        identity.owner,
                        identity.name,
                        identity.prefix,
                        arguments.default_branch,
                        identity.description,
                        members,
                    )
                    .await?;
                catalog.initialize_repository(record.id).await?;
                let (document, _) = catalog.load().await?;
                Ok(document
                    .repositories
                    .into_iter()
                    .find(|candidate| candidate.id == record.id)
                    .ok_or(crab_server::catalog::CatalogError::NotFound)?)
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&ready)?);
        }
        RepositoryCommand::Adopt(arguments) => {
            let identity = arguments.identity;
            let members = identity.members(config.auth.is_some())?;
            use crab_server::catalog::Adoption;
            let adoption = match arguments.from_generation {
                Some(generation) => Adoption::Live(generation),
                None => Adoption::Offline(arguments.expected_state.as_deref()),
            };
            let ready = CatalogStore::with_config(config, async move |catalog| {
                let record = catalog
                    .adopt_repository_with(
                        identity.owner,
                        identity.name,
                        identity.prefix,
                        identity.description,
                        members,
                        adoption,
                    )
                    .await?;
                catalog.initialize_repository(record.id).await?;
                let (document, _) = catalog.load().await?;
                Ok(document
                    .repositories
                    .into_iter()
                    .find(|candidate| candidate.id == record.id)
                    .ok_or(crab_server::catalog::CatalogError::NotFound)?)
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&ready)?);
        }
        RepositoryCommand::SetMembers(arguments) => {
            let members = validate_members(
                members_from_path(&arguments.members_file)?,
                config.auth.is_some(),
            )?;
            let record = CatalogStore::with_config(config, async move |catalog| {
                Ok(catalog
                    .set_members(
                        &arguments.owner,
                        &arguments.name,
                        members,
                        config.auth.is_some(),
                    )
                    .await?)
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&record)?);
        }
        RepositoryCommand::InspectImportRecovery { input_file } => {
            import_recovery::run(config, &input_file, import_recovery::Operation::Inspect).await?;
        }
        RepositoryCommand::AbandonUnpublishedImport { input_file } => {
            import_recovery::run(config, &input_file, import_recovery::Operation::Abandon).await?;
        }
        RepositoryCommand::UpgradeFormat { owner, name } => {
            repository_upgrade::run(config, &owner, &name).await?;
        }
        RepositoryCommand::RetireHistory {
            repository,
            expect_root,
            keep_last,
        } => {
            let path = format!("/internal/repositories/{repository}/history-retirement");
            let output = if let (Some(expected_root), Some(keep_last)) = (expect_root, keep_last) {
                let input =
                    serde_json::json!({"expected_root": expected_root, "keep_last": keep_last});
                management_request(config, reqwest::Method::POST, &path, Some(&input))
                    .await?
                    .bytes()
                    .await
                    .map_err(|source| crab_server::Error::Healthcheck { source })?
                    .to_vec()
            } else {
                management_body(config, &path).await?
            };
            let status: serde_json::Value = serde_json::from_slice(&output)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        RepositoryCommand::SetOrganization {
            owner,
            name,
            input_file,
        } => {
            let mut bytes = Vec::new();
            std::fs::File::open(input_file)?
                .take(32 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 32 * 1024 {
                return Err(crab_server::Error::Config(
                    "Repository organization input exceeds 32 KiB",
                ));
            }
            let input: serde_json::Value = serde_json::from_slice(&bytes)?;
            let path = format!("/internal/repositories/{owner}/{name}/organization");
            let result = management_request(config, reqwest::Method::PUT, &path, Some(&input))
                .await?
                .text()
                .await
                .map_err(|source| crab_server::Error::Healthcheck { source })?;
            println!("{result}");
        }
        RepositoryCommand::List => {
            let document =
                CatalogStore::with_config(config, async |catalog| Ok(catalog.load().await?.0))
                    .await?;
            println!("{}", serde_json::to_string_pretty(&document)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
