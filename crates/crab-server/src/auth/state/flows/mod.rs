use super::*;
use crate::auth::FlowPhase;
use openidconnect::{Nonce, PkceCodeVerifier};

pub(in crate::auth) const FLOW_FORMAT: u8 = 7;
pub(in crate::auth) const FLOW_KIND: &str = "connection-flows";
pub(in crate::auth) const FLOW_BYTES: u64 = 256 * 1024;

fn validate(flow: &Flow) -> Result<(), AuthError> {
    let now = now_epoch()?;
    if flow.expires_at <= now
        || flow.expires_at > now.saturating_add(super::super::FLOW_LIFETIME.as_secs())
        || flow.nonce.secret().is_empty()
        || flow.nonce.secret().len() > 1024
        || !(43..=128).contains(&flow.verifier.secret().len())
        || !flow
            .verifier
            .secret()
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
    {
        return Err(AuthError::Invalid);
    }
    if let FlowPurpose::SignIn(sign_in) = &flow.purpose {
        let value = &sign_in.return_to;
        if !value.starts_with('/')
            || value.starts_with("//")
            || value.contains('\\')
            || value.chars().any(char::is_control)
        {
            return Err(AuthError::Invalid);
        }
        let callback = url::Url::parse(&flow.provider.callback).map_err(AuthError::provider)?;
        let destination = callback.join(value).map_err(AuthError::provider)?;
        if destination.origin() != callback.origin() || destination.path().starts_with("/auth/") {
            return Err(AuthError::Invalid);
        }
    }
    Ok(())
}

mod oauth_state;
pub(crate) use oauth_state::OAuthState;

enum FlowTransition<'a> {
    BindBrowser,
    Callback {
        issuer: Option<&'a str>,
        browser: Option<Key>,
    },
}

impl Authentication {
    pub(in crate::auth) async fn store_flow(
        &self,
        state: &OAuthState,
        flow: Flow,
    ) -> Result<(), AuthError> {
        validate(&flow)?;
        self.state
            .validate_flow_context(&flow.purpose, &flow.provider)
            .await?;
        let record = StoredFlow {
            format: FLOW_FORMAT,
            state: state.clone(),
            phase: match &flow.purpose {
                FlowPurpose::SignIn(_) => FlowPhase::AwaitingProvider,
                FlowPurpose::TestConnection(_) | FlowPurpose::TestTenantConnection(_) => {
                    FlowPhase::AwaitingBrowser
                }
                FlowPurpose::LinkIdentity(_) | FlowPurpose::TenantSso(_) => {
                    FlowPhase::AwaitingProvider
                }
            },
            provider: flow.provider,
            purpose: flow.purpose,
            nonce: flow.nonce.secret().clone(),
            verifier: flow.verifier.secret().clone(),
            expires_at: flow.expires_at,
        };
        let bytes = serde_json::to_vec(&record)?;
        if bytes.len() as u64 > FLOW_BYTES {
            return Err(AuthError::Invalid);
        }
        self.state
            .store
            .create_strict(
                &self.state.path(FLOW_KIND, &state.key()),
                Bytes::from(bytes),
            )
            .await?;
        Ok(())
    }

    pub(in crate::auth) async fn begin_test_flow(
        &self,
        state: &OAuthState,
        connection: uuid::Uuid,
        receiving_callback: &str,
    ) -> Result<Flow, AuthError> {
        self.transition_flow(
            state,
            connection,
            receiving_callback,
            FlowTransition::BindBrowser,
        )
        .await
    }

    pub(in crate::auth) async fn take_flow(
        &self,
        state: &OAuthState,
        connection: uuid::Uuid,
        receiving_callback: &str,
        response_issuer: Option<&str>,
        browser_session: Option<Key>,
    ) -> Result<Flow, AuthError> {
        self.transition_flow(
            state,
            connection,
            receiving_callback,
            FlowTransition::Callback {
                issuer: response_issuer,
                browser: browser_session,
            },
        )
        .await
    }

    async fn transition_flow(
        &self,
        state: &OAuthState,
        connection: uuid::Uuid,
        receiving_callback: &str,
        transition: FlowTransition<'_>,
    ) -> Result<Flow, AuthError> {
        let authority = &self.state;
        let path = authority.path(FLOW_KIND, &state.key());
        let (body, etag) = authority
            .store
            .get_with_etag_bounded(&path, FLOW_BYTES)
            .await
            .map_err(|error| match error {
                StorageError::NotFound { .. } => AuthError::Invalid,
                error => AuthError::Storage(error),
            })?;
        let value: serde_json::Value = serde_json::from_slice(&body)?;
        if value.get("format").and_then(serde_json::Value::as_u64) != Some(u64::from(FLOW_FORMAT)) {
            return Err(AuthError::Invalid);
        }
        let mut record: StoredFlow = serde_json::from_value(value)?;
        if record.format != FLOW_FORMAT
            || record.state != *state
            || connection.is_nil()
            || record.provider.connection != connection
            || record.provider.callback != receiving_callback
        {
            return Err(AuthError::Invalid);
        }
        let next_phase = match transition {
            FlowTransition::BindBrowser => {
                if record.phase != FlowPhase::AwaitingBrowser
                    || record.purpose.connection_test_owner().is_none()
                {
                    return Err(AuthError::Invalid);
                }
                FlowPhase::AwaitingProvider
            }
            FlowTransition::Callback { issuer, browser } => {
                if let FlowPurpose::LinkIdentity(link) = &record.purpose
                    && browser != Some(link.parent.session)
                {
                    return Err(AuthError::Invalid);
                }
                // Tenant evidence augments only this captured Platform session.
                // Compare the browser before spending its one-use flow/nonce.
                if let FlowPurpose::TenantSso(context) = &record.purpose
                    && browser != Some(context.candidate.parent.key)
                {
                    return Err(AuthError::Invalid);
                }
                if record.phase != FlowPhase::AwaitingProvider {
                    return Err(AuthError::Invalid);
                }
                record.provider.validate_authorization_response(issuer)?;
                FlowPhase::Consumed
            }
        };
        if record.expires_at <= now_epoch()? {
            return Err(AuthError::Invalid);
        }
        let flow = Flow {
            provider: record.provider.clone(),
            purpose: record.purpose.clone(),
            nonce: Nonce::new(record.nonce.clone()),
            verifier: PkceCodeVerifier::new(record.verifier.clone()),
            expires_at: record.expires_at,
        };
        validate(&flow)?;
        // Native revision checks precede the one-use CAS and nonce release.
        // A stopped/replaced client cannot send a code to its former endpoint.
        authority
            .validate_flow_context(&flow.purpose, &flow.provider)
            .await?;
        record.phase = next_phase;
        authority
            .store
            .update(&path, Bytes::from(serde_json::to_vec(&record)?), etag)
            .await
            .map_err(|error| match error {
                StorageError::StateConflict { .. } => AuthError::Invalid,
                error => AuthError::Storage(error),
            })?;
        Ok(flow)
    }
}

#[cfg(test)]
mod tests;
