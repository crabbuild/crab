use crate::{app, server::Server};
use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Source {
    Local { fingerprint: String },
    Provider { fingerprint: String, issuer: String },
}

impl Source {
    pub(super) fn fingerprint(&self) -> &str {
        match self {
            Self::Local { fingerprint } | Self::Provider { fingerprint, .. } => fingerprint,
        }
    }

    pub(super) fn issuer(&self) -> Option<&str> {
        match self {
            Self::Local { .. } => None,
            Self::Provider { issuer, .. } => Some(issuer),
        }
    }
}

pub(super) fn configured(server: &Server, domain: &'static str) -> app::Result<Source> {
    let client = server
        .auth
        .as_ref()
        .map(|auth| auth.configured_client_for_import())
        .transpose()
        .map_err(|error| app::Error::IdentityAuthority(Box::new(error)))?;
    // Bind preparation to the original registration and mounted references.
    // Secret rotation must not copy credentials into reports or migration receipts.
    let fingerprint =
        blake3::Hash::from_bytes(blake3::derive_key(domain, &serde_json::to_vec(&client)?))
            .to_hex()
            .to_string();
    Ok(match server.auth.as_ref() {
        None => Source::Local { fingerprint },
        Some(auth) => Source::Provider {
            fingerprint,
            issuer: auth.issuer().into(),
        },
    })
}
