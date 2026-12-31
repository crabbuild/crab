//! Authenticated requests share the selected account and transport with typed commands.
use std::{
    io::{self, Read, Write},
    path::PathBuf,
};

use clap::Args;
use reqwest::Method;

use super::{Client, Error, Result, authority, select, snapshot};

#[derive(Args)]
pub struct Api {
    /// HTTPS host, optionally including a port.
    #[arg(long, value_parser = authority)]
    hostname: Option<String>,
    /// Relative REST resource such as user or repos/OWNER/NAME, or graphql.
    endpoint: String,
    /// Request method. Defaults to GET for REST and POST for GraphQL.
    #[arg(short = 'X', long, value_parser = method)]
    method: Option<Method>,
    /// JSON body from a file or standard input (-).
    #[arg(long, value_name = "FILE")]
    input: Option<PathBuf>,
}

fn method(value: &str) -> std::result::Result<Method, &'static str> {
    match value {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        "PATCH" => Ok(Method::PATCH),
        "PUT" => Ok(Method::PUT),
        "DELETE" => Ok(Method::DELETE),
        _ => Err("expected GET, POST, PATCH, PUT or DELETE"),
    }
}

fn resource(endpoint: &str) -> Result<String> {
    if endpoint == "graphql" {
        return Ok("/api/graphql".into());
    }
    let path = endpoint.split_once('?').map_or(endpoint, |(path, _)| path);
    if path.starts_with("api/")
        || path == "api"
        || endpoint.contains(['#', '\\'])
        || !endpoint.bytes().all(|b| b.is_ascii_graphic())
        || !path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
        })
    {
        return Err(Error::Input("Expected a relative REST resource or graphql"));
    }
    Ok(format!("/api/v3/{endpoint}"))
}

fn read_body(mut reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::Input("Request body exceeds the API size limit"));
    }
    serde_json::from_slice::<serde::de::IgnoredAny>(&bytes)
        .map_err(|_| Error::Input("Expected a JSON request body"))?;
    Ok(bytes)
}

impl Api {
    pub(super) async fn run(self) -> Result<()> {
        let path = resource(&self.endpoint)?;
        let graphql = self.endpoint == "graphql";
        let method = self
            .method
            .unwrap_or(if graphql { Method::POST } else { Method::GET });
        if graphql && (method != Method::POST || self.input.is_none()) {
            return Err(Error::Input(
                "GraphQL requires POST and --input FILE or --input -",
            ));
        }
        if method == Method::GET && self.input.is_some() {
            return Err(Error::Input(
                "Specify a write method with --method when sending a REST body",
            ));
        }
        let accounts = snapshot()?;
        let (host, login) = select(&accounts, self.hostname.as_deref())?;
        let client = Client::new(host, &login.token)?;
        let body = self
            .input
            .map(|file| {
                let limit = if graphql {
                    512 * 1024
                } else {
                    32 * 1024 * 1024
                };
                tokio::task::block_in_place(|| {
                    if file.as_os_str() == "-" {
                        read_body(io::stdin().lock(), limit)
                    } else {
                        read_body(std::fs::File::open(file)?, limit)
                    }
                })
            })
            .transpose()?;
        if method != Method::GET {
            client.verify(login).await?;
            if snapshot()?.get(host).map(|current| current.generation) != Some(login.generation) {
                return Err(Error::Access("Server login changed during request"));
            }
        }
        let bytes = client.api(method, &path, body).await?;
        if graphql {
            let response: serde_json::Value = serde_json::from_slice(&bytes)?;
            if response
                .get("errors")
                .is_some_and(|e| e.as_array().is_none_or(|a| !a.is_empty()))
                || !response["data"].is_object()
            {
                return Err(Error::Invalid(
                    "GraphQL request failed or returned incomplete data",
                ));
            }
        }
        io::stdout().lock().write_all(&bytes)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_stays_on_the_selected_host_and_api_routes() {
        for endpoint in [
            "",
            "https://example.test",
            "//example.test",
            "/user",
            "api/session",
            "api/v3/user",
            "user#fragment",
            "repos/../user",
            "repos/%2e%2e/user",
            "user%2f..",
            "user\\..",
            "user\n",
            "repos//user",
        ] {
            assert!(resource(endpoint).is_err(), "{endpoint}");
        }
        assert_eq!(resource("graphql").unwrap(), "/api/graphql");
        assert_eq!(
            resource("repos/a/b?after=a%2Fb").unwrap(),
            "/api/v3/repos/a/b?after=a%2Fb"
        );
    }

    #[test]
    fn json_input_obeys_the_byte_limit() {
        assert!(read_body(&b"{}"[..], 2).is_ok());
        assert!(read_body(&b"{} "[..], 2).is_err());
        assert!(read_body(&b"{"[..], 2).is_err());
    }
}
