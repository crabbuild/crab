//! Cache server configuration types and TOML parsing.
//!
//! Parses a TOML config file with sections `[server]`, `[tls]`, `[auth]`,
//! `[origin]`, `[cache]`, `[dedup]`, `[eviction]`, and `[logging]`.
//! Secrets can be overridden via environment variables.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::error::CacheServiceError;

/// Top-level server configuration.
#[derive(Debug)]
pub struct CacheServerConfig {
    /// Listen address (e.g., "0.0.0.0:8443").
    pub listen_addr: SocketAddr,
    /// TLS configuration (None = plaintext, for reverse-proxy setups).
    pub tls: Option<TlsConfig>,
    /// Authentication mechanism.
    pub auth: AuthConfig,
    /// Origin object store URL (e.g., "s3://bucket").
    pub origin_url: String,
    /// Local cache root directory.
    pub cache_root: PathBuf,
    /// Maximum cache size in bytes (default 1 TiB).
    pub max_cache_bytes: u64,
    /// Dedup namespace scope.
    pub dedup_scope: DedupScope,
    /// Graceful shutdown drain timeout.
    pub drain_timeout: Duration,
    /// Mutable path handling mode: strict or transparent.
    pub mutable_path_mode: MutablePathMode,
    /// High-water mark ratio for triggering eviction (default 0.95).
    pub high_water_ratio: f64,
    /// Low-water mark ratio for eviction target (default 0.90).
    pub low_water_ratio: f64,
    /// Optional authorization policy YAML file.
    pub policy_path: Option<PathBuf>,
}

/// TLS certificate and key paths.
#[derive(Clone, Debug)]
pub struct TlsConfig {
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    /// When Some, enable mTLS with this CA bundle.
    pub client_ca_path: Option<PathBuf>,
}

/// Authentication mechanism for the cache service.
#[derive(Clone, Debug)]
pub enum AuthConfig {
    /// mTLS: client identity from certificate CN/SAN.
    Mtls,
    /// Bearer token (JWT or opaque, validated by a configurable verifier).
    Bearer { jwks_url: Option<String> },
    /// Pre-shared key (header-based).
    Psk { key_hash: [u8; 32] },
}

/// Scope for the cross-repo dedup index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DedupScope {
    /// All repos under a single bucket prefix.
    BucketPrefix(String),
    /// Explicit list of repo prefixes.
    Repos(Vec<String>),
    /// All repos served by this cache instance.
    All,
}

/// How the cache service handles requests for mutable paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MutablePathMode {
    /// Reject mutable-path requests with HTTP 400.
    #[default]
    Strict,
    /// Proxy mutable-path requests to origin without caching.
    Transparent,
}

const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:8443";
const DEFAULT_MAX_CACHE_BYTES: u64 = 1_099_511_627_776; // 1 TiB
const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 30;
const DEFAULT_HIGH_WATER_RATIO: f64 = 0.95;
const DEFAULT_LOW_WATER_RATIO: f64 = 0.90;

const ENV_ORIGIN_URL: &str = "CRAB_CACHE_ORIGIN_URL";
const ENV_TLS_CERT: &str = "CRAB_CACHE_TLS_CERT";
const ENV_TLS_KEY: &str = "CRAB_CACHE_TLS_KEY";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    server: Option<RawServer>,
    tls: Option<RawTls>,
    auth: Option<RawAuth>,
    origin: Option<RawOrigin>,
    cache: Option<RawCache>,
    dedup: Option<RawDedup>,
    eviction: Option<RawEviction>,
    #[expect(
        dead_code,
        reason = "accepted for forward-compat; consumed by tracing init"
    )]
    logging: Option<RawLogging>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServer {
    listen_addr: Option<String>,
    drain_timeout_secs: Option<u64>,
    mutable_path_mode: Option<String>,
    policy_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTls {
    cert_path: Option<String>,
    key_path: Option<String>,
    client_ca_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAuth {
    mechanism: String,
    jwks_url: Option<String>,
    psk_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOrigin {
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCache {
    root: Option<String>,
    max_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDedup {
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEviction {
    high_water_ratio: Option<f64>,
    low_water_ratio: Option<f64>,
}

/// Logging section parsed but not consumed by `CacheServerConfig` directly.
/// Tracing initialization reads these values separately.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLogging {
    #[expect(dead_code, reason = "consumed by tracing init, not CacheServerConfig")]
    format: Option<String>,
    #[expect(dead_code, reason = "consumed by tracing init, not CacheServerConfig")]
    level: Option<String>,
}

impl CacheServerConfig {
    /// Parse a cache server config from a TOML file, applying env var overrides.
    pub fn from_file(path: &Path) -> Result<Self, CacheServiceError> {
        let contents = std::fs::read_to_string(path).map_err(|e| {
            CacheServiceError::ConfigError(format!(
                "failed to read config file {}: {e}",
                path.display()
            ))
        })?;
        Self::from_toml_str(&contents)
    }

    /// Parse from a TOML string, applying env var overrides.
    pub fn from_toml_str(toml_str: &str) -> Result<Self, CacheServiceError> {
        let raw: RawConfig = toml::from_str(toml_str)
            .map_err(|e| CacheServiceError::ConfigError(format!("invalid TOML: {e}")))?;
        Self::from_raw(raw)
    }

    fn from_raw(raw: RawConfig) -> Result<Self, CacheServiceError> {
        let server = raw.server.unwrap_or(RawServer {
            listen_addr: None,
            drain_timeout_secs: None,
            mutable_path_mode: None,
            policy_path: None,
        });

        let listen_addr = server
            .listen_addr
            .as_deref()
            .unwrap_or(DEFAULT_LISTEN_ADDR)
            .parse::<SocketAddr>()
            .map_err(|e| CacheServiceError::ConfigError(format!("invalid listen_addr: {e}")))?;

        let drain_timeout = Duration::from_secs(
            server
                .drain_timeout_secs
                .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS),
        );

        let mutable_path_mode = match server.mutable_path_mode.as_deref() {
            Some("strict") | None => MutablePathMode::Strict,
            Some("transparent") => MutablePathMode::Transparent,
            Some(other) => {
                return Err(CacheServiceError::ConfigError(format!(
                    "invalid mutable_path_mode: {other:?}, expected \"strict\" or \"transparent\""
                )));
            }
        };

        let policy_path = server.policy_path.map(PathBuf::from);

        // TLS env vars override file values.
        let tls = Self::parse_tls(raw.tls)?;

        // Auth
        let auth = Self::parse_auth(raw.auth)?;

        // Origin URL env var overrides file value.
        let origin_url = std::env::var(ENV_ORIGIN_URL)
            .ok()
            .or_else(|| raw.origin.and_then(|o| o.url))
            .ok_or_else(|| {
                CacheServiceError::ConfigError(
                    "origin.url is required (set in config or CRAB_CACHE_ORIGIN_URL env var)"
                        .to_string(),
                )
            })?;

        // Cache
        let cache_section = raw.cache.unwrap_or(RawCache {
            root: None,
            max_bytes: None,
        });
        let cache_root = PathBuf::from(
            cache_section
                .root
                .unwrap_or_else(|| "/data/crab-cache".to_string()),
        );
        let max_cache_bytes = cache_section.max_bytes.unwrap_or(DEFAULT_MAX_CACHE_BYTES);

        // Dedup scope
        let dedup_scope = Self::parse_dedup_scope(raw.dedup)?;

        // Eviction
        let eviction = raw.eviction.unwrap_or(RawEviction {
            high_water_ratio: None,
            low_water_ratio: None,
        });
        let high_water_ratio = eviction
            .high_water_ratio
            .unwrap_or(DEFAULT_HIGH_WATER_RATIO);
        let low_water_ratio = eviction.low_water_ratio.unwrap_or(DEFAULT_LOW_WATER_RATIO);

        if !(0.0..=1.0).contains(&high_water_ratio) {
            return Err(CacheServiceError::ConfigError(format!(
                "high_water_ratio must be between 0.0 and 1.0, got {high_water_ratio}"
            )));
        }
        if !(0.0..=1.0).contains(&low_water_ratio) {
            return Err(CacheServiceError::ConfigError(format!(
                "low_water_ratio must be between 0.0 and 1.0, got {low_water_ratio}"
            )));
        }
        if low_water_ratio >= high_water_ratio {
            return Err(CacheServiceError::ConfigError(format!(
                "low_water_ratio ({low_water_ratio}) must be less than high_water_ratio ({high_water_ratio})"
            )));
        }

        Ok(Self {
            listen_addr,
            tls,
            auth,
            origin_url,
            cache_root,
            max_cache_bytes,
            dedup_scope,
            drain_timeout,
            mutable_path_mode,
            high_water_ratio,
            low_water_ratio,
            policy_path,
        })
    }

    fn parse_tls(raw: Option<RawTls>) -> Result<Option<TlsConfig>, CacheServiceError> {
        let env_cert = std::env::var(ENV_TLS_CERT).ok();
        let env_key = std::env::var(ENV_TLS_KEY).ok();

        match (raw, &env_cert, &env_key) {
            // No TLS section and no env vars means plaintext.
            (None, None, None) => Ok(None),
            // Env vars alone can enable TLS (both must be present).
            (None, Some(cert), Some(key)) => Ok(Some(TlsConfig {
                cert_path: PathBuf::from(cert),
                key_path: PathBuf::from(key),
                client_ca_path: None,
            })),
            (None, Some(_), None) | (None, None, Some(_)) => Err(CacheServiceError::ConfigError(
                "both CRAB_CACHE_TLS_CERT and CRAB_CACHE_TLS_KEY must be set together".to_string(),
            )),
            // TLS section present; env vars override individual fields.
            (Some(tls), _, _) => {
                let cert_path = env_cert
                    .or(tls.cert_path)
                    .ok_or_else(|| {
                        CacheServiceError::ConfigError(
                            "tls.cert_path is required when [tls] section is present".to_string(),
                        )
                    })
                    .map(PathBuf::from)?;

                let key_path = env_key
                    .or(tls.key_path)
                    .ok_or_else(|| {
                        CacheServiceError::ConfigError(
                            "tls.key_path is required when [tls] section is present".to_string(),
                        )
                    })
                    .map(PathBuf::from)?;

                Ok(Some(TlsConfig {
                    cert_path,
                    key_path,
                    client_ca_path: tls.client_ca_path.map(PathBuf::from),
                }))
            }
        }
    }

    fn parse_auth(raw: Option<RawAuth>) -> Result<AuthConfig, CacheServiceError> {
        let raw = raw.ok_or_else(|| {
            CacheServiceError::ConfigError("[auth] section with mechanism is required".to_string())
        })?;

        match raw.mechanism.as_str() {
            "mtls" => Ok(AuthConfig::Mtls),
            "bearer" => Ok(AuthConfig::Bearer {
                jwks_url: raw.jwks_url,
            }),
            "psk" => {
                let hex_str = raw.psk_hash.ok_or_else(|| {
                    CacheServiceError::ConfigError(
                        "auth.psk_hash is required when mechanism is \"psk\"".to_string(),
                    )
                })?;
                let key_hash = parse_hex_32(&hex_str).map_err(|e| {
                    CacheServiceError::ConfigError(format!("invalid auth.psk_hash: {e}"))
                })?;
                Ok(AuthConfig::Psk { key_hash })
            }
            other => Err(CacheServiceError::ConfigError(format!(
                "unknown auth mechanism: {other:?}, expected \"mtls\", \"bearer\", or \"psk\""
            ))),
        }
    }

    fn parse_dedup_scope(raw: Option<RawDedup>) -> Result<DedupScope, CacheServiceError> {
        let scope_str = match raw.and_then(|d| d.scope) {
            Some(s) => s,
            None => return Ok(DedupScope::All),
        };

        if scope_str == "all" {
            return Ok(DedupScope::All);
        }
        if let Some(prefix) = scope_str.strip_prefix("bucket-prefix:") {
            if prefix.is_empty() {
                return Err(CacheServiceError::ConfigError(
                    "dedup scope bucket-prefix requires a non-empty prefix".to_string(),
                ));
            }
            return Ok(DedupScope::BucketPrefix(prefix.to_string()));
        }
        if let Some(repos_str) = scope_str.strip_prefix("repos:") {
            let repos: Vec<String> = repos_str
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if repos.is_empty() {
                return Err(CacheServiceError::ConfigError(
                    "dedup scope repos requires at least one repo".to_string(),
                ));
            }
            return Ok(DedupScope::Repos(repos));
        }

        Err(CacheServiceError::ConfigError(format!(
            "invalid dedup scope: {scope_str:?}, expected \"all\", \"bucket-prefix:<prefix>\", or \"repos:<repo1>,<repo2>\""
        )))
    }
}

/// Parse a 64-character hex string into a 32-byte array.
fn parse_hex_32(hex: &str) -> Result<[u8; 32], String> {
    if hex.len() != 64 {
        return Err(format!("expected 64 hex characters, got {}", hex.len()));
    }
    if !hex.is_ascii() {
        return Err("expected ASCII hex characters".to_owned());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|e| format!("invalid hex at position {}: {e}", i * 2))?;
    }
    Ok(out)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::panic, reason = "test assertions")]
#[path = "config_tests.rs"]
mod tests;
