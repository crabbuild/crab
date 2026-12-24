//! Carries the connections of a job to the endpoints that its approval names.
//! A sandbox has no network. A proxy inside it passes each request on over the
//! streams of a container exec, and only this host opens connections.
use super::{Error, Result, watchdog::inspect};
use crate::server::webhooks::is_global_ip;
use bytes::Bytes;
use http_body_util::Empty;
use hyper::{
    Method, Request, Response, StatusCode, body::Incoming, http::uri::Authority,
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io::{Cursor, ErrorKind},
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_util::{codec::LengthDelimitedCodec, io::StreamReader, task::AbortOnDropHandle};

/// Where the runner finds the proxy of its sandbox.
pub(super) const PROXY: &str = "http://127.0.0.1:3128";
const PORT: &str = "3128";
// Package managers open 10 to 50 connections at a time.
const STREAMS: u32 = 64;
const WINDOW: u32 = 128 * 1024;
const DIAL: Duration = Duration::from_secs(10);
const START: Duration = Duration::from_secs(5);
const HELLO_BYTES: usize = 16 * 1024;
// A job decides how often it fails, so it must not fill the server log.
const WARNINGS: u32 = 16;
// Nothing in a job may depend on GitHub, even if an operator would allow it.
const GITHUB: [&str; 4] = [
    "github.com",
    "githubusercontent.com",
    "githubassets.com",
    "ghcr.io",
];

fn https() -> u16 {
    443
}

/// A server that the jobs of an approved workflow can reach over TLS.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Endpoint {
    host: String,
    #[serde(default = "https")]
    port: u16,
    /// Reaches a private server, which its public name could not.
    address: Option<IpAddr>,
}

impl Endpoint {
    pub(super) fn valid(&self) -> bool {
        let label = |l: &str| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        let within = |domain: &str| {
            let rest = self.host.strip_suffix(domain);
            rest.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        };
        let own = |ip: IpAddr| {
            let ip = ip.to_canonical();
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || matches!(ip, IpAddr::V4(ip) if ip.is_link_local())
        };
        self.host.len() <= 253
            && self.host.contains('.')
            && self.host.split('.').all(label)
            && self.host.parse::<IpAddr>().is_err()
            && self.port != 0
            && !GITHUB.iter().any(|domain| within(domain))
            // These lead to services of the host itself or of its cloud.
            && !self.address.is_some_and(own)
    }

    async fn dial(&self) -> std::io::Result<TcpStream> {
        let addresses: Vec<SocketAddr> = match self.address {
            Some(ip) => vec![(ip, self.port).into()],
            // The owner of a name must not lead a job into this network.
            None => tokio::net::lookup_host((self.host.as_str(), self.port))
                .await?
                .filter(|address| is_global_ip(address.ip()))
                .collect(),
        };
        TcpStream::connect(&addresses[..]).await
    }
}

/// Starts the proxy in a running container. The job loses its network when the
/// caller drops the handle.
pub(super) async fn relay(
    docker: &reqwest::Client,
    container: &str,
    endpoints: Arc<[Endpoint]>,
) -> Result<AbortOnDropHandle<()>> {
    let post = |path: String, body: Value| {
        docker
            .post(format!("http://localhost/{path}"))
            .header("Content-Type", "application/json")
            .body(body.to_string())
    };
    // Another user than that of the job, whose steps could stop it by accident.
    let command = json!({
        "AttachStdin":true, "AttachStdout":true, "User":"65533:65533",
        "Cmd":["/usr/bin/env", "-i", "/probe/runtime/bin/node", "-e",
            include_str!("network.cjs"), PORT, STREAMS.to_string()],
    });
    let exec = inspect(post(format!("containers/{container}/exec"), command)).await?;
    let id = exec["Id"].as_str().ok_or(Error::Unavailable)?;
    let started = post(format!("exec/{id}/start"), json!({"Detach":false}))
        .header("Connection", "Upgrade")
        .header("Upgrade", "tcp")
        .send()
        .await
        .map_err(Error::sdk)?;
    let stream = started.upgrade().await.map_err(Error::sdk)?;
    let (output, input) = tokio::io::split(stream);
    // Docker names the stream and length of each piece of output before it.
    let frames = LengthDelimitedCodec::builder()
        .length_field_offset(4)
        .length_field_length(4)
        .new_read(output);
    let mut output = StreamReader::new(frames);
    let mut ready = [0; 24];
    timeout(START, output.read_exact(&mut ready))
        .await
        .map_err(Error::sdk)?
        .map_err(Error::sdk)?;
    let job = tokio::io::join(Cursor::new(ready).chain(output), input);
    Ok(AbortOnDropHandle::new(tokio::spawn(serve(job, endpoints))))
}

async fn serve(
    job: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    endpoints: Arc<[Endpoint]>,
) {
    let relay = Arc::new(Relay {
        endpoints,
        warnings: AtomicU32::new(0),
    });
    let service = service_fn(move |request| {
        let relay = relay.clone();
        async move { Ok::<_, Infallible>(relay.connect(request).await) }
    });
    // Together, all stalled connections must not fill the window that they share.
    let served = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
        .max_concurrent_streams(STREAMS)
        .initial_stream_window_size(WINDOW)
        .initial_connection_window_size(STREAMS * WINDOW)
        .max_send_buf_size(WINDOW as usize)
        .serve_connection(TokioIo::new(job), service)
        .await;
    if let Err(error) = served {
        tracing::debug!(%error, "Actions network relay ended");
    }
}

struct Relay {
    endpoints: Arc<[Endpoint]>,
    warnings: AtomicU32,
}

impl Relay {
    async fn connect(self: Arc<Self>, request: Request<Incoming>) -> Response<Empty<Bytes>> {
        let target = request.uri().authority().cloned();
        let Some(target) = target.filter(|_| request.method() == Method::CONNECT) else {
            return refuse("Jobs can only use HTTPS.");
        };
        let endpoint = self.endpoints.iter().find(|endpoint| {
            endpoint.host.eq_ignore_ascii_case(target.host())
                && Some(endpoint.port) == target.port_u16()
        });
        let Some(endpoint) = endpoint.cloned() else {
            self.warn(&target, "it is not approved");
            return refuse(&format!(
                "The approval of this workflow does not allow {target}."
            ));
        };
        let server = match timeout(DIAL, endpoint.dial()).await {
            Ok(Ok(server)) => server,
            Ok(Err(error)) => {
                self.warn(&target, &error.to_string());
                return refuse(&format!("The server cannot reach {target}."));
            }
            Err(_) => {
                self.warn(&target, "it does not answer");
                return refuse(&format!("{target} does not answer."));
            }
        };
        tokio::spawn(async move {
            let Ok(job) = hyper::upgrade::on(request).await else {
                return;
            };
            match tunnel(TokioIo::new(job), server, &endpoint.host).await {
                Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                    self.warn(&target, "the job asked it for another server");
                }
                Err(error) => tracing::debug!(%target, %error, "Actions connection ended"),
                Ok(()) => {}
            }
        });
        Response::new(Empty::new())
    }

    fn warn(&self, target: &Authority, reason: &str) {
        if self.warnings.fetch_add(1, Ordering::Relaxed) < WARNINGS {
            tracing::warn!(%target, reason, "a job could not reach a server");
        }
    }
}

fn refuse(reason: &str) -> Response<Empty<Bytes>> {
    let mut response = Response::new(Empty::new());
    *response.status_mut() = StatusCode::FORBIDDEN;
    if let Ok(reason) = reason.parse() {
        response.headers_mut().insert("crab-reason", reason);
    }
    response
}

async fn tunnel(
    mut job: impl AsyncRead + AsyncWrite + Unpin,
    mut server: TcpStream,
    host: &str,
) -> std::io::Result<()> {
    let hello = timeout(DIAL, hello(&mut job, host)).await??;
    server.write_all(&hello).await?;
    tokio::io::copy_bidirectional(&mut job, &mut server).await?;
    Ok(())
}

// Large networks serve many names from one address, also those of GitHub. The
// first message of TLS says which of them the job wants.
async fn hello(job: &mut (impl AsyncRead + Unpin), host: &str) -> std::io::Result<Vec<u8>> {
    let mut acceptor = rustls::server::Acceptor::default();
    let mut bytes = Vec::with_capacity(HELLO_BYTES);
    loop {
        let start = bytes.len();
        if start == HELLO_BYTES || job.read_buf(&mut bytes).await? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let mut read = &bytes[start..];
        while !read.is_empty() {
            acceptor.read_tls(&mut read)?;
        }
        match acceptor.accept() {
            Ok(None) => {}
            Ok(Some(accepted)) => {
                let name = accepted.client_hello().server_name().map(str::to_owned);
                if name.is_some_and(|name| name.eq_ignore_ascii_case(host)) {
                    return Ok(bytes);
                }
                return Err(ErrorKind::PermissionDenied.into());
            }
            Err((error, _)) => return Err(std::io::Error::other(error)),
        }
    }
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
