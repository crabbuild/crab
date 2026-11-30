pub(crate) mod lifecycle;
pub(crate) mod management;
pub(crate) mod provider;
pub(crate) use lifecycle::{
    EffectiveEndpoints, OidcTokenAuth, ProtocolCapabilities, RuntimeSnapshot, TestEvidence,
};

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Draft {
    pub id: Uuid,
    pub name: String,
    pub client: ClientConfig,
    pub version: u64,
}

pub(crate) fn validate_draft(name: &str, client: &ClientConfig) -> Result<(), &'static str> {
    if name.is_empty()
        || name.trim() != name
        || name.chars().count() > 100
        || name.chars().any(char::is_control)
    {
        return Err(
            "Connection name must contain 1–100 characters without surrounding whitespace or controls",
        );
    }
    client.validate()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "protocol", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ClientConfig {
    Oidc {
        issuer: String,
        client_id: String,
        client_secret_file: Option<PathBuf>,
    },
    #[serde(rename = "github")]
    GitHub {
        issuer: String,
        client_id: String,
        client_secret_file: PathBuf,
        #[serde(default)]
        endpoints: crate::GitHubConfig,
    },
}

impl ClientConfig {
    pub(crate) fn issuer(&self) -> &str {
        match self {
            Self::Oidc { issuer, .. } | Self::GitHub { issuer, .. } => issuer,
        }
    }

    pub(crate) fn validate_replacement(&self, previous: &Self) -> Result<(), &'static str> {
        // Fixed bindings identify (connection, issuer, subject). Reinterpreting
        // that namespace through another protocol could reuse an unrelated account.
        if std::mem::discriminant(self) != std::mem::discriminant(previous) {
            return Err(
                "Connection protocol is immutable; create a new connection UUID to change it",
            );
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        let (issuer, client_id, secret) = match self {
            Self::Oidc {
                issuer,
                client_id,
                client_secret_file,
            } => (issuer, client_id, client_secret_file.as_deref()),
            Self::GitHub {
                issuer,
                client_id,
                client_secret_file,
                endpoints,
            } => {
                for endpoint in [
                    &endpoints.authorize_url,
                    &endpoints.token_url,
                    &endpoints.api_url,
                ] {
                    identity_url(endpoint)?;
                }
                if !Url::parse(&endpoints.api_url)
                    .map_err(|_| "GitHub API URL is invalid")?
                    .path()
                    .ends_with('/')
                {
                    return Err("GitHub API URL must end with a slash");
                }
                (issuer, client_id, Some(client_secret_file.as_path()))
            }
        };
        let issuer_url = identity_url(issuer)?;
        if issuer_url.query().is_some() {
            return Err("Connection issuer must not contain a query");
        }
        if client_id.is_empty()
            || client_id.chars().count() > 1024
            || client_id.chars().any(char::is_control)
        {
            return Err("Connection client ID must contain 1–1024 characters without controls");
        }
        if secret.is_some_and(|path| !valid_secret_reference(path)) {
            return Err(
                "Connection secret reference must be an absolute mounted file path of at most 4096 characters",
            );
        }
        Ok(())
    }
}

fn valid_secret_reference(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .is_some_and(|path| path.chars().count() <= 4096 && !path.chars().any(char::is_control))
}

fn identity_url(value: &str) -> Result<Url, &'static str> {
    if value.is_empty()
        || value.trim() != value
        || value.chars().count() > 4096
        || value.chars().any(char::is_control)
    {
        return Err(
            "Connection endpoints must contain 1–4096 characters without surrounding whitespace or controls",
        );
    }
    let url = Url::parse(value).map_err(|_| "Connection endpoint must be a valid identity URL")?;
    // This validates a draft, without making a request. Activation must enforce
    // the installation's outbound network policy, including resolved addresses.
    crate::config::validate_identity_url(&url, true)
        .map_err(|_| "Connection endpoints require HTTPS; development HTTP is loopback-only")?;
    Ok(url)
}
