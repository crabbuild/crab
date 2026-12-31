use super::{Error, Result, ServerLogin};
use crab_cli_hosted_target::component;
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

// Retain any possible start of a reflected credential across HTTP frames.
// Once a prefix goes to stdout the CLI can no longer retract it.
fn safe_prefix(bytes: &[u8], token: &[u8]) -> Result<usize> {
    if token.is_empty() {
        return Ok(bytes.len());
    }
    if bytes.windows(token.len()).any(|part| part == token) {
        return Err(Error::Invalid("Server reflected the supplied credential"));
    }
    Ok(bytes.len().saturating_sub(token.len() - 1))
}

// A 202 carries indexing metadata, even on the binary blob endpoint.
// Respect the server's delay without resetting the original read deadline.
async fn read_when_ready(
    request: reqwest::RequestBuilder,
    indexing: bool,
) -> Result<reqwest::Response> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut attempt = 0;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let response = request
            .try_clone()
            .ok_or(Error::Invalid("Expected a bodyless read"))?
            .timeout(remaining)
            .send()
            .await?;
        // Retry one gateway failure before accepting any bytes. Only
        // bodyless typed reads enter here, never Git or API mutations.
        let gateway = response.status() == StatusCode::BAD_GATEWAY && attempt == 0;
        if !gateway && (!indexing || response.status() != StatusCode::ACCEPTED) {
            return Ok(response);
        }
        let delay = match response.headers().get(reqwest::header::RETRY_AFTER) {
            Some(value) => value
                .to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .map(Duration::from_secs),
            None if gateway => Some(Duration::from_millis(250)),
            None => None,
        };
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Some(delay) = delay.filter(|d| *d < remaining && attempt < 2) {
            tokio::time::sleep(delay).await;
            if tokio::time::Instant::now() < deadline {
                attempt += 1;
                continue;
            }
        }
        if gateway {
            return Ok(response);
        }
        break;
    }
    Err(Error::Rejected(
        202,
        "Repository indexing is pending. Retry this read later.",
    ))
}

impl<'a> Client<'a> {
    pub fn new(host: &'a str, token: &'a str) -> Result<Self> {
        let http = http_client()?;
        Ok(Self { host, token, http })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        expected: Option<StatusCode>,
        accept: Option<&str>,
    ) -> Result<(reqwest::Response, Vec<String>)> {
        let read = method == Method::GET && body.is_none() && expected == Some(StatusCode::OK);
        let discovery = read
            && (path.contains("/browse/")
                || path.starts_with("/api/v3/crab/search/")
                || path.starts_with("/api/v3/crab/status?"));
        let mut request = self.authorized(method, path);
        if let Some(media) = accept {
            request = request.header(reqwest::header::ACCEPT, media);
        }
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let response = if read {
            read_when_ready(request, discovery).await?
        } else {
            request.send().await?
        };
        self.checked(response, expected, accept, discovery)
    }

    fn authorized(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("https://{}{path}", self.host))
            .bearer_auth(self.token)
    }

    fn checked(
        &self,
        response: reqwest::Response,
        expected: Option<StatusCode>,
        accept: Option<&str>,
        discovery: bool,
    ) -> Result<(reqwest::Response, Vec<String>)> {
        let status = response.status();
        match status {
            StatusCode::CONFLICT if discovery => {
                return Err(Error::Rejected(
                    409,
                    "The page changed. Restart the query without --cursor.",
                ));
            }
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
            return Err(Error::Invalid("Unexpected response content type"));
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
        if !self.token.is_empty() && scopes.iter().any(|scope| scope.contains(self.token)) {
            return Err(Error::Invalid("Server reflected the supplied credential"));
        }
        Ok((response, scopes))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        expected: Option<StatusCode>,
        accept: Option<&str>,
    ) -> Result<(Vec<u8>, Vec<String>)> {
        let (response, scopes) = self.request(method, path, body, expected, accept).await?;
        Ok((self.metadata(response).await?, scopes))
    }

    async fn metadata(&self, mut response: reqwest::Response) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if data.len() + chunk.len() > MAX_BODY {
                return Err(Error::Invalid("Crab Server response exceeds 32 MiB"));
            }
            data.extend_from_slice(&chunk);
        }
        // Do not pass a reflected bearer credential to raw API output or identity fields.
        safe_prefix(&data, self.token.as_bytes())?;
        Ok(data)
    }

    pub async fn upload(
        &self,
        path: &str,
        file: tokio::fs::File,
        size: u64,
        media: &str,
    ) -> Result<Value> {
        let stream = tokio_util::io::ReaderStream::new(file);
        let response = self
            .authorized(Method::POST, path)
            .timeout(Duration::from_secs(300))
            .header(reqwest::header::CONTENT_LENGTH, size)
            .header(reqwest::header::CONTENT_TYPE, media)
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await?;
        // The native upload returns 201 on attachment, 200 for an exact replay.
        let status = if response.status() == StatusCode::OK {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        let (response, _) = self.checked(response, Some(status), None, false)?;
        Ok(serde_json::from_slice(&self.metadata(response).await?)?)
    }

    pub async fn download(&self, path: &str) -> Result<reqwest::Response> {
        let response = self
            .authorized(Method::GET, path)
            .timeout(Duration::from_secs(300))
            .send()
            .await?;
        Ok(self.checked(response, Some(StatusCode::OK), None, false)?.0)
    }

    pub fn verified_prefix(&self, bytes: &[u8]) -> Result<usize> {
        safe_prefix(bytes, self.token.as_bytes())
    }

    pub async fn stored_content(&self, path: &str) -> Result<()> {
        let media = "application/octet-stream";
        let response = self
            .authorized(Method::GET, path)
            .header(reqwest::header::ACCEPT, media)
            .timeout(Duration::from_mins(30))
            .send()
            .await?;
        let (response, _) = self.checked(response, Some(StatusCode::OK), Some(media), false)?;
        let size = response
            .content_length()
            .ok_or(Error::Invalid("Missing stored file size"))?;
        self.write_blob(response, size).await
    }

    pub async fn blob(&self, path: &str) -> Result<()> {
        let (response, _) = self
            .request(
                Method::GET,
                path,
                None,
                Some(StatusCode::OK),
                Some("application/octet-stream"),
            )
            .await?;
        self.write_blob(response, 256 * 1024 * 1024).await
    }

    async fn write_blob(&self, mut response: reqwest::Response, mut remaining: u64) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let mut output = tokio::io::stdout();
        let mut pending = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or(Error::Invalid("File exceeds download limit"))?;
            pending.extend_from_slice(&chunk);
            let ready = self.verified_prefix(&pending)?;
            output.write_all(&pending[..ready]).await?;
            pending.drain(..ready);
        }
        output.write_all(&pending).await?;
        output.flush().await?;
        Ok(())
    }

    pub async fn change(
        &self,
        method: Method,
        path: &str,
        body: &Value,
        expected: StatusCode,
    ) -> Result<Value> {
        let body = serde_json::to_vec(body)?;
        let (bytes, _) = self
            .send(method, path, Some(body), Some(expected), None)
            .await?;
        if expected == StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&bytes)?)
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
        Ok(self.graphql_page(query, variables).await?.0)
    }

    pub async fn graphql_page(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<(Value, Vec<String>)> {
        let body = serde_json::to_vec(&serde_json::json!({"query":query,"variables":variables}))?;
        if body.len() > 512 * 1024 {
            return Err(Error::Input("GraphQL request exceeds 512 KiB"));
        }
        let (data, scopes) = self
            .send(
                Method::POST,
                "/api/graphql",
                Some(body),
                Some(StatusCode::OK),
                None,
            )
            .await?;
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
        Ok((response["data"].take(), scopes))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_bound_gateway_retries_and_never_stream_indexing_responses() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/blob", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for status in [
                "502 Bad Gateway",
                "200 OK",
                "502 Bad Gateway",
                "502 Bad Gateway",
                "202 Accepted",
                "200 OK",
                "202 Accepted",
                "202 Accepted",
                "202 Accepted",
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut stream).lines();
                while !lines.next_line().await.unwrap().unwrap().is_empty() {}
                let reply = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nRetry-After: 0\r\nContent-Length: {}\r\n\r\n{status}",
                    status.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for expected in [StatusCode::OK, StatusCode::BAD_GATEWAY] {
            let response = read_when_ready(client.get(&url), false).await.unwrap();
            assert_eq!(response.status(), expected);
        }
        let response = read_when_ready(client.get(&url), true).await.unwrap();
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"200 OK");
        assert!(matches!(
            read_when_ready(client.get(&url), true).await,
            Err(Error::Rejected(202, _))
        ));
        server.await.unwrap();
    }

    #[test]
    fn streamed_output_keeps_a_split_credential_private() {
        let mut first = b"bytes\0sec".to_vec();
        let ready = safe_prefix(&first, b"secret").unwrap();
        assert!(ready <= b"bytes\0".len());
        first.drain(..ready);
        first.extend_from_slice(b"ret");
        assert!(safe_prefix(&first, b"secret").is_err());
    }
}
