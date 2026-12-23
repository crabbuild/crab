use std::{
    fs::File,
    io::{self, BufReader},
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use axum::extract::connect_info::Connected;
use ed25519_dalek::{SigningKey, pkcs8::DecodePrivateKey};
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    server::WebPkiClientVerifier,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use x509_cert::{Certificate, der::Decode, spki::ObjectIdentifier};

use crate::{CellsConfig, Error, Result};

const ED25519_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Loaded private peer identity and its verified mTLS server configuration.
pub(crate) struct LoadedPeerTls {
    config: Arc<ServerConfig>,
    client: PeerTlsClient,
    #[cfg(test)]
    signing_key: SigningKey,
}

impl LoadedPeerTls {
    /// Loads a CA-trusted Ed25519 identity without exposing key bytes.
    pub(crate) fn load(cells: &CellsConfig) -> Result<Self> {
        install_crypto_provider();
        let certificates = load_certificates(&cells.peer_certificate)?;
        let private_key = load_private_key(&cells.peer_private_key)?;
        let signing_key =
            SigningKey::from_pkcs8_der(private_key.secret_der()).map_err(|source| {
                Error::PeerTls {
                    context: "peer private key is not Ed25519 PKCS#8",
                    source: Box::new(source),
                }
            })?;
        let leaf_key = certificate_public_key(&certificates[0])?;
        if signing_key.verifying_key().to_bytes() != leaf_key {
            return Err(Error::Config(
                "Cell peer certificate and private key do not match",
            ));
        }

        let authorities = load_certificates(&cells.peer_ca)?;
        let roots = Arc::new(root_store(&authorities)?);
        let server_name = configured_server_name(cells)?;
        verify_own_certificate(&certificates, Arc::clone(&roots), server_name.clone())?;
        let client_verifier = WebPkiClientVerifier::builder(Arc::clone(&roots))
            .build()
            .map_err(|source| Error::PeerTls {
                context: "Cell peer CA cannot verify clients",
                source: Box::new(source),
            })?;
        let mut config = ServerConfig::builder()
            .with_client_cert_verifier(client_verifier)
            .with_single_cert(certificates.clone(), private_key.clone_key())
            .map_err(|source| Error::PeerTls {
                context: "Cell peer certificate or private key is invalid",
                source: Box::new(source),
            })?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];

        let client = PeerTlsClient::new(certificates, private_key, roots, server_name)?;
        Ok(Self {
            config: Arc::new(config),
            client,
            #[cfg(test)]
            signing_key,
        })
    }

    pub(crate) fn listener(&self, listener: tokio::net::TcpListener) -> PeerTlsListener {
        PeerTlsListener {
            listener,
            acceptor: TlsAcceptor::from(Arc::clone(&self.config)),
        }
    }

    #[cfg(test)]
    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }

    pub(crate) fn client_identity(&self) -> PeerTlsClient {
        self.client.clone()
    }
}

/// Fleet-authenticated TLS connector with CA and server-name verification.
#[derive(Clone)]
pub(crate) struct PeerTlsClient {
    config: Arc<ClientConfig>,
    server_name: ServerName<'static>,
}

impl PeerTlsClient {
    fn new(
        certificates: Vec<CertificateDer<'static>>,
        private_key: PrivateKeyDer<'static>,
        roots: Arc<RootCertStore>,
        server_name: ServerName<'static>,
    ) -> Result<Self> {
        let verifier = WebPkiServerVerifier::builder(roots)
            .build()
            .map_err(|source| Error::PeerTls {
                context: "Cell peer CA cannot verify servers",
                source: Box::new(source),
            })?;
        let verifier = Arc::new(FleetServerVerifier {
            verifier,
            server_name: server_name.clone(),
        });
        let mut config = ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(certificates, private_key)
            .map_err(|source| Error::PeerTls {
                context: "Cell peer client identity is invalid",
                source: Box::new(source),
            })?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            config: Arc::new(config),
            server_name,
        })
    }

    pub(crate) async fn connect(
        &self,
        host: &str,
        port: u16,
    ) -> io::Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
        let mut stream = tokio::net::TcpStream::connect((host, port)).await?;
        super::send_promptly(&mut stream);
        tokio_rustls::TlsConnector::from(Arc::clone(&self.config))
            .connect(self.server_name.clone(), stream)
            .await
    }

    #[cfg(test)]
    pub(crate) fn client(&self) -> Result<reqwest::Client> {
        reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .use_preconfigured_tls((*self.config).clone())
            .build()
            .map_err(|source| Error::PeerTls {
                context: "Cell peer HTTP client initialization failed",
                source: Box::new(source),
            })
    }
}

#[derive(Debug)]
struct FleetServerVerifier {
    verifier: Arc<WebPkiServerVerifier>,
    server_name: ServerName<'static>,
}

impl ServerCertVerifier for FleetServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let verified = self.verifier.verify_server_cert(
            end_entity,
            intermediates,
            &self.server_name,
            ocsp_response,
            now,
        )?;
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier
            .verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier
            .verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.verifier.supported_verify_schemes()
    }
}

/// Identity extracted only after rustls validates the complete client chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeerTlsIdentity {
    certificate: [u8; 32],
    public_key: [u8; 32],
}

impl PeerTlsIdentity {
    #[cfg(test)]
    pub(crate) const fn test_identity() -> Self {
        Self {
            certificate: [1; 32],
            public_key: [2; 32],
        }
    }

    pub(crate) const fn certificate(&self) -> [u8; 32] {
        self.certificate
    }

    #[cfg(test)]
    pub(crate) const fn public_key(&self) -> [u8; 32] {
        self.public_key
    }
}

pub(crate) struct PeerTlsListener {
    listener: tokio::net::TcpListener,
    acceptor: TlsAcceptor,
}

impl axum::serve::Listener for PeerTlsListener {
    type Io = PeerTlsStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (mut stream, address) = match self.listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(error = %error, "private listener accept failed");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            super::send_promptly(&mut stream);
            let stream =
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, self.acceptor.accept(stream)).await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(error)) => {
                        tracing::debug!(error = %error, "private mTLS handshake rejected");
                        continue;
                    }
                    Err(_) => {
                        tracing::debug!("private mTLS handshake timed out");
                        continue;
                    }
                };
            let identity = match tls_identity(stream.get_ref().1.peer_certificates()) {
                Ok(identity) => identity,
                Err(error) => {
                    tracing::warn!(error = %error, "verified private peer identity is invalid");
                    continue;
                }
            };
            return (PeerTlsStream { stream, identity }, address);
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

pub(crate) struct PeerTlsStream {
    stream: TlsStream<tokio::net::TcpStream>,
    identity: PeerTlsIdentity,
}

impl AsyncRead for PeerTlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for PeerTlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, buffer)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

impl Connected<axum::serve::IncomingStream<'_, PeerTlsListener>> for PeerTlsIdentity {
    fn connect_info(stream: axum::serve::IncomingStream<'_, PeerTlsListener>) -> Self {
        stream.io().identity.clone()
    }
}

fn load_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let file = File::open(path)?;
    let certificates = rustls_pemfile::certs(&mut BufReader::new(file))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if certificates.is_empty() {
        return Err(Error::Config("Cell peer PEM contains no certificates"));
    }
    Ok(certificates)
}

fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    rustls_pemfile::private_key(&mut BufReader::new(File::open(path)?))?
        .ok_or(Error::Config("Cell peer PEM contains no private key"))
}

fn root_store(authorities: &[CertificateDer<'static>]) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for authority in authorities {
        roots
            .add(authority.clone())
            .map_err(|source| Error::PeerTls {
                context: "Cell peer CA certificate is invalid",
                source: Box::new(source),
            })?;
    }
    Ok(roots)
}

fn verify_own_certificate(
    certificates: &[CertificateDer<'static>],
    roots: Arc<RootCertStore>,
    server_name: ServerName<'static>,
) -> Result<()> {
    let leaf = &certificates[0];
    let intermediates = &certificates[1..];
    let client = WebPkiClientVerifier::builder(Arc::clone(&roots))
        .build()
        .map_err(|source| Error::PeerTls {
            context: "Cell peer CA cannot verify clients",
            source: Box::new(source),
        })?;
    client
        .verify_client_cert(leaf, intermediates, UnixTime::now())
        .map_err(|source| Error::PeerTls {
            context: "Cell peer certificate is not valid for client authentication",
            source: Box::new(source),
        })?;

    WebPkiServerVerifier::builder(roots)
        .build()
        .map_err(|source| Error::PeerTls {
            context: "Cell peer CA cannot verify servers",
            source: Box::new(source),
        })?
        .verify_server_cert(leaf, intermediates, &server_name, &[], UnixTime::now())
        .map_err(|source| Error::PeerTls {
            context: "Cell peer certificate is not valid for its advertised endpoint",
            source: Box::new(source),
        })?;
    Ok(())
}

fn configured_server_name(cells: &CellsConfig) -> Result<ServerName<'static>> {
    let name = cells
        .peer_tls_server_name
        .as_deref()
        .or_else(|| cells.peer_advertise.host_str())
        .ok_or(Error::Config("cells.peer_advertise has no host"))?;
    ServerName::try_from(name.to_owned()).map_err(|source| Error::PeerTls {
        context: "Cell peer TLS server name is invalid",
        source: Box::new(source),
    })
}

fn tls_identity(certificates: Option<&[CertificateDer<'static>]>) -> Result<PeerTlsIdentity> {
    let leaf = certificates
        .and_then(|certificates| certificates.first())
        .ok_or(Error::Config("verified Cell peer certificate is missing"))?;
    Ok(PeerTlsIdentity {
        certificate: sha256_digest(leaf.as_ref()),
        public_key: certificate_public_key(leaf)?,
    })
}

fn certificate_public_key(certificate: &CertificateDer<'_>) -> Result<[u8; 32]> {
    let certificate =
        Certificate::from_der(certificate.as_ref()).map_err(|source| Error::PeerTls {
            context: "Cell peer certificate is malformed",
            source: Box::new(source),
        })?;
    let key = &certificate.tbs_certificate.subject_public_key_info;
    if key.algorithm.oid != ED25519_OID || key.algorithm.parameters.is_some() {
        return Err(Error::Config("Cell peer certificate must use Ed25519"));
    }
    key.subject_public_key
        .as_bytes()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(Error::Config(
            "Cell peer certificate has an invalid Ed25519 public key",
        ))
}

fn sha256_digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn install_crypto_provider() {
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

#[cfg(all(test, unix))]
#[path = "tls_tests.rs"]
mod tests;
