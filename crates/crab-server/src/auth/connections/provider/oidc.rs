use super::*;
use crate::auth::connections::OidcTokenAuth;
use openidconnect::{
    AccessTokenHash, AuthType, AuthenticationContextClass, AuthorizationCode,
    AuthorizationCodeHash, ClientId, IssuerUrl, OAuth2TokenResponse, RedirectUrl, Scope,
    TokenResponse,
    core::{CoreAuthenticationFlow, CoreClientAuthMethod},
};

pub(super) struct Provider {
    pub endpoints: EffectiveEndpoints,
    pub capabilities: ProtocolCapabilities,
    client: crate::auth::oidc::Client,
    issuer: String,
    client_id: String,
}

pub(super) async fn discover(
    config: &ClientConfig,
    callback: &Url,
    secret: Option<ClientSecret>,
    network: &network::Network,
) -> Result<Provider, AuthError> {
    let ClientConfig::Oidc {
        issuer, client_id, ..
    } = config
    else {
        return Err(AuthError::Invalid);
    };
    let issuer_url = IssuerUrl::new(issuer.clone()).map_err(AuthError::provider)?;
    let metadata = crate::auth::oidc::OidcProvider::discover_async(issuer_url, network)
        .await
        .map_err(AuthError::provider)?;
    let token = metadata.token_endpoint().ok_or(AuthError::Invalid)?;
    let endpoints = EffectiveEndpoints::Oidc {
        authorization_url: metadata.authorization_endpoint().url().to_string(),
        token_url: token.url().to_string(),
        jwks_url: metadata.jwks_uri().url().to_string(),
    };
    // Discovery omission means Basic for a confidential client. A public
    // registration has no secret and sends only its client ID in the body.
    let token_auth = if secret.is_none() {
        OidcTokenAuth::None
    } else {
        match metadata.token_endpoint_auth_methods_supported() {
            None => OidcTokenAuth::Basic,
            Some(methods) if methods.contains(&CoreClientAuthMethod::ClientSecretBasic) => {
                OidcTokenAuth::Basic
            }
            Some(methods) if methods.contains(&CoreClientAuthMethod::ClientSecretPost) => {
                OidcTokenAuth::Post
            }
            Some(_) => return Err(AuthError::Invalid),
        }
    };
    let auth_type = match token_auth {
        OidcTokenAuth::Basic => AuthType::BasicAuth,
        OidcTokenAuth::None | OidcTokenAuth::Post => AuthType::RequestBody,
    };
    let capabilities = ProtocolCapabilities::Oidc {
        token_auth,
        authorization_response_iss_parameter_supported: metadata
            .additional_metadata()
            .authorization_response_iss_parameter_supported,
        groups_scope: metadata
            .scopes_supported()
            .is_some_and(|scopes| scopes.iter().any(|scope| scope.as_str() == "groups")),
        can_sign_up: metadata
            .additional_metadata()
            .prompt_values_supported
            .iter()
            .any(|value| value == "create"),
    };
    let client = crate::auth::oidc::Client::from_provider_metadata(
        metadata,
        ClientId::new(client_id.clone()),
        secret,
    )
    .set_auth_type(auth_type)
    .set_redirect_uri(RedirectUrl::new(callback.to_string()).map_err(AuthError::provider)?);
    Ok(Provider {
        endpoints,
        capabilities,
        client,
        issuer: issuer.clone(),
        client_id: client_id.clone(),
    })
}

impl Provider {
    pub(super) fn begin(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
        options: BeginOptions,
    ) -> Result<Url, AuthError> {
        let state = state.clone();
        let nonce = nonce.clone();
        let request = self
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                move || state,
                move || nonce,
            )
            .add_scope(Scope::new("profile".into()))
            .set_pkce_challenge(challenge.clone());
        let request = if options.notification_email {
            request
                .add_scope(Scope::new("email".into()))
                .add_extra_param(
                    "claims",
                    r#"{"id_token":{"groups":null,"email":null,"email_verified":null}}"#,
                )
        } else {
            request.add_extra_param("claims", r#"{"id_token":{"groups":null}}"#)
        };
        let request = if self.capabilities.groups_scope() {
            request.add_scope(Scope::new("groups".into()))
        } else {
            request
        };
        let request = if options.sign_up {
            request.add_extra_param("prompt", "create")
        } else {
            request
        };
        Ok(request.url().0)
    }

    pub(super) fn begin_account_proof(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
    ) -> Result<Url, AuthError> {
        self.begin_proof(state, nonce, challenge, Some(std::time::Duration::ZERO))
    }

    pub(super) fn begin_identity_proof(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
    ) -> Result<Url, AuthError> {
        self.begin_proof(state, nonce, challenge, None)
    }

    fn begin_proof(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
        max_age: Option<std::time::Duration>,
    ) -> Result<Url, AuthError> {
        // Account-control proof needs no profile, email or group authority.
        let state = state.clone();
        let nonce = nonce.clone();
        let request = self
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                move || state,
                move || nonce,
            )
            .set_pkce_challenge(challenge.clone());
        let request = match max_age {
            Some(age) => request.set_max_age(age),
            None => request,
        };
        Ok(request.url().0)
    }

    pub(super) fn begin_tenant_sso(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
        policy: &crate::cells::tenant::sso::AssurancePolicy,
    ) -> Result<Url, AuthError> {
        use crate::cells::tenant::sso::AssuranceRequirement;
        policy.validate().map_err(AuthError::verification)?;
        let state = state.clone();
        let nonce = nonce.clone();
        let request = self
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                move || state,
                move || nonce,
            )
            .set_pkce_challenge(challenge.clone())
            .set_max_age(std::time::Duration::from_secs(policy.max_auth_age_secs));
        // ACR requests are voluntary. Only literal signed returned equality
        // earns policy authority; never combine this with claims.acr.
        let request = match &policy.requirement {
            AssuranceRequirement::SignedAuthentication => request,
            AssuranceRequirement::ExactAcr { value } => {
                request.add_auth_context_value(AuthenticationContextClass::new(value.clone()))
            }
        };
        Ok(request.url().0)
    }

    pub(super) async fn finish(
        &self,
        code: &str,
        nonce: &Nonce,
        verifier: PkceCodeVerifier,
        network: &network::Network,
    ) -> Result<VerifiedIdentity, AuthError> {
        let authorization_code = AuthorizationCode::new(code.to_owned());
        let tokens = self
            .client
            .exchange_code(authorization_code.clone())
            .map_err(AuthError::provider)?
            .set_pkce_verifier(verifier)
            .request_async(network)
            .await
            .map_err(AuthError::provider)?;
        let id_token = tokens.id_token().ok_or(AuthError::Invalid)?;
        let verifier = self.client.id_token_verifier();
        let claims = id_token
            .claims(&verifier, nonce)
            .map_err(AuthError::verification)?;
        if claims
            .authorized_party()
            .is_some_and(|party| party.as_str() != self.client_id)
            || (claims.audiences().len() > 1 && claims.authorized_party().is_none())
        {
            return Err(AuthError::Invalid);
        }
        let algorithm = id_token.signing_alg().map_err(AuthError::verification)?;
        let key = id_token
            .signing_key(&verifier)
            .map_err(AuthError::verification)?;
        if let Some(expected) = claims.access_token_hash() {
            let actual = AccessTokenHash::from_token(tokens.access_token(), algorithm, key)
                .map_err(AuthError::verification)?;
            if actual != *expected {
                return Err(AuthError::Invalid);
            }
        }
        if let Some(expected) = claims.code_hash() {
            let actual = AuthorizationCodeHash::from_code(&authorization_code, algorithm, key)
                .map_err(AuthError::verification)?;
            if actual != *expected {
                return Err(AuthError::Invalid);
            }
        }
        let now = crate::auth::now_epoch()?;
        if claims.issue_time().timestamp()
            > i64::try_from(now)
                .map_err(AuthError::verification)?
                .saturating_add(60)
        {
            return Err(AuthError::Invalid);
        }
        let expires_at =
            u64::try_from(claims.expiration().timestamp()).map_err(AuthError::verification)?;
        if expires_at <= now {
            return Err(AuthError::Invalid);
        }
        let auth_time = claims
            .auth_time()
            .map(|time| u64::try_from(time.timestamp()).map_err(AuthError::verification))
            .transpose()?;
        let acr = claims
            .auth_context_ref()
            .map(|value| value.as_str().to_owned());
        let amr = claims
            .auth_method_refs()
            .as_ref()
            .map_or_else(Vec::new, |methods| {
                methods
                    .iter()
                    .map(|value| value.as_str().to_owned())
                    .collect::<Vec<_>>()
            });
        let subject = claims.subject().as_str().to_owned();
        let name = claims
            .preferred_username()
            .map_or(subject.as_str(), |name| name.as_str())
            .to_owned();
        let email = claims
            .email()
            .filter(|_| claims.email_verified() == Some(true))
            .map(|email| email.as_str().to_owned());
        Ok(VerifiedIdentity {
            identity: Identity {
                issuer: self.issuer.clone(),
                subject,
                name,
            },
            groups: claims.additional_claims().groups()?,
            expires_at,
            verified_at: now,
            auth_time,
            acr,
            amr,
            verified_email: email,
            sid: claims.additional_claims().sid().cloned(),
            observed: [0; 32],
            proof: [0; 32],
        })
    }
}
