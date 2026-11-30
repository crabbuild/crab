use super::{ClientConfig, identity_url};
use crate::cells::directory::connections::Owner;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "protocol", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum EffectiveEndpoints {
    Oidc {
        authorization_url: String,
        token_url: String,
        jwks_url: String,
    },
    #[serde(rename = "github")]
    GitHub {
        authorize_url: String,
        token_url: String,
        api_url: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OidcTokenAuth {
    None,
    Basic,
    Post,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "protocol", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ProtocolCapabilities {
    Oidc {
        token_auth: OidcTokenAuth,
        groups_scope: bool,
        can_sign_up: bool,
        authorization_response_iss_parameter_supported: bool,
    },
    #[serde(rename = "github")]
    GitHub,
}

impl ProtocolCapabilities {
    pub(crate) fn validate(self, client: &ClientConfig) -> Result<(), &'static str> {
        match (client, self) {
            (
                ClientConfig::Oidc {
                    client_secret_file, ..
                },
                Self::Oidc { token_auth, .. },
            ) if client_secret_file.is_some() == (token_auth != OidcTokenAuth::None) => Ok(()),
            (ClientConfig::GitHub { .. }, Self::GitHub) => Ok(()),
            _ => Err("Connection tested capabilities do not match its client authentication"),
        }
    }

    pub(crate) fn groups_scope(self) -> bool {
        matches!(
            self,
            Self::Oidc {
                groups_scope: true,
                ..
            }
        )
    }

    pub(crate) fn can_sign_up(self) -> bool {
        matches!(
            self,
            Self::Oidc {
                can_sign_up: true,
                ..
            }
        )
    }

    pub(crate) fn authorization_response_iss_parameter_supported(self) -> bool {
        matches!(
            self,
            Self::Oidc {
                authorization_response_iss_parameter_supported: true,
                ..
            }
        )
    }

    pub(crate) fn validate_authorization_response(
        self,
        expected_issuer: &str,
        issuer: Option<&str>,
    ) -> Result<(), &'static str> {
        match issuer {
            Some(value) if value != expected_issuer => {
                Err("Authorization response issuer differs from the tested connection")
            }
            None if self.authorization_response_iss_parameter_supported() => {
                Err("Authorization response issuer is missing")
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestEvidence {
    pub client: ClientConfig,
    pub callback: String,
    // The trusted driver derives an opaque version commitment with its state
    // key and rechecks mounted material at use; never persist secret bytes here.
    pub secret_version: Option<[u8; 32]>,
    pub endpoints: EffectiveEndpoints,
    pub capabilities: ProtocolCapabilities,
    pub network_evidence: [u8; 32],
}

impl TestEvidence {
    pub(crate) fn validate(&self, connection: Uuid) -> Result<(), &'static str> {
        self.client.validate()?;
        let callback = identity_url(&self.callback)?;
        if connection.is_nil()
            || callback.path() != format!("/auth/connections/{connection}/callback")
            || callback.query().is_some()
        {
            return Err("Connection test callback does not match its connection");
        }
        let requires_secret = match &self.client {
            ClientConfig::Oidc {
                client_secret_file, ..
            } => client_secret_file.is_some(),
            ClientConfig::GitHub { .. } => true,
        };
        if self.secret_version.is_some() != requires_secret {
            return Err("Connection test must bind its exact mounted secret version");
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
                    identity_url(endpoint)?;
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
            _ => return Err("Connection test endpoints do not match its provider registration"),
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeSnapshot {
    pub connection: Uuid,
    pub owner: Owner,
    pub generation: u64,
    pub draft_version: u64,
    pub test: Uuid,
    pub evidence: TestEvidence,
}

impl RuntimeSnapshot {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.generation == 0
            || self.draft_version == 0
            || self.test.is_nil()
            || matches!(self.owner, Owner::Tenant { tenant } if tenant.is_nil())
        {
            return Err("Connection runtime snapshot contains an invalid owner or revision");
        }
        self.evidence.validate(self.connection)
    }

    pub(crate) fn digest(&self) -> Result<[u8; 32], serde_json::Error> {
        Ok(blake3::derive_key(
            "crab connection runtime snapshot v1",
            &serde_json::to_vec(self)?,
        ))
    }
}

#[cfg(test)]
mod tests;
