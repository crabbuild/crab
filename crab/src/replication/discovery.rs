use bytes::Bytes;
use serde::{Deserialize, Serialize};

use super::{ReplicaConfig, ReplicationConfig, validate_replica_url_provider};
use crate::core::config::Config;
use crate::core::error::{CrabError, Result};
use crate::git::url::CrabUrl;
use crate::storage::StoreLayout;
use crate::storage::store::Store;

const REPLICA_DISCOVERY_VERSION: u32 = 1;
const MAX_REPLICA_DISCOVERY_BYTES: u64 = 64 * 1024;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ReplicaDiscoveryDocument {
    version: u32,
    primary: String,
    replicas: Vec<ReplicaConfig>,
}

/// Publish the read-routing subset needed to bootstrap a fresh clone.
pub(crate) async fn publish(
    store: &Store,
    layout: &StoreLayout,
    primary: &str,
    replication: &ReplicationConfig,
) -> Result<()> {
    let document = ReplicaDiscoveryDocument {
        version: REPLICA_DISCOVERY_VERSION,
        primary: canonical_primary(primary)?,
        replicas: replication.replicas.clone(),
    };
    for replica in &document.replicas {
        validate_replica_url_provider(replica.provider, &replica.url)?;
    }

    let path = layout.replica_discovery_path();
    let body = serde_json::to_vec(&document).map_err(|error| CrabError::CorruptObject {
        path: path.to_string(),
        reason: format!("failed to serialize replica discovery: {error}"),
    })?;
    if body.len() as u64 > MAX_REPLICA_DISCOVERY_BYTES {
        return Err(CrabError::Configuration {
            key: "replication.replicas".into(),
            origin: format!(
                "replica discovery exceeds the {MAX_REPLICA_DISCOVERY_BYTES}-byte limit"
            ),
        });
    }
    store.put_overwrite(&path, Bytes::from(body)).await
}

/// Load replica routing from the authoritative primary before Git fetches config.
pub(crate) async fn load(
    store: &Store,
    layout: &StoreLayout,
    expected_primary: &str,
) -> Result<Option<ReplicationConfig>> {
    let path = layout.replica_discovery_path();
    let (body, _) = match store
        .get_with_etag_bounded(&path, MAX_REPLICA_DISCOVERY_BYTES)
        .await
    {
        Ok(result) => result,
        Err(CrabError::NotFound { path: missing }) if missing == path.as_ref() => return Ok(None),
        Err(error) => return Err(error),
    };
    let document: ReplicaDiscoveryDocument =
        serde_json::from_slice(&body).map_err(|error| CrabError::CorruptObject {
            path: path.to_string(),
            reason: format!("invalid replica discovery document: {error}"),
        })?;
    if document.version != REPLICA_DISCOVERY_VERSION {
        return Err(CrabError::IncompatibleFormat {
            required: format!("replica discovery v{REPLICA_DISCOVERY_VERSION}"),
            found: format!("replica discovery v{}", document.version),
        });
    }

    let expected_primary = canonical_primary(expected_primary)?;
    let discovered_primary =
        canonical_primary(&document.primary).map_err(|error| CrabError::CorruptObject {
            path: path.to_string(),
            reason: format!("invalid discovery primary: {error}"),
        })?;
    if discovered_primary != expected_primary {
        return Err(CrabError::CorruptObject {
            path: path.to_string(),
            reason: format!(
                "discovery primary {discovered_primary} does not match requested {expected_primary}"
            ),
        });
    }
    for replica in &document.replicas {
        validate_replica_url_provider(replica.provider, &replica.url).map_err(|error| {
            CrabError::CorruptObject {
                path: path.to_string(),
                reason: format!("invalid replica {}: {error}", replica.name),
            }
        })?;
    }

    Ok(Some(ReplicationConfig {
        primary: Some(discovered_primary),
        replicas: document.replicas,
        ..ReplicationConfig::default()
    }))
}

/// Discover fetch replica routing from the primary when local policy is absent.
pub(crate) async fn load_if_unconfigured(
    store: &Store,
    prefix: &str,
    primary_url: &str,
    config: &mut Config,
) -> Result<()> {
    if config.replication.is_some() {
        return Ok(());
    }
    let layout = StoreLayout::new(store.clone(), prefix.to_owned());
    let discovered = match load(store, &layout, primary_url).await {
        Ok(discovered) => discovered,
        Err(
            error @ (CrabError::NetworkTransient(_)
            | CrabError::Throttled { .. }
            | CrabError::Forbidden { .. }
            | CrabError::NoCredentials
            | CrabError::AuthFailed { .. }
            | CrabError::AuthExpired { .. }
            | CrabError::Io(_)
            | CrabError::Storage(_)),
        ) => {
            tracing::debug!(
                error = %error,
                discovery_path = %layout.replica_discovery_path(),
                "replica discovery unavailable; using primary"
            );
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if let Some(discovered) = discovered {
        config.replication = Some(discovered);
        tracing::debug!(
            discovery_path = %layout.replica_discovery_path(),
            "loaded replica routing from primary discovery"
        );
    }
    Ok(())
}

fn canonical_primary(primary: &str) -> Result<String> {
    let parsed = CrabUrl::parse(primary)?;
    Ok(format!("crab://{}/{}", parsed.bucket, parsed.repo_path))
}

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
