use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use crab_server::{Config, Result};
use uuid::Uuid;

use super::{management_body, management_request};

#[derive(Subcommand)]
pub(super) enum Command {
    /// Explicitly prepare, disable or re-enable a tenant at its expected revision.
    SetAvailability {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Save a versioned provider draft; this does not enable sign-in.
    SetConnection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read a provider draft as a current tenant administrator.
    Connection {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        connection: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Permanently bind an existing organization to a tenant as an owner and administrator.
    BindOrganization {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        organization: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Read an organization's immutable tenant binding as a tenant administrator.
    Organization {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        organization: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Explicitly create a tenant with its first qualified administrator.
    Bootstrap {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read tenant state as a current tenant administrator.
    Status {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
    },
    /// Read the current revision and incarnation of a tenant account.
    Account {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        account: Uuid,
    },
    /// Change a registered account's tenant eligibility at its expected version.
    SetAccount {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        account: Uuid,
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Read one bounded page of committed tenant security events.
    Audit {
        #[arg(long)]
        tenant: Uuid,
        #[arg(long)]
        actor: Uuid,
        #[arg(long)]
        after: Option<u64>,
    },
}

pub(super) async fn run(config: &Config, command: Command) -> Result<()> {
    let body = match command {
        Command::SetAvailability { tenant, input_file } => {
            let path = format!("/internal/tenants/{tenant}/availability");
            write(config, reqwest::Method::PUT, &path, &input_file).await?
        }
        Command::SetConnection {
            tenant,
            connection,
            input_file,
        } => {
            let path = format!("/internal/tenants/{tenant}/connections/{connection}");
            write(config, reqwest::Method::PUT, &path, &input_file).await?
        }
        Command::Connection {
            tenant,
            connection,
            actor,
        } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/connections/{connection}?actor={actor}"),
            )
            .await?
        }
        Command::BindOrganization {
            tenant,
            organization,
            actor,
        } => management_request(
            config,
            reqwest::Method::POST,
            &format!("/internal/tenants/{tenant}/organizations/{organization}"),
            Some(&serde_json::json!({"actor": actor})),
        )
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?
        .to_vec(),
        Command::Organization {
            tenant,
            organization,
            actor,
        } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/organizations/{organization}?actor={actor}"),
            )
            .await?
        }
        Command::Bootstrap { tenant, input_file } => {
            let path = format!("/internal/tenants/{tenant}");
            write(config, reqwest::Method::POST, &path, &input_file).await?
        }
        Command::Status { tenant, actor } => {
            management_body(config, &format!("/internal/tenants/{tenant}?actor={actor}")).await?
        }
        Command::Account {
            tenant,
            actor,
            account,
        } => {
            management_body(
                config,
                &format!("/internal/tenants/{tenant}/accounts/{account}?actor={actor}"),
            )
            .await?
        }
        Command::SetAccount {
            tenant,
            account,
            input_file,
        } => {
            let path = format!("/internal/tenants/{tenant}/accounts/{account}");
            write(config, reqwest::Method::PUT, &path, &input_file).await?
        }
        Command::Audit {
            tenant,
            actor,
            after,
        } => {
            let mut path = format!("/internal/tenants/{tenant}/audit?actor={actor}");
            if let Some(after) = after {
                path.push_str(&format!("&after={after}"));
            }
            management_body(config, &path).await?
        }
    };
    let mut output = std::io::stdout().lock();
    output.write_all(&body)?;
    output.write_all(b"\n")?;
    Ok(())
}

async fn write(
    config: &Config,
    method: reqwest::Method,
    path: &str,
    input_file: &Path,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(input_file)?
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 {
        return Err(crab_server::Error::Config("Tenant input exceeds 16 KiB"));
    }
    let input: serde_json::Value = serde_json::from_slice(&bytes)?;
    Ok(management_request(config, method, path, Some(&input))
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?
        .to_vec())
}
