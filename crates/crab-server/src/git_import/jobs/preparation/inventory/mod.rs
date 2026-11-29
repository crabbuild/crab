use super::{Error, StorageRoot, Uuid};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

const PAGE_SIZE: usize = 8;

pub(crate) mod certificate;
mod coverage;

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Coverage {
    Unprepared,
    Pending { frame: String },
    SourceChanged { frame: String },
    SourceMismatch { frame: String },
    TargetMissing { frame: String },
    Prepared { frame: String, destination: Uuid },
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub after: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Scope {
    AccountHash { hash: String },
    Organization { organization: Uuid },
}

#[derive(Serialize)]
pub(crate) struct Entry {
    pub key: String,
    pub scope: Scope,
    pub job: Uuid,
    pub preparation: Coverage,
    #[serde(skip)]
    source_digest: Option<String>,
}

impl Entry {
    fn parse(key: &str) -> Result<Self, Error> {
        let invalid = || Error::Invalid("Retained import inventory contains an unsupported key");
        let (scope, file) = key.rsplit_once('/').ok_or_else(invalid)?;
        let id = file.strip_suffix(".json").ok_or_else(invalid)?;
        let job = Uuid::parse_str(id).map_err(|_| invalid())?;
        if job.is_nil() || job.to_string() != id {
            return Err(invalid());
        }
        let scope = if let Some(id) = scope.strip_prefix("organizations/") {
            let organization = Uuid::parse_str(id).map_err(|_| invalid())?;
            if organization.is_nil() || organization.to_string() != id {
                return Err(invalid());
            }
            Scope::Organization { organization }
        } else if scope.len() == 64
            && scope
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            Scope::AccountHash { hash: scope.into() }
        } else {
            return Err(invalid());
        };
        Ok(Self {
            key: key.into(),
            scope,
            job,
            preparation: Coverage::Unprepared,
            source_digest: None,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct Page {
    pub scanned: u64,
    pub entries: Vec<Entry>,
    pub next: Option<String>,
}

pub(crate) async fn scan(
    root: &StorageRoot,
    source: &str,
    query: Query,
    cancel: &CancellationToken,
) -> Result<Page, Error> {
    if !super::valid_digest(source) {
        return Err(Error::Invalid("Preparation source is invalid"));
    }
    let run = async {
        let prefix = root.path(".crab/http-server/v1/git-imports");
        let mut result = page(root.store.list_stream(&prefix), &prefix, query, cancel).await?;
        coverage::inspect(root, source, &mut result.entries).await?;
        Ok(result)
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = run => result,
    }
}

async fn page(
    mut stream: crab_storage::StorageObjectStream,
    prefix: &object_store::path::Path,
    query: Query,
    cancel: &CancellationToken,
) -> Result<Page, Error> {
    if let Some(after) = &query.after {
        Entry::parse(after)?;
    }
    let relative_prefix = format!("{prefix}/");
    let mut selected = BTreeMap::new();
    let mut scanned = 0;
    loop {
        let item = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            item = stream.next() => item,
        };
        let Some(item) = item else { break };
        let metadata = item?;
        let key = metadata
            .location
            .as_ref()
            .strip_prefix(&relative_prefix)
            .ok_or(Error::Invalid(
                "Import inventory escaped its configured prefix",
            ))?;
        let entry = Entry::parse(key)?;
        scanned += 1;
        if query.after.as_deref().is_some_and(|after| key <= after) {
            continue;
        }
        // Listing order is unspecified. Consume every object and retain only
        // the smallest page plus one; a provider's first results are not a page.
        selected.insert(key.to_owned(), entry);
        if selected.len() > PAGE_SIZE + 1 {
            selected.pop_last();
        }
    }
    let next = if selected.len() > PAGE_SIZE {
        selected.pop_last();
        selected.last_key_value().map(|(key, _)| key.clone())
    } else {
        None
    };
    Ok(Page {
        scanned,
        entries: selected.into_values().collect(),
        next,
    })
}

#[cfg(test)]
mod tests;
