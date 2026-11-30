use super::*;

#[cfg(test)]
pub(crate) async fn resolve_candidate(
    connection: Uuid,
    owner: Owner,
    client: &ClientConfig,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedProvider, AuthError> {
    if owner != Owner::Platform || connection.is_nil() {
        return Err(AuthError::Disabled);
    }
    candidate(connection, owner, client, public_url, key).await
}

pub(super) async fn candidate(
    connection: Uuid,
    owner: Owner,
    client: &ClientConfig,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedProvider, AuthError> {
    client.validate().map_err(|_| AuthError::Invalid)?;
    let callback = callback(public_url, connection)?;
    validate_client_urls(client, public_url.scheme() == "http")?;
    let network = network::Network::connection_test(owner, public_url, None, key)?;
    network.validate_endpoint(client.issuer()).await?;
    let (secret, version) = material(connection, client, key).await?;
    let (endpoints, capabilities, oidc) = match client {
        ClientConfig::Oidc { .. } => {
            let provider = oidc::discover(client, &callback, secret.clone(), &network).await?;
            (
                provider.endpoints.clone(),
                provider.capabilities,
                Some(provider),
            )
        }
        ClientConfig::GitHub { endpoints, .. } => (
            EffectiveEndpoints::GitHub {
                authorize_url: endpoints.authorize_url.clone(),
                token_url: endpoints.token_url.clone(),
                api_url: endpoints.api_url.clone(),
            },
            ProtocolCapabilities::GitHub,
            None,
        ),
    };
    let snapshot = ProviderSnapshot {
        connection,
        owner,
        client: client.clone(),
        callback: callback.to_string(),
        secret_version: version,
        endpoints,
        capabilities,
        metadata_witness: network.witness()?,
    };
    snapshot
        .validate_connection_test(owner)
        .map_err(|_| AuthError::Invalid)?;
    for endpoint in endpoint_urls(&snapshot.endpoints) {
        network.validate_endpoint(endpoint).await?;
    }
    Ok(ResolvedProvider {
        snapshot,
        secret,
        key: *key,
        network,
        oidc,
    })
}

pub(crate) async fn resolve_runtime(
    runtime: &RuntimeSnapshot,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedProvider, AuthError> {
    runtime.validate().map_err(|_| AuthError::Invalid)?;
    let snapshot = ProviderSnapshot {
        connection: runtime.connection,
        owner: runtime.owner,
        client: runtime.evidence.client.clone(),
        callback: runtime.evidence.callback.clone(),
        secret_version: runtime.evidence.secret_version,
        endpoints: runtime.evidence.endpoints.clone(),
        capabilities: runtime.evidence.capabilities,
        metadata_witness: runtime.evidence.network_evidence,
    };
    resume_test(&snapshot, public_url, key).await
}

pub(crate) async fn resume_test(
    snapshot: &ProviderSnapshot,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedProvider, AuthError> {
    snapshot.validate().map_err(|_| AuthError::Invalid)?;
    resume(snapshot, public_url, key).await
}

pub(super) async fn resume(
    snapshot: &ProviderSnapshot,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedProvider, AuthError> {
    let callback = callback(public_url, snapshot.connection)?;
    if callback.as_str() != snapshot.callback {
        return Err(AuthError::Invalid);
    }
    validate_client_urls(&snapshot.client, public_url.scheme() == "http")?;
    let allowed = allowed_urls(snapshot)?;
    let network =
        network::Network::connection_test(snapshot.owner, public_url, Some(allowed), key)?;
    network.validate_endpoint(snapshot.client.issuer()).await?;
    for endpoint in endpoint_urls(&snapshot.endpoints) {
        network.validate_endpoint(endpoint).await?;
    }
    let (secret, version) = material(snapshot.connection, &snapshot.client, key).await?;
    if version != snapshot.secret_version {
        return Err(AuthError::Invalid);
    }
    let oidc = match &snapshot.client {
        ClientConfig::Oidc { .. } => {
            let provider =
                oidc::discover(&snapshot.client, &callback, secret.clone(), &network).await?;
            if provider.endpoints != snapshot.endpoints
                || provider.capabilities != snapshot.capabilities
            {
                return Err(AuthError::Invalid);
            }
            Some(provider)
        }
        ClientConfig::GitHub { .. } => None,
    };
    Ok(ResolvedProvider {
        snapshot: snapshot.clone(),
        secret,
        key: *key,
        network,
        oidc,
    })
}

fn endpoint_urls(endpoints: &EffectiveEndpoints) -> [&str; 3] {
    match endpoints {
        EffectiveEndpoints::Oidc {
            authorization_url,
            token_url,
            jwks_url,
        } => [authorization_url, token_url, jwks_url],
        EffectiveEndpoints::GitHub {
            authorize_url,
            token_url,
            api_url,
        } => [authorize_url, token_url, api_url],
    }
}

pub(super) fn validate_client_urls(
    client: &ClientConfig,
    allow_http: bool,
) -> Result<(), AuthError> {
    let issuer = Url::parse(client.issuer()).map_err(AuthError::provider)?;
    crate::config::validate_identity_url(&issuer, allow_http).map_err(AuthError::provider)?;
    if let ClientConfig::GitHub { endpoints, .. } = client {
        for endpoint in [
            &endpoints.authorize_url,
            &endpoints.token_url,
            &endpoints.api_url,
        ] {
            let url = Url::parse(endpoint).map_err(AuthError::provider)?;
            crate::config::validate_identity_url(&url, allow_http).map_err(AuthError::provider)?;
        }
    }
    Ok(())
}

pub(super) fn callback(public_url: &Url, connection: Uuid) -> Result<Url, AuthError> {
    crate::config::validate_identity_url(public_url, true).map_err(AuthError::provider)?;
    if public_url.path() != "/" || public_url.query().is_some() {
        return Err(AuthError::Invalid);
    }
    public_url
        .join(&format!("auth/connections/{connection}/callback"))
        .map_err(AuthError::provider)
}

fn allowed_urls(
    snapshot: &ProviderSnapshot,
) -> Result<std::collections::BTreeSet<(String, String)>, AuthError> {
    let urls = match &snapshot.endpoints {
        EffectiveEndpoints::Oidc {
            token_url,
            jwks_url,
            ..
        } => {
            let issuer = openidconnect::IssuerUrl::new(snapshot.client.issuer().into())
                .map_err(AuthError::provider)?;
            vec![
                (
                    "GET",
                    issuer
                        .join(".well-known/openid-configuration")
                        .map_err(AuthError::provider)?
                        .to_string(),
                ),
                ("POST", token_url.clone()),
                ("GET", jwks_url.clone()),
            ]
        }
        EffectiveEndpoints::GitHub {
            token_url, api_url, ..
        } => {
            let api = Url::parse(api_url).map_err(AuthError::provider)?;
            vec![
                ("POST", token_url.clone()),
                (
                    "GET",
                    api.join("user").map_err(AuthError::provider)?.to_string(),
                ),
                (
                    "GET",
                    api.join("user/emails")
                        .map_err(AuthError::provider)?
                        .to_string(),
                ),
            ]
        }
    };
    urls.iter()
        .map(|(method, raw)| {
            Url::parse(raw)
                .map(|url| (method.to_string(), url.to_string()))
                .map_err(AuthError::provider)
        })
        .collect()
}

pub(super) async fn material(
    connection: Uuid,
    client: &ClientConfig,
    key: &[u8; 32],
) -> Result<(Option<ClientSecret>, Option<[u8; 32]>), AuthError> {
    let path = match client {
        ClientConfig::Oidc {
            client_secret_file, ..
        } => client_secret_file.as_ref(),
        ClientConfig::GitHub {
            client_secret_file, ..
        } => Some(client_secret_file),
    };
    let Some(path) = path else {
        return Ok((None, None));
    };
    let path = path.clone();
    let reference = path.clone();
    let read = async move {
        use tokio::io::AsyncReadExt;
        if !tokio::fs::metadata(&path).await?.is_file() {
            return Err(std::io::Error::other(
                "Provider secret reference must be a regular mounted file",
            ));
        }
        let file = tokio::fs::File::open(path).await?;
        if !file.metadata().await?.is_file() {
            return Err(std::io::Error::other(
                "Provider secret reference is not a regular file",
            ));
        }
        let mut bytes = Vec::new();
        file.take(64 * 1024 + 1).read_to_end(&mut bytes).await?;
        if bytes.len() > 64 * 1024 {
            return Err(std::io::Error::other(
                "Provider secret reference exceeds its byte limit",
            ));
        }
        Ok(bytes)
    };
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(10), read)
        .await
        .map_err(AuthError::provider)?
        .map_err(AuthError::provider)?;
    let text = std::str::from_utf8(&bytes).map_err(AuthError::provider)?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if text.is_empty() {
        return Err(AuthError::Invalid);
    }
    let mut witness = blake3::Hasher::new_keyed(key);
    witness.update(b"crab mounted provider secret version v1\0");
    witness.update(&serde_json::to_vec(&(connection, reference))?);
    witness.update(&bytes);
    Ok((
        Some(ClientSecret::new(text.to_owned())),
        Some(*witness.finalize().as_bytes()),
    ))
}
