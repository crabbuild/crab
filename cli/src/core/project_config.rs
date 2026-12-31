//! `crab.toml` project configuration.
//!
//! [`ProjectConfig`] is the user-facing, repo-committed configuration file
//! that travels with the repository. It declares the remote URL, tracking
//! patterns, hydration behavior, mirror settings, and optional auth hints.
//!
//! This is distinct from `.crab/local.toml`, which stores durable
//! machine-specific choices and is never committed. Runtime state such as
//! staging, caches, journals, and locks lives elsewhere under `.crab/`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::config::{StorageProvider, WorkflowOverlay};
use crate::core::error::{CrabError, Result};
use crab_types::replication::ReplicationConfig;

// ---------------------------------------------------------------------------
// Section structs
// ---------------------------------------------------------------------------

/// Remote storage location (required).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteConfig {
    pub url: String,
}

/// File patterns to track with the crab filter driver.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackConfig {
    pub patterns: Vec<String>,
}

/// Hydration mode: lazy (pointer until accessed) or eager (materialize immediately).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HydrateMode {
    Lazy,
    Eager,
}

/// Hydration behavior on clone/checkout.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HydrateConfig {
    pub default: HydrateMode,
    pub auto_patterns: Option<Vec<String>>,
}

/// Mirror mode: keep a git remote (e.g. GitHub) in sync with a crab remote.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MirrorConfig {
    pub origin_remote: String,
    pub crab_remote: String,
}

/// Project-level auth hints. Named `ProjectAuthConfig` to avoid collision
/// with the existing `AuthConfig` in `core/config.rs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectAuthConfig {
    pub storage_provider: Option<StorageProvider>,
}

/// Named paths that Crab should hydrate together.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrefetchProfileConfig {
    pub paths: Vec<String>,
}

/// Shared prefetch profiles committed with the repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrefetchConfig {
    pub profiles: BTreeMap<String, PrefetchProfileConfig>,
}

// ---------------------------------------------------------------------------
// Top-level config
// ---------------------------------------------------------------------------

/// Top-level `crab.toml` project configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    #[serde(default = "default_config_version")]
    pub version: u32,
    pub remote: RemoteConfig,
    pub track: Option<TrackConfig>,
    pub hydrate: Option<HydrateConfig>,
    pub mirror: Option<MirrorConfig>,
    pub replication: Option<ReplicationConfig>,
    pub auth: Option<ProjectAuthConfig>,
    pub prefetch: Option<PrefetchConfig>,
    pub workflow: Option<WorkflowOverlay>,
}

// ---------------------------------------------------------------------------
// File name constant
// ---------------------------------------------------------------------------

/// The well-known config file name searched by [`ProjectConfig::load_for_repo`].
pub const CONFIG_FILE_NAME: &str = "crab.toml";

const CONFIG_VERSION: u32 = 1;

/// Header comment prepended when writing the config file.
const HEADER_COMMENT: &str = "# Crab project configuration\n\n";

const fn default_config_version() -> u32 {
    CONFIG_VERSION
}

// ---------------------------------------------------------------------------
// Implementation
// ---------------------------------------------------------------------------

impl ProjectConfig {
    /// Load and deserialize a `crab.toml` from the given path.
    pub fn load(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| CrabError::Configuration {
            key: path.display().to_string(),
            origin: format!("failed to read crab.toml: {e}"),
        })?;

        Self::parse(&content, &path.display().to_string())
    }

    /// Parse and validate a `crab.toml` document from an in-memory source.
    pub fn parse(content: &str, origin: &str) -> Result<Self> {
        let config: Self = toml::from_str(content).map_err(|e| CrabError::Configuration {
            key: CONFIG_FILE_NAME.to_owned(),
            origin: format!("failed to parse {origin}: {e}"),
        })?;
        if config.version != CONFIG_VERSION {
            return Err(CrabError::IncompatibleFormat {
                required: format!("crab.toml version {CONFIG_VERSION}"),
                found: config.version.to_string(),
            });
        }
        Ok(config)
    }

    /// Load the project configuration discovered from `start`.
    ///
    /// The retired `.crab.toml` filename is ignored.
    pub fn load_for_repo(start: &Path) -> Result<Option<Self>> {
        let mut current: &Path = start;
        loop {
            let candidate = current.join(CONFIG_FILE_NAME);
            if candidate.is_file() {
                return Self::load(&candidate).map(Some);
            }
            match current.parent() {
                Some(parent) => current = parent,
                None => return Ok(None),
            }
        }
    }

    /// Resolve the project URL including a direct clone's local storage location.
    pub fn remote_url(start: &Path) -> Result<String> {
        let config = Self::load_for_repo(start)?.ok_or_else(|| CrabError::Configuration {
            key: "remote.url".to_owned(),
            origin: format!("{CONFIG_FILE_NAME} was not found; run `crab configure <REMOTE>`"),
        })?;
        if config.remote.url.trim().is_empty() {
            return Err(CrabError::Configuration {
                key: "remote.url".to_owned(),
                origin: format!("{CONFIG_FILE_NAME} must declare a non-empty [remote].url"),
            });
        }
        super::config::project_remote(start, config.remote.url)
    }

    /// Serialize `config` to TOML and write it to `path` with a header comment.
    pub fn write(path: &Path, config: &ProjectConfig) -> Result<()> {
        let body = toml::to_string_pretty(config).map_err(|e| CrabError::Configuration {
            key: path.display().to_string(),
            origin: format!("failed to serialize crab.toml: {e}"),
        })?;

        let content = format!("{HEADER_COMMENT}{body}");

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| CrabError::Configuration {
                key: path.display().to_string(),
                origin: format!("failed to create parent directory: {e}"),
            })?;
        }

        std::fs::write(path, content).map_err(|e| CrabError::Configuration {
            key: path.display().to_string(),
            origin: format!("failed to write crab.toml: {e}"),
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "project_config_tests.rs"]
mod tests;
