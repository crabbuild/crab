use clap::Subcommand;
use crab_server::{Config, Result};
use std::{
    io::{Read, Write},
    path::PathBuf,
};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Command {
    /// Inspect global operator state for an existing stable account UUID.
    Status {
        #[arg(long)]
        account: Uuid,
    },
    /// Revoke all human credentials of an account, across its login identities.
    Suspend {
        #[arg(long)]
        account: Uuid,
        #[arg(long)]
        expected_revision: u64,
    },
    /// Allow fresh credentials; previously issued credentials stay revoked.
    Reactivate {
        #[arg(long)]
        account: Uuid,
        #[arg(long)]
        expected_revision: u64,
    },
    /// Inspect one retained lifecycle inventory page and its source fingerprint.
    PreparationStatus {
        #[arg(long)]
        after: Option<String>,
    },
    /// Copy at most eight reviewed identity-to-account lifecycle mappings.
    Prepare {
        #[arg(long)]
        input_file: PathBuf,
    },
    /// Advance one source-pinned inventory certification checkpoint.
    Certify {
        #[arg(long)]
        input_file: PathBuf,
    },
}

pub(super) async fn run(config: &Config, command: Command) -> Result<()> {
    let (path, input) = match command {
        Command::Status { account } => (
            "/internal/accounts/status",
            serde_json::json!({"account":account}),
        ),
        Command::Suspend {
            account,
            expected_revision,
        } => (
            "/internal/accounts/state",
            serde_json::json!({"account":account,"expected_revision":expected_revision,"suspended":true}),
        ),
        Command::Reactivate {
            account,
            expected_revision,
        } => (
            "/internal/accounts/state",
            serde_json::json!({"account":account,"expected_revision":expected_revision,"suspended":false}),
        ),
        Command::PreparationStatus { after } => (
            "/internal/accounts/preparation/status",
            serde_json::json!({"after":after}),
        ),
        Command::Prepare { input_file } => (
            "/internal/accounts/preparation/prepare",
            input(&input_file)?,
        ),
        Command::Certify { input_file } => (
            "/internal/accounts/preparation/certify",
            input(&input_file)?,
        ),
    };
    let bytes = super::management_request(config, reqwest::Method::POST, path, Some(&input))
        .await?
        .bytes()
        .await
        .map_err(|source| crab_server::Error::Healthcheck { source })?;
    let mut output = std::io::stdout().lock();
    output.write_all(&bytes)?;
    output.write_all(b"\n")?;
    Ok(())
}

fn input(path: &std::path::Path) -> Result<serde_json::Value> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 {
        return Err(crab_server::Error::Config(
            "Account preparation input exceeds 64 KiB",
        ));
    }
    Ok(serde_json::from_slice(&bytes)?)
}
