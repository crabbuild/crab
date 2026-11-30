use super::*;
use crate::server::identity_source::{self, Source};
use crate::{
    catalog::{
        RepositoryApplicationState,
        identity::{self, Legacy, Snapshot},
    },
    cells::directory::{AccountsExist, LookupAccounts},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/directory/catalog-identities",
            post(inspect).put(prepare).get(status),
        )
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    expected_catalog: Option<String>,
    after: Option<IdentityKey>,
    #[serde(default)]
    owner_claims: Vec<identity::owners::Claim>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Issue {
    MissingAccount,
    AccountMismatch,
    IssuerOutsideSource,
}

#[derive(Serialize)]
struct Account {
    identity: IdentityKey,
    account: Option<Uuid>,
    expected_account: Option<Uuid>,
    issues: Vec<Issue>,
}

#[derive(Serialize)]
struct Report {
    catalog_digest: String,
    source: Source,
    items: Vec<Account>,
    next: Option<IdentityKey>,
}

async fn resolve(
    server: &Server,
    source: &Source,
    requirements: Vec<identity::Requirement>,
) -> app::Result<Vec<Account>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let mut result = Vec::with_capacity(requirements.len());
    for batch in requirements.chunks(100) {
        let accounts = app::query_output(
            cells
                .query::<LookupAccounts>(
                    Address::Directory,
                    None,
                    batch.iter().map(|entry| entry.identity.clone()).collect(),
                )
                .await,
        )?;
        if accounts.len() != batch.len() {
            return Err(app::Error::CellContract(
                "Catalog identity lookup returned an invalid result count",
            ));
        }
        for (entry, account) in batch.iter().zip(accounts) {
            let mut issues = Vec::new();
            if account.is_none() {
                issues.push(Issue::MissingAccount);
            }
            if entry.conflicting_accounts
                || entry
                    .expected_account
                    .is_some_and(|expected| Some(expected) != account)
            {
                issues.push(Issue::AccountMismatch);
            }
            if entry.identity.issuer != source.issuer().unwrap_or("urn:crab:local") {
                issues.push(Issue::IssuerOutsideSource);
            }
            result.push(Account {
                identity: entry.identity.clone(),
                account,
                expected_account: entry.expected_account,
                issues,
            });
        }
    }
    Ok(result)
}

async fn legacy(
    server: &Server,
    source: &Source,
    claims: &[identity::owners::Claim],
) -> app::Result<Legacy> {
    let catalog = server.catalog().ok_or(app::Error::NotFound)?;
    match catalog
        .identity_source(source.fingerprint(), source.issuer(), claims)
        .await
        .map_err(app::repository_access_error)?
    {
        Snapshot::Legacy(source) => Ok(*source),
        Snapshot::Prepared(_) => Err(app::Error::Invalid(
            "Catalog already uses account UUIDs; read its preparation receipt",
        )),
    }
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Json(input): Json<Input>,
) -> app::Result<Json<Report>> {
    let _permit = super::super::admit(&server)?;
    if input.expected_catalog.as_ref().is_some_and(|digest| {
        digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err(app::Error::Invalid("Catalog snapshot digest is invalid"));
    }
    if let Some(after) = &input.after {
        after.validate().map_err(app::Error::Cell)?;
    }
    let source = identity_source::configured(&server, "crab catalog preparation source v1")?;
    let raw = legacy(&server, &source, &input.owner_claims).await?;
    let page = raw
        .page(input.expected_catalog.as_deref(), input.after.as_ref())
        .map_err(app::repository_access_error)?;
    let items = resolve(&server, &source, page.items).await?;
    Ok(Json(Report {
        catalog_digest: page.catalog_digest,
        source,
        items,
        next: page.next,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    expected_catalog: String,
    expected_source: String,
    actor: Uuid,
    reason: String,
    #[serde(default)]
    owner_claims: Vec<identity::owners::Claim>,
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Json(input): Json<Prepare>,
) -> app::Result<Json<identity::Receipt>> {
    let _permit = super::super::admit(&server)?;
    let source = identity_source::configured(&server, "crab catalog preparation source v1")?;
    if input.expected_source != source.fingerprint() {
        return Err(app::Error::Conflict);
    }
    if input.actor.is_nil() || !identity::valid_reason(&input.reason) {
        return Err(app::Error::Invalid(
            "Catalog preparation needs a registered operator and reason",
        ));
    }
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    if app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![input.actor])
            .await,
    )?
    .as_slice()
        != [true]
    {
        return Err(app::Error::NotFound);
    }
    let catalog = server.catalog().ok_or(app::Error::NotFound)?;
    let owner_claims_digest =
        identity::owners::digest(&input.owner_claims).map_err(app::repository_access_error)?;
    let raw = match catalog
        .identity_source(source.fingerprint(), source.issuer(), &input.owner_claims)
        .await
        .map_err(app::repository_access_error)?
    {
        Snapshot::Prepared(document) => {
            let receipt = document
                .identity_preparation
                .as_ref()
                .filter(|receipt| {
                    receipt.catalog_digest == input.expected_catalog
                        && receipt.source == input.expected_source
                        && receipt.actor == input.actor
                        && receipt.reason == input.reason
                        && receipt.owner_claims_digest == owner_claims_digest
                })
                .cloned()
                .ok_or(app::Error::Conflict)?;
            server
                .install_catalog(*document)
                .await
                .map_err(|error| app::Error::RepositorySetup(Box::new(error)))?;
            return Ok(Json(receipt));
        }
        Snapshot::Legacy(raw) => *raw,
    };
    if raw.digest != input.expected_catalog {
        return Err(app::Error::Conflict);
    }
    let resolved = resolve(&server, &source, raw.requirements()).await?;
    if resolved.iter().any(|entry| !entry.issues.is_empty()) {
        return Err(app::Error::Invalid(
            "Resolve the reported catalog account issues before preparation",
        ));
    }
    let mappings = resolved
        .into_iter()
        .map(|entry| {
            let account = entry.account.ok_or(app::Error::Conflict)?;
            Ok(((entry.identity.issuer, entry.identity.subject), account))
        })
        .collect::<app::Result<BTreeMap<_, _>>>()?;
    let document = raw
        .convert(catalog.root(), &mappings, input.actor, input.reason)
        .map_err(app::repository_access_error)?;
    // Validate native ready repositories before changing the sole catalog. A
    // failed check leaves schema 3 untouched and public maintenance in place.
    cells
        .verify_repositories(
            document
                .repositories
                .iter()
                .filter(|record| record.application == RepositoryApplicationState::CellReady)
                .map(|record| record.id)
                .collect(),
        )
        .await
        .map_err(|error| app::Error::RepositorySetup(Box::new(error)))?;
    if server.cancellation.is_cancelled() {
        return Err(app::Error::MergeBusy);
    }
    catalog
        .commit_identity_preparation(raw, &document)
        .await
        .map_err(app::repository_access_error)?;
    let receipt = document
        .identity_preparation
        .clone()
        .ok_or(app::Error::CellContract(
            "Prepared catalog receipt is missing",
        ))?;
    // A failure here retains the committed receipt. Exact retry/restart repeats
    // native verification and materialization before public traffic can resume.
    server
        .install_catalog(document)
        .await
        .map_err(|error| app::Error::RepositorySetup(Box::new(error)))?;
    Ok(Json(receipt))
}

async fn status(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let source = identity_source::configured(&server, "crab catalog preparation source v1")?;
    let catalog = server.catalog().ok_or(app::Error::NotFound)?;
    let value = match catalog
        .identity_source(source.fingerprint(), source.issuer(), &[])
        .await
        .map_err(app::repository_access_error)?
    {
        Snapshot::Legacy(raw) => {
            json!({"schema_version":3,"catalog_digest":raw.digest,"source":source})
        }
        Snapshot::Prepared(document) => {
            json!({"schema_version":document.schema_version,"receipt":document.identity_preparation})
        }
    };
    Ok(Json(value))
}

#[cfg(test)]
mod tests;
