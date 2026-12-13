use super::{ProvisioningCommand, management_body, management_request};
use crab_server::{Config, Result};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Status {
    ready: bool,
    review: Vec<Review>,
}

#[derive(Deserialize)]
struct Review {
    sealed: bool,
}

async fn post(config: &Config, body: Value) -> Result<Vec<u8>> {
    Ok(management_request(
        config,
        reqwest::Method::POST,
        "/internal/provisioning",
        Some(&body),
    )
    .await?
    .bytes()
    .await
    .map_err(|source| crab_server::Error::Healthcheck { source })?
    .to_vec())
}

pub(super) async fn run(config: &Config, command: ProvisioningCommand) -> Result<()> {
    let body = match command {
        ProvisioningCommand::Status => management_body(config, "/internal/provisioning").await?,
        ProvisioningCommand::Seal { group, organization, team, generation, digest } => post(config, json!({"step":"seal","group":group,"organization":organization,"team":team,"generation":generation,"digest":digest})).await?,
        ProvisioningCommand::Prepare => {
            let mut body = post(config, json!({"step":"begin"})).await?;
            loop {
                let status: Status = serde_json::from_slice(&body)?;
                if status.ready || status.review.iter().any(|review| !review.sealed) { break body; }
                body = post(config, json!({"step":"continue"})).await?;
            }
        }
    };
    println!("{}", String::from_utf8_lossy(&body));
    Ok(())
}
