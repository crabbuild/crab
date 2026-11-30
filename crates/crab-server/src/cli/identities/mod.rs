use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use crab_server::{Config, Result};
use uuid::Uuid;

use super::{management_body, management_request};

mod resources;

#[derive(Subcommand)]
pub(super) enum Command {
    /// Inspect and prepare repository collaboration identity state.
    Resources {
        #[command(subcommand)]
        command: resources::Command,
    },
    /// Discover retained import job keys using a complete, bounded-memory scan.
    InventoryImports {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Advance one bounded checkpoint of the complete retained import inventory.
    CertifyImportInventory {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read the durable import inventory certificate and its verification phase.
    ImportInventoryCertificate,
    /// Inspect up to eight retained Git import jobs without enrolling accounts.
    InspectImports {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Prepare the reviewed import frame, preserving its original destinations.
    PrepareImports {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read a retained import preparation receipt, including interrupted frames.
    ImportPreparation {
        #[arg(long)]
        digest: String,
    },
    /// Inspect a bounded retained worker frame, including deleted repository Cells.
    InspectWorkers {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Prepare the reviewed worker frame using existing Directory account origins.
    PrepareWorkers {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read committed operator changes for worker account preparation.
    WorkerAudit {
        #[arg(long)]
        repository: Uuid,
        #[arg(long)]
        after: Option<u64>,
    },
    /// Inspect one catalog snapshot page for missing or conflicting account origins.
    InspectCatalog {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Convert the reviewed catalog atomically using existing Directory origins.
    PrepareCatalog {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read catalog account-preparation status and its committed receipt.
    CatalogPreparation,
    /// Prepare one retained-account batch; fences new source accounts until cutover.
    PrepareConfiguredClient {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read the durable source and progress of retained-account preparation.
    Preparation,
    /// Inspect the original lifecycle and SCIM namespace's qualified connection.
    OriginalLifecycleSource,
    /// Qualify the reviewed original lifecycle namespace without enabling sign-in.
    QualifyOriginalLifecycleSource {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Store platform connection configuration without enabling sign-in.
    SetPlatformConnection {
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Copy the configured client's metadata and mounted references into a draft.
    ImportConfiguredClient {
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read a platform connection draft through private management.
    PlatformConnection {
        #[arg(long)]
        connection: Uuid,
    },
    /// Read committed operator changes for a platform connection.
    PlatformConnectionAudit {
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        after: Option<u64>,
    },
    /// Start an actual browser protocol test for the exact platform draft.
    TestPlatformConnection {
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Activate a tested platform connection after checking mounted references.
    ActivatePlatformConnection {
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Disable login and credentials bound to this connection generation.
    DisablePlatformConnection {
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read current platform connection lifecycle revisions.
    PlatformConnectionLifecycle {
        #[arg(long)]
        connection: Uuid,
    },
    /// Read committed platform connection test and activation events.
    PlatformConnectionLifecycleAudit {
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        after: Option<u64>,
    },
    /// Prepare or retire a fixed binding checked by connection-qualified credentials.
    Set {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Resolve an exact connection/issuer/subject, including retired reservations.
    Lookup {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read one immutable account identity binding.
    Get {
        #[arg(long)]
        binding: Uuid,
    },
    /// Read one bounded page of an account's identity bindings.
    List {
        #[arg(long)]
        account: Uuid,
        #[arg(long)]
        after: Option<Uuid>,
    },
    /// Read committed operator changes for an identity binding.
    Audit {
        #[arg(long)]
        binding: Uuid,
        #[arg(long)]
        after: Option<u64>,
    },
}

pub(super) async fn run(config: &Config, command: Command) -> Result<()> {
    let input_limit = match &command {
        Command::InspectCatalog { .. } | Command::PrepareCatalog { .. } => 8 * 1024 * 1024,
        _ => 32 * 1024,
    };
    let bytes = match command {
        Command::Resources { command } => resources::run(config, command).await?,
        Command::CertifyImportInventory { input_file } => {
            write(
                config,
                reqwest::Method::PUT,
                "/internal/identities/imports/certificate",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::ImportInventoryCertificate => {
            management_body(config, "/internal/identities/imports/certificate").await?
        }
        Command::InventoryImports { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/identities/imports/inventory",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::InspectImports { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/identities/imports",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PrepareImports { input_file } => {
            write(
                config,
                reqwest::Method::PUT,
                "/internal/identities/imports",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::ImportPreparation { digest } => {
            if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(crab_server::Error::Config(
                    "import preparation digest must contain 64 hex digits",
                ));
            }
            management_body(config, &format!("/internal/identities/imports/{digest}")).await?
        }
        Command::InspectWorkers {
            repository,
            input_file,
        } => {
            let path = format!("/internal/identities/repositories/{repository}/workers");
            write(
                config,
                reqwest::Method::POST,
                &path,
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PrepareWorkers {
            repository,
            input_file,
        } => {
            let path = format!("/internal/identities/repositories/{repository}/workers");
            write(
                config,
                reqwest::Method::PUT,
                &path,
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::WorkerAudit { repository, after } => {
            let mut path = format!("/internal/identities/repositories/{repository}/workers/audit");
            if let Some(after) = after {
                path.push_str(&format!("?after={after}"));
            }
            management_body(config, &path).await?
        }
        Command::InspectCatalog { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/directory/catalog-identities",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PrepareCatalog { input_file } => {
            write(
                config,
                reqwest::Method::PUT,
                "/internal/directory/catalog-identities",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::CatalogPreparation => {
            management_body(config, "/internal/directory/catalog-identities").await?
        }
        Command::PrepareConfiguredClient { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/directory/identity-preparation",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::Preparation => {
            management_body(config, "/internal/directory/identity-preparation").await?
        }
        Command::OriginalLifecycleSource => {
            management_body(config, "/internal/accounts/original-source").await?
        }
        Command::QualifyOriginalLifecycleSource { input_file } => {
            write(
                config,
                reqwest::Method::PUT,
                "/internal/accounts/original-source",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::SetPlatformConnection {
            connection,
            input_file,
        } => {
            let path = format!("/internal/directory/platform-connections/{connection}");
            write(
                config,
                reqwest::Method::PUT,
                &path,
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::ImportConfiguredClient {
            connection,
            input_file,
        } => {
            let path = format!("/internal/directory/platform-connections/{connection}/import");
            write(
                config,
                reqwest::Method::POST,
                &path,
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PlatformConnection { connection } => {
            let path = format!("/internal/directory/platform-connections/{connection}");
            management_body(config, &path).await?
        }
        Command::PlatformConnectionAudit { connection, after } => {
            let mut path = format!("/internal/directory/platform-connections/{connection}/audit");
            if let Some(after) = after {
                path.push_str(&format!("?after={after}"));
            }
            management_body(config, &path).await?
        }
        Command::TestPlatformConnection {
            connection,
            input_file,
        } => {
            let path = format!("/internal/directory/platform-connections/{connection}/test");
            write(
                config,
                reqwest::Method::POST,
                &path,
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::ActivatePlatformConnection {
            connection,
            input_file,
        } => {
            let path = format!("/internal/directory/platform-connections/{connection}/activate");
            write(
                config,
                reqwest::Method::POST,
                &path,
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::DisablePlatformConnection {
            connection,
            input_file,
        } => {
            let path = format!("/internal/directory/platform-connections/{connection}/disable");
            write(
                config,
                reqwest::Method::POST,
                &path,
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::PlatformConnectionLifecycle { connection } => {
            let path = format!("/internal/directory/platform-connections/{connection}/lifecycle");
            management_body(config, &path).await?
        }
        Command::PlatformConnectionLifecycleAudit { connection, after } => {
            let mut path =
                format!("/internal/directory/platform-connections/{connection}/lifecycle/audit");
            if let Some(after) = after {
                path.push_str(&format!("?after={after}"));
            }
            management_body(config, &path).await?
        }
        Command::Set { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/directory/identity-bindings",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::Lookup { input_file } => {
            write(
                config,
                reqwest::Method::POST,
                "/internal/directory/identity-bindings/lookup",
                &input_file,
                input_limit,
            )
            .await?
        }
        Command::Get { binding } => {
            let path = format!("/internal/directory/identity-bindings/{binding}");
            management_body(config, &path).await?
        }
        Command::List { account, after } => {
            let mut path = format!("/internal/directory/accounts/{account}/identity-bindings");
            if let Some(after) = after {
                path.push_str(&format!("?after={after}"));
            }
            management_body(config, &path).await?
        }
        Command::Audit { binding, after } => {
            let mut path = format!("/internal/directory/identity-bindings/{binding}/audit");
            if let Some(after) = after {
                path.push_str(&format!("?after={after}"));
            }
            management_body(config, &path).await?
        }
    };
    let mut output = std::io::stdout().lock();
    output.write_all(&bytes)?;
    output.write_all(b"\n")?;
    Ok(())
}

async fn write(
    config: &Config,
    method: reqwest::Method,
    path: &str,
    input_file: &Path,
    input_limit: u64,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(input_file)?
        .take(input_limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > input_limit {
        let message = if input_limit == 8 * 1024 * 1024 {
            "Identity preparation input exceeds 8 MiB"
        } else if input_limit == 1024 * 1024 {
            "Resource identity preparation input exceeds 1 MiB"
        } else {
            "Identity preparation input exceeds 32 KiB"
        };
        return Err(crab_server::Error::Config(message));
    }
    let input: serde_json::Value = serde_json::from_slice(&bytes)?;
    Ok(management_request(config, method, path, Some(&input))
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?
        .to_vec())
}
