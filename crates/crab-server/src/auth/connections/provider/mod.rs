use super::{
    ClientConfig, EffectiveEndpoints, ProtocolCapabilities, RuntimeSnapshot, TestEvidence,
};
use crate::{
    auth::{AuthError, Identity},
    cells::directory::connections::Owner,
};
use openidconnect::{
    AsyncHttpClient, ClientSecret, CsrfToken, Nonce, PkceCodeChallenge, PkceCodeVerifier,
};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

mod github;
mod logout;
pub(crate) use logout::logout_verification;
mod network;
mod oidc;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderSnapshot {
    pub connection: Uuid,
    pub owner: Owner,
    pub client: ClientConfig,
    pub callback: String,
    pub secret_version: Option<[u8; 32]>,
    pub endpoints: EffectiveEndpoints,
    pub capabilities: ProtocolCapabilities,
    pub metadata_witness: [u8; 32],
}

impl ProviderSnapshot {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        self.client.validate()?;
        let callback = super::identity_url(&self.callback)?;
        if self.owner != Owner::Platform
            || self.connection.is_nil()
            || callback.path() != format!("/auth/connections/{}/callback", self.connection)
            || callback.query().is_some()
        {
            return Err("Provider snapshot requires its exact platform-owned callback");
        }
        let required = match &self.client {
            ClientConfig::Oidc {
                client_secret_file, ..
            } => client_secret_file.is_some(),
            ClientConfig::GitHub { .. } => true,
        };
        if required != self.secret_version.is_some() {
            return Err("Provider snapshot secret reference version differs");
        }
        self.capabilities.validate(&self.client)?;
        match (&self.client, &self.endpoints) {
            (
                ClientConfig::Oidc { .. },
                EffectiveEndpoints::Oidc {
                    authorization_url,
                    token_url,
                    jwks_url,
                },
            ) => {
                for endpoint in [authorization_url, token_url, jwks_url] {
                    super::identity_url(endpoint)?;
                }
            }
            (
                ClientConfig::GitHub { endpoints, .. },
                EffectiveEndpoints::GitHub {
                    authorize_url,
                    token_url,
                    api_url,
                },
            ) if endpoints.authorize_url == *authorize_url
                && endpoints.token_url == *token_url
                && endpoints.api_url == *api_url => {}
            _ => return Err("Provider snapshot protocol or endpoints differ"),
        }
        Ok(())
    }

    pub(crate) fn validate_authorization_response(
        &self,
        issuer: Option<&str>,
    ) -> Result<(), AuthError> {
        self.capabilities
            .validate_authorization_response(self.client.issuer(), issuer)
            .map_err(|_| AuthError::Invalid)
    }

    pub(crate) fn digest(&self) -> Result<[u8; 32], serde_json::Error> {
        Ok(blake3::derive_key(
            "crab pending provider snapshot v1",
            &serde_json::to_vec(self)?,
        ))
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct BeginOptions {
    pub notification_email: bool,
    pub sign_up: bool,
}

pub(crate) struct ResolvedProvider {
    snapshot: ProviderSnapshot,
    secret: Option<ClientSecret>,
    key: [u8; 32],
    network: network::Network,
    oidc: Option<oidc::Provider>,
}

#[derive(Serialize)]
struct VerifiedClaims<'a> {
    identity: &'a Identity,
    groups: &'a [String],
    expires_at: u64,
    verified_at: u64,
    auth_time: Option<u64>,
    acr: &'a Option<String>,
    amr: &'a [String],
    verified_email: &'a Option<String>,
}

// This result is constructed only after provider verification. Its private
// keyed proof prevents altered display/assurance facts becoming test evidence.
pub(crate) struct VerifiedIdentity {
    pub identity: Identity,
    pub groups: Vec<String>,
    pub expires_at: u64,
    pub verified_at: u64,
    pub auth_time: Option<u64>,
    pub acr: Option<String>,
    pub amr: Vec<String>,
    pub verified_email: Option<String>,
    observed: [u8; 32],
    proof: [u8; 32],
}

impl VerifiedIdentity {
    fn claims(&self) -> VerifiedClaims<'_> {
        VerifiedClaims {
            identity: &self.identity,
            groups: &self.groups,
            expires_at: self.expires_at,
            verified_at: self.verified_at,
            auth_time: self.auth_time,
            acr: &self.acr,
            amr: &self.amr,
            verified_email: &self.verified_email,
        }
    }
}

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
    client.validate().map_err(|_| AuthError::Invalid)?;
    let callback = callback(public_url, connection)?;
    validate_client_urls(client, public_url.scheme() == "http")?;
    let (secret, version) = material(connection, client, key).await?;
    let network = network::Network::new(public_url.scheme() == "http", None, key);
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
    snapshot.validate().map_err(|_| AuthError::Invalid)?;
    for endpoint in endpoint_urls(&snapshot.endpoints) {
        let url = Url::parse(endpoint).map_err(AuthError::provider)?;
        crate::config::validate_identity_url(&url, public_url.scheme() == "http")
            .map_err(AuthError::provider)?;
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
    validate_client_urls(&snapshot.client, public_url.scheme() == "http")?;
    for endpoint in endpoint_urls(&snapshot.endpoints) {
        let url = Url::parse(endpoint).map_err(AuthError::provider)?;
        crate::config::validate_identity_url(&url, public_url.scheme() == "http")
            .map_err(AuthError::provider)?;
    }
    let callback = callback(public_url, snapshot.connection)?;
    if callback.as_str() != snapshot.callback {
        return Err(AuthError::Invalid);
    }
    let (secret, version) = material(snapshot.connection, &snapshot.client, key).await?;
    if version != snapshot.secret_version {
        return Err(AuthError::Invalid);
    }
    let allowed = allowed_urls(snapshot)?;
    let network = network::Network::new(public_url.scheme() == "http", Some(allowed), key);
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

fn validate_client_urls(client: &ClientConfig, allow_http: bool) -> Result<(), AuthError> {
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

fn callback(public_url: &Url, connection: Uuid) -> Result<Url, AuthError> {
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

async fn material(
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

pub(in crate::auth) struct IdentityProof {
    pub identity: crate::cells::directory::IdentityKey,
    pub auth_time: Option<u64>,
    pub verified_at: u64,
}

impl ResolvedProvider {
    pub(crate) fn snapshot(&self) -> &ProviderSnapshot {
        &self.snapshot
    }
    pub(crate) fn can_sign_up(&self) -> bool {
        matches!(
            self.snapshot.capabilities,
            ProtocolCapabilities::Oidc {
                can_sign_up: true,
                ..
            }
        )
    }

    pub(crate) fn begin(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
        options: BeginOptions,
    ) -> Result<Url, AuthError> {
        if challenge.method().as_str() != "S256" || (options.sign_up && !self.can_sign_up()) {
            return Err(AuthError::Invalid);
        }
        match &self.oidc {
            Some(provider) => provider.begin(state, nonce, challenge, options),
            None => github::begin(&self.snapshot, state, challenge, options),
        }
    }

    pub(in crate::auth) fn begin_account_proof(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
    ) -> Result<Url, AuthError> {
        if challenge.method().as_str() != "S256" {
            return Err(AuthError::Invalid);
        }
        self.oidc
            .as_ref()
            .ok_or(AuthError::Invalid)?
            .begin_account_proof(state, nonce, challenge)
    }

    pub(in crate::auth) fn begin_identity_proof(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
    ) -> Result<Url, AuthError> {
        if challenge.method().as_str() != "S256" {
            return Err(AuthError::Invalid);
        }
        match &self.oidc {
            Some(provider) => provider.begin_identity_proof(state, nonce, challenge),
            None => github::begin(&self.snapshot, state, challenge, BeginOptions::default()),
        }
    }

    pub(in crate::auth) async fn finish_identity_proof(
        &self,
        code: &str,
        nonce: &Nonce,
        verifier: PkceCodeVerifier,
    ) -> Result<IdentityProof, AuthError> {
        let verified = self.finish_verified(code, nonce, verifier, false).await?;
        Ok(IdentityProof {
            identity: crate::cells::directory::IdentityKey {
                issuer: verified.identity.issuer,
                subject: verified.identity.subject,
            },
            auth_time: verified.auth_time,
            verified_at: verified.verified_at,
        })
    }

    pub(crate) async fn finish(
        &self,
        code: &str,
        nonce: &Nonce,
        verifier: PkceCodeVerifier,
        notification_email: bool,
    ) -> Result<VerifiedIdentity, AuthError> {
        let identity = self
            .finish_verified(code, nonce, verifier, notification_email)
            .await?;
        if identity.identity.name.is_empty()
            || identity.identity.name.chars().count() > 160
            || identity.identity.name.chars().any(char::is_control)
        {
            return Err(AuthError::Invalid);
        }
        Ok(identity)
    }

    async fn finish_verified(
        &self,
        code: &str,
        nonce: &Nonce,
        verifier: PkceCodeVerifier,
        notification_email: bool,
    ) -> Result<VerifiedIdentity, AuthError> {
        if code.is_empty() || code.len() > 16 * 1024 || code.chars().any(char::is_control) {
            return Err(AuthError::Invalid);
        }
        // A symlink rotation or mounted update after begin cannot silently use
        // either an old credential or an untested replacement at exchange time.
        let (_, version) =
            material(self.snapshot.connection, &self.snapshot.client, &self.key).await?;
        if version != self.snapshot.secret_version {
            return Err(AuthError::Invalid);
        }
        let mut identity = match &self.oidc {
            Some(provider) => {
                provider
                    .finish(code, nonce, verifier, &self.network)
                    .await?
            }
            None => github::finish(self, code, verifier, notification_email).await?,
        };
        crate::cells::directory::IdentityKey {
            issuer: identity.identity.issuer.clone(),
            subject: identity.identity.subject.clone(),
        }
        .validate()
        .map_err(|_| AuthError::Invalid)?;
        let protocol = match &self.snapshot.client {
            ClientConfig::Oidc { .. } => crate::AuthProvider::Oidc,
            ClientConfig::GitHub { .. } => crate::AuthProvider::GitHub,
        };
        crate::auth::AuthenticationEvidence {
            verified_at: identity.verified_at,
            auth_time: identity.auth_time,
            acr: identity.acr.clone(),
            amr: identity.amr.clone(),
        }
        .validate(protocol, crate::auth::now_epoch()?)?;
        identity.observed = self.network.witness()?;
        identity.proof = self.proof(&identity)?;
        Ok(identity)
    }

    fn proof(&self, verified: &VerifiedIdentity) -> Result<[u8; 32], AuthError> {
        let mut hasher = blake3::Hasher::new_keyed(&self.key);
        hasher.update(b"crab verified provider round trip v1\0");
        hasher.update(&self.snapshot.digest()?);
        hasher.update(&verified.observed);
        hasher.update(&serde_json::to_vec(&verified.claims())?);
        Ok(*hasher.finalize().as_bytes())
    }

    pub(crate) fn test_evidence(
        &self,
        verified: &VerifiedIdentity,
    ) -> Result<TestEvidence, AuthError> {
        if verified.proof != self.proof(verified)? {
            return Err(AuthError::Invalid);
        }
        let evidence = TestEvidence {
            client: self.snapshot.client.clone(),
            callback: self.snapshot.callback.clone(),
            secret_version: self.snapshot.secret_version,
            endpoints: self.snapshot.endpoints.clone(),
            capabilities: self.snapshot.capabilities,
            network_evidence: verified.proof,
        };
        evidence
            .validate(self.snapshot.connection)
            .map_err(|_| AuthError::Invalid)?;
        Ok(evidence)
    }
}
