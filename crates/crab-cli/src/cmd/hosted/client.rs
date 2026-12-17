use super::{Error, Result, ServerLogin, repo::component};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::Duration;

const MAX_BODY: usize = 32 * 1024 * 1024;

#[derive(Deserialize)]
pub(super) struct Viewer {
    pub login: String,
    pub node_id: String,
    #[serde(skip)]
    pub scopes: Vec<String>,
}

pub(super) struct Client<'a> {
    pub host: &'a str,
    token: &'a str,
    http: reqwest::Client,
}

pub(super) fn http_client() -> Result<reqwest::Client> {
    let http = reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("crab/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        // Creation and device redemption cannot be safely replayed.
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(30))
        .build()?;
    Ok(http)
}

impl<'a> Client<'a> {
    pub fn new(host: &'a str, token: &'a str) -> Result<Self> {
        let http = http_client()?;
        Ok(Self { host, token, http })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        expected: Option<StatusCode>,
        accept: Option<&str>,
    ) -> Result<(Vec<u8>, Vec<String>)> {
        let mut request = self
            .http
            .request(method, format!("https://{}{path}", self.host))
            .bearer_auth(self.token);
        if let Some(media) = accept {
            request = request.header(reqwest::header::ACCEPT, media);
        }
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let mut response = request.send().await?;
        let status = response.status();
        match status {
            StatusCode::UNAUTHORIZED => {
                return Err(Error::Access(
                    "Login rejected. Run crab auth login --hostname HOST.",
                ));
            }
            StatusCode::FORBIDDEN => {
                return Err(Error::Access(
                    "Access denied. Check token scopes and repository permissions.",
                ));
            }
            StatusCode::NOT_FOUND => {
                return Err(Error::Rejected(
                    404,
                    "Resource unavailable or inaccessible.",
                ));
            }
            StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => {
                return Err(Error::Rejected(
                    status.as_u16(),
                    "Check the requested changes, current resource state and policy.",
                ));
            }
            status if expected.map_or_else(|| status.is_success(), |code| status == code) => {}
            _ => return Err(Error::Rejected(status.as_u16(), "Request failed.")),
        }
        if let Some(media) = accept
            && response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .and_then(|v| v.split(';').next())
                != Some(media)
        {
            return Err(Error::Invalid("Expected a unified diff"));
        }
        // Local operator mode can answer /user without authenticating a token.
        let scopes: Vec<String> = response
            .headers()
            .get("x-oauth-scopes")
            .and_then(|h| h.to_str().ok())
            .ok_or(Error::Access(
                "Server did not authenticate a personal access token.",
            ))?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if data.len() + chunk.len() > MAX_BODY {
                return Err(Error::Invalid("Crab Server response exceeds 32 MiB"));
            }
            data.extend_from_slice(&chunk);
        }
        // Do not pass a reflected bearer credential to raw API output or identity fields.
        if !self.token.is_empty()
            && (data
                .windows(self.token.len())
                .any(|part| part == self.token.as_bytes())
                || scopes.iter().any(|scope| scope.contains(self.token)))
        {
            return Err(Error::Invalid("Server reflected the supplied credential"));
        }
        Ok((data, scopes))
    }

    pub async fn api(&self, method: Method, path: &str, body: Option<Vec<u8>>) -> Result<Vec<u8>> {
        Ok(self.send(method, path, body, None, None).await?.0)
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let (data, _) = self
            .send(Method::GET, path, None, Some(StatusCode::OK), None)
            .await?;
        Ok(serde_json::from_slice(&data)?)
    }

    pub async fn post<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        let expected = if path.ends_with("/repos") {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        let (data, _) = self
            .send(
                Method::POST,
                path,
                Some(serde_json::to_vec(body)?),
                Some(expected),
                None,
            )
            .await?;
        Ok(serde_json::from_slice(&data)?)
    }

    pub async fn diff(&self, path: &str) -> Result<Vec<u8>> {
        Ok(self
            .send(
                Method::GET,
                path,
                None,
                Some(StatusCode::OK),
                Some("application/vnd.github.v3.diff"),
            )
            .await?
            .0)
    }

    pub async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let body = serde_json::to_vec(&serde_json::json!({"query":query,"variables":variables}))?;
        if body.len() > 512 * 1024 {
            return Err(Error::Input("GraphQL request exceeds 512 KiB"));
        }
        let data = self
            .send(
                Method::POST,
                "/api/graphql",
                Some(body),
                Some(StatusCode::OK),
                None,
            )
            .await?
            .0;
        let mut response: Value = serde_json::from_slice(&data)?;
        if response
            .get("errors")
            .is_some_and(|e| e.as_array().is_none_or(|a| !a.is_empty()))
        {
            return Err(Error::Rejected(
                200,
                "GraphQL operation failed. Check access, current state and input before retrying.",
            ));
        }
        if !response["data"].is_object() {
            return Err(Error::Invalid("Missing GraphQL result"));
        }
        Ok(response["data"].take())
    }

    pub async fn viewer(&self) -> Result<Viewer> {
        let (bytes, scopes) = self
            .send(
                Method::GET,
                "/api/v3/user",
                None,
                Some(StatusCode::OK),
                None,
            )
            .await?;
        let mut viewer: Viewer = serde_json::from_slice(&bytes)?;
        if !component(&viewer.login) || viewer.node_id.is_empty() {
            return Err(Error::Invalid("Server returned an invalid account"));
        }
        viewer.scopes = scopes;
        Ok(viewer)
    }

    pub async fn verify(&self, login: &ServerLogin) -> Result<Viewer> {
        let viewer = self.viewer().await?;
        if viewer.node_id != login.node_id || viewer.login != login.login {
            return Err(Error::Access("Account changed. Sign in again."));
        }
        Ok(viewer)
    }
}
