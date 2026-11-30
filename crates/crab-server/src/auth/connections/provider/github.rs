use super::*;
use serde::de::DeserializeOwned;

pub(super) fn begin(
    snapshot: &ProviderSnapshot,
    state: &CsrfToken,
    challenge: &PkceCodeChallenge,
    options: BeginOptions,
) -> Result<Url, AuthError> {
    let EffectiveEndpoints::GitHub { authorize_url, .. } = &snapshot.endpoints else {
        return Err(AuthError::Invalid);
    };
    let ClientConfig::GitHub { client_id, .. } = &snapshot.client else {
        return Err(AuthError::Invalid);
    };
    let mut url = Url::parse(authorize_url).map_err(AuthError::provider)?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &snapshot.callback)
        .append_pair("response_type", "code")
        .append_pair(
            "scope",
            if options.notification_email {
                "read:user user:email"
            } else {
                "read:user"
            },
        )
        .append_pair("state", state.secret())
        .append_pair("code_challenge", challenge.as_str())
        .append_pair("code_challenge_method", "S256");
    Ok(url)
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}
#[derive(Deserialize)]
struct User {
    id: u64,
    login: String,
    name: Option<String>,
}
#[derive(Deserialize)]
struct Email {
    email: String,
    verified: bool,
    primary: bool,
}

fn json<T: DeserializeOwned>(response: openidconnect::HttpResponse) -> Result<T, AuthError> {
    if !response.status().is_success() {
        return Err(AuthError::Invalid);
    }
    serde_json::from_slice(response.body()).map_err(AuthError::provider)
}

fn request(
    method: &str,
    url: &str,
    access_token: Option<&str>,
    body: Vec<u8>,
) -> Result<openidconnect::HttpRequest, AuthError> {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(url)
        .header(
            "accept",
            if method == "POST" {
                "application/json"
            } else {
                "application/vnd.github+json"
            },
        )
        .header("user-agent", "crab-server")
        .header("x-github-api-version", "2022-11-28");
    if let Some(token) = access_token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if method == "POST" {
        builder = builder.header("content-type", "application/x-www-form-urlencoded");
    }
    builder.body(body).map_err(AuthError::provider)
}

pub(super) async fn finish(
    provider: &ResolvedProvider,
    code: &str,
    verifier: PkceCodeVerifier,
    notification_email: bool,
) -> Result<VerifiedIdentity, AuthError> {
    let ClientConfig::GitHub {
        issuer, client_id, ..
    } = &provider.snapshot.client
    else {
        return Err(AuthError::Invalid);
    };
    let EffectiveEndpoints::GitHub {
        token_url, api_url, ..
    } = &provider.snapshot.endpoints
    else {
        return Err(AuthError::Invalid);
    };
    let secret = provider.secret.as_ref().ok_or(AuthError::Invalid)?;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("client_id", client_id.as_str()),
            ("client_secret", secret.secret().as_str()),
            ("code", code),
            ("redirect_uri", provider.snapshot.callback.as_str()),
            ("code_verifier", verifier.secret().as_str()),
        ])
        .finish()
        .into_bytes();
    let token: Token = json(
        provider
            .network
            .send(request("POST", token_url, None, body)?, 64 * 1024)
            .await?,
    )?;
    if token.access_token.is_empty() || token.access_token.len() > 16 * 1024 {
        return Err(AuthError::Invalid);
    }
    let api = Url::parse(api_url).map_err(AuthError::provider)?;
    let user_url = api.join("user").map_err(AuthError::provider)?;
    let user: User = json(
        provider
            .network
            .send(
                request(
                    "GET",
                    user_url.as_str(),
                    Some(&token.access_token),
                    Vec::new(),
                )?,
                64 * 1024,
            )
            .await?,
    )?;
    if user.id == 0
        || user.login.is_empty()
        || user.login.chars().count() > 160
        || user.login.chars().any(char::is_control)
    {
        return Err(AuthError::Invalid);
    }
    let email = if notification_email {
        // Optional delivery-address failure does not turn a successful provider
        // authentication into an unverified address or a failed sign-in.
        github_email(provider, &api, &token.access_token)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let now = crate::auth::now_epoch()?;
    let expires_at = now
        .checked_add(crate::auth::SESSION_LIFETIME.as_secs())
        .ok_or(AuthError::Invalid)?;
    Ok(VerifiedIdentity {
        identity: Identity {
            issuer: issuer.clone(),
            subject: user.id.to_string(),
            name: user
                .name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(user.login),
        },
        groups: Vec::new(),
        expires_at,
        verified_at: now,
        auth_time: None,
        acr: None,
        amr: Vec::new(),
        verified_email: email,
        sid: None,
        observed: [0; 32],
        proof: [0; 32],
    })
}

async fn github_email(
    provider: &ResolvedProvider,
    api: &Url,
    token: &str,
) -> Result<Option<String>, AuthError> {
    let url = api.join("user/emails").map_err(AuthError::provider)?;
    let emails: Vec<Email> = json(
        provider
            .network
            .send(
                request("GET", url.as_str(), Some(token), Vec::new())?,
                64 * 1024,
            )
            .await?,
    )?;
    if emails.len() > 256 {
        return Err(AuthError::Invalid);
    }
    Ok(emails
        .into_iter()
        .find(|email| email.primary && email.verified)
        .map(|email| email.email))
}
