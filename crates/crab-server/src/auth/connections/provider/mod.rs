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
pub(crate) use logout::{logout_verification, tenant_logout_verification};
mod connection_test;
mod tenant_sso;
pub(crate) use tenant_sso::{
    resolve_tenant_sso, resume_tenant_sso, tenant_sid, validate_accepted_proof,
    validate_tenant_sso_snapshot,
};
mod network;
mod oidc;
mod resolution;
pub(crate) use connection_test::{resolve_connection_test, resume_connection_test};
use resolution::material;
#[cfg(test)]
pub(crate) use resolution::resolve_candidate;
#[cfg(test)]
use resolution::validate_client_urls;
pub(crate) use resolution::{resolve_runtime, resume_test};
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
        if self.owner != Owner::Platform {
            return Err("Provider snapshot requires its exact platform-owned callback");
        }
        self.validate_shape()
    }

    pub(crate) fn validate_connection_test(
        &self,
        expected_owner: Owner,
    ) -> Result<(), &'static str> {
        if self.owner != expected_owner
            || matches!(expected_owner, Owner::Tenant { tenant } if tenant.is_nil())
            || matches!(expected_owner, Owner::Tenant { .. })
                && !matches!(self.client, ClientConfig::Oidc { .. })
        {
            return Err("Connection test differs from its native owner or supported protocol");
        }
        self.validate_shape()
    }

    fn validate_shape(&self) -> Result<(), &'static str> {
        self.client.validate()?;
        let callback = super::identity_url(&self.callback)?;
        if self.connection.is_nil()
            || callback.path() != format!("/auth/connections/{}/callback", self.connection)
            || callback.query().is_some()
        {
            return Err("Provider snapshot requires its exact callback");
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

// A test can earn only configuration evidence. Its provider cannot escape as
// a serving identity, even when an untrusted Tenant IdP claims a global user.
pub(crate) struct ResolvedConnectionTest {
    provider: ResolvedProvider,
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
    sid: &'a Option<serde_json::Value>,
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
    sid: Option<serde_json::Value>,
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
            sid: &self.sid,
        }
    }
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
