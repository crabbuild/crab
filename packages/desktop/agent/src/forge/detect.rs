//! Forge provider detection from remote URL + manual override.
//!
//! On `open_local`, the agent reads `git config --get remote.origin.url`
//! and maps the hostname to a [`Provider`]. Self-hosted GitLab and Gitea
//! instances are probed via their version endpoints. A manual override
//! in workspace settings (`forge_provider` field in
//! `.crab/desktop/settings.json`) takes precedence over auto-detection.

use std::path::Path;

use reqwest::Client;
use serde::Deserialize;
use tracing::{debug, warn};

use super::Provider;

/// Result of provider detection. `None` means the forge could not be
/// identified (features disabled for this repo).
pub type DetectedProvider = Option<Provider>;

/// Full detection result including provider, owner, and repo name.
#[derive(Debug, Clone)]
pub struct DetectedForge {
    pub provider: Provider,
    pub owner: String,
    pub name: String,
}

/// Detect the forge provider for a repository at `work_dir`.
///
/// Resolution order:
/// 1. Manual override from workspace settings (`forge_provider` field).
/// 2. Auto-detection from the remote origin URL hostname.
/// 3. Probe self-hosted GitLab (`/api/v4/version`) and Gitea
///    (`/api/v1/version`) for unknown hosts.
///
/// Returns `None` when the provider cannot be determined.
pub async fn detect_provider(work_dir: &Path) -> DetectedProvider {
    // 1. Check manual override first.
    if let Some(provider) = read_manual_override(work_dir) {
        debug!(provider = ?provider, "forge provider from manual override");
        return Some(provider);
    }

    // 2. Read the remote origin URL.
    let remote_url =
        match read_remote_origin_url(work_dir, &crate::repository::ReadScope::default()).await {
            Some(url) => url,
            None => {
                debug!("no remote.origin.url found; forge features disabled");
                return None;
            }
        };

    // 3. Detect from URL patterns.
    detect_from_url(&remote_url).await
}

/// Detect the forge provider, owner, and repo name for a repository.
///
/// Like [`detect_provider`] but also extracts the owner/name from the
/// remote URL. Returns `None` when the provider cannot be determined.
/// Persists the result to `.crab/desktop/settings.json` so that
/// subsequent RPC calls (e.g. `forge_list_prs`) can read it back.
pub async fn detect_and_persist(
    work_dir: &Path,
    scope: &crate::repository::ReadScope,
) -> Option<DetectedForge> {
    let remote_url = read_remote_origin_url(work_dir, scope).await?;

    // Check manual override first.
    let provider = if let Some(p) = read_manual_override(work_dir) {
        p
    } else {
        detect_from_url(&remote_url).await?
    };

    // Extract owner/name from the URL.
    let (owner, name) = extract_owner_name(&remote_url)?;

    let result = DetectedForge {
        provider,
        owner: owner.clone(),
        name: name.clone(),
    };

    // Persist to settings so forge RPCs can read it back.
    scope.check().ok()?;
    persist_forge_settings(work_dir, &result);

    Some(result)
}

/// Detect the provider from a remote URL string.
///
/// Parses the URL (supporting both HTTPS and SSH formats) and matches
/// the hostname against known forge domains. For unknown hosts, probes
/// the GitLab and Gitea version endpoints.
pub async fn detect_from_url(remote_url: &str) -> DetectedProvider {
    let host = extract_host(remote_url)?;

    // Match well-known hosts.
    if let Some(provider) = match_known_host(&host) {
        debug!(host = %host, provider = ?provider, "matched known forge host");
        return Some(provider);
    }

    // A hosted Git remote does not need forge discovery just to open local files.
    if crate::shellout::signed_in(remote_url).await.ok()? {
        return None;
    }

    // Unknown host — probe for self-hosted instances.
    debug!(host = %host, "probing unknown host for self-hosted forge");
    probe_self_hosted(&host).await
}

/// Extract the hostname from a remote URL.
///
/// Handles common formats:
/// - `https://github.com/owner/repo.git`
/// - `git@github.com:owner/repo.git`
/// - `ssh://git@github.com/owner/repo.git`
/// - `github.com:owner/repo` (SCP-like without user)
fn extract_host(url: &str) -> Option<String> {
    // Windows drive and UNC prefixes name local Git sources. Treating a drive
    // as an SSH host makes repository open wait for unrelated network probes.
    if matches!(
        Path::new(url).components().next(),
        Some(std::path::Component::Prefix(_))
    ) {
        return None;
    }
    if url.contains("://") {
        let parsed = url::Url::parse(url).ok()?;
        if !matches!(parsed.scheme(), "https" | "http" | "ssh" | "git") {
            return None;
        }
        return parsed.host_str().map(str::to_lowercase);
    }

    // Handle SCP-like syntax: [user@]host:path
    if let Some((before_colon, path)) = url.split_once(':') {
        // Make sure it's not a scheme (no slashes before the colon).
        if !before_colon.contains('/') && !path.starts_with(':') {
            // Strip optional user@ prefix.
            let host_part = if let Some(at_pos) = before_colon.rfind('@') {
                &before_colon[at_pos + 1..]
            } else {
                before_colon
            };
            if !host_part.is_empty() {
                return Some(host_part.to_lowercase());
            }
        }
    }

    None
}

/// Match a hostname against well-known forge domains.
fn match_known_host(host: &str) -> Option<Provider> {
    // GitHub: github.com or *.github.com (e.g. ghe.company.com is NOT
    // matched here — that's GitHub Enterprise with a custom domain and
    // would need manual override or a probe).
    if host == "github.com" || host.ends_with(".github.com") {
        return Some(Provider::GitHub);
    }

    // GitLab: gitlab.com
    if host == "gitlab.com" {
        return Some(Provider::GitLab);
    }

    // Bitbucket: bitbucket.org
    if host == "bitbucket.org" {
        return Some(Provider::Bitbucket);
    }

    None
}

/// Extract the owner and repository name from a remote URL.
///
/// Handles common formats:
/// - `https://github.com/owner/repo.git` → ("owner", "repo")
/// - `git@github.com:owner/repo.git` → ("owner", "repo")
/// - `ssh://git@github.com/owner/repo.git` → ("owner", "repo")
/// - `github.com:owner/repo` → ("owner", "repo")
///
/// Strips `.git` suffix from the repo name if present.
fn extract_owner_name(url: &str) -> Option<(String, String)> {
    // Extract the path portion after the host.
    let path = if let Ok(parsed) = url::Url::parse(url) {
        // Standard URL: path starts with /
        parsed.path().trim_start_matches('/').to_owned()
    } else if let Some(colon_pos) = url.find(':') {
        // SCP-like: everything after the colon
        let before_colon = &url[..colon_pos];
        if !before_colon.contains('/') {
            url[colon_pos + 1..].to_owned()
        } else {
            return None;
        }
    } else {
        return None;
    };

    // Split path into segments, filtering empty ones.
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    if segments.len() < 2 {
        return None;
    }

    let owner = segments[0].to_owned();
    // For GitLab subgroups, the last segment is the repo name and
    // everything before it is the "owner" (group path). For simplicity,
    // we take the first segment as owner and the second as name — this
    // covers GitHub, Bitbucket, and simple GitLab layouts.
    let mut name = segments[1].to_owned();

    // Strip .git suffix.
    if name.ends_with(".git") {
        name.truncate(name.len() - 4);
    }

    if owner.is_empty() || name.is_empty() {
        return None;
    }

    Some((owner, name))
}

/// Persist detected forge info to `.crab/desktop/settings.json`.
///
/// Merges with existing settings (preserving token, theme, etc.).
/// Best-effort: failures are logged but don't block repo open.
fn persist_forge_settings(work_dir: &Path, forge: &DetectedForge) {
    let settings_dir = work_dir.join(".crab").join("desktop");
    let settings_path = settings_dir.join("settings.json");

    // Read existing settings (if any) to merge.
    let mut settings: serde_json::Map<String, serde_json::Value> =
        match std::fs::read_to_string(&settings_path) {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => serde_json::Map::new(),
        };

    // Write provider, owner, name — but don't overwrite an existing token.
    settings.insert(
        "forge_provider".to_owned(),
        serde_json::to_value(&forge.provider).unwrap_or_default(),
    );
    settings.insert(
        "forge_owner".to_owned(),
        serde_json::Value::String(forge.owner.clone()),
    );
    settings.insert(
        "forge_name".to_owned(),
        serde_json::Value::String(forge.name.clone()),
    );

    // Ensure directory exists.
    if let Err(e) = std::fs::create_dir_all(&settings_dir) {
        warn!(error = %e, "failed to create .crab/desktop/ directory for forge settings");
        return;
    }

    match serde_json::to_string_pretty(&settings) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&settings_path, json) {
                warn!(error = %e, "failed to write forge settings to disk");
            } else {
                debug!(
                    provider = ?forge.provider,
                    owner = %forge.owner,
                    name = %forge.name,
                    "persisted forge settings"
                );
            }
        }
        Err(e) => {
            warn!(error = %e, "failed to serialize forge settings");
        }
    }
}

/// Probe a self-hosted instance for GitLab or Gitea version endpoints.
///
/// Tries GitLab first (`/api/v4/version`), then Gitea (`/api/v1/version`).
/// Uses a short timeout to avoid blocking the open flow.
async fn probe_self_hosted(host: &str) -> DetectedProvider {
    let client = match Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "failed to build HTTP client for forge probe");
            return None;
        }
    };

    // Probe GitLab: GET https://<host>/api/v4/version
    // A successful response (even 401 with the right structure) indicates GitLab.
    let gitlab_url = format!("https://{host}/api/v4/version");
    match client.get(&gitlab_url).send().await {
        Ok(resp) => {
            // GitLab returns 200 with {"version": "...", "revision": "..."}
            // when unauthenticated access is allowed, or 401 when it's not.
            // Either way, the endpoint existing is a strong signal.
            let status = resp.status();
            if status.is_success() {
                // Verify it looks like a GitLab response.
                if let Ok(body) = resp.json::<GitLabVersionResponse>().await {
                    if !body.version.is_empty() {
                        debug!(host = %host, version = %body.version, "detected GitLab");
                        return Some(Provider::GitLab);
                    }
                }
            } else if status.as_u16() == 401 {
                // 401 on /api/v4/version is still a strong GitLab signal —
                // the endpoint exists but requires auth.
                debug!(host = %host, "detected GitLab (401 on version endpoint)");
                return Some(Provider::GitLab);
            }
        }
        Err(e) => {
            debug!(host = %host, error = %e, "GitLab probe failed");
        }
    }

    // Probe Gitea: GET https://<host>/api/v1/version
    let gitea_url = format!("https://{host}/api/v1/version");
    match client.get(&gitea_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(body) = resp.json::<GiteaVersionResponse>().await {
                if !body.version.is_empty() {
                    debug!(host = %host, version = %body.version, "detected Gitea");
                    return Some(Provider::Gitea);
                }
            }
        }
        Ok(_) => {
            debug!(host = %host, "Gitea probe returned non-success");
        }
        Err(e) => {
            debug!(host = %host, error = %e, "Gitea probe failed");
        }
    }

    debug!(host = %host, "could not detect forge provider");
    None
}

/// Read the manual `forge_provider` override from workspace settings.
///
/// Settings file: `<work_dir>/.crab/desktop/settings.json`.
/// Expected field: `"forge_provider": "github" | "gitlab" | "bitbucket" | "gitea"`
fn read_manual_override(work_dir: &Path) -> Option<Provider> {
    let settings_path = work_dir.join(".crab").join("desktop").join("settings.json");

    let content = std::fs::read_to_string(&settings_path).ok()?;
    let settings: WorkspaceSettings = serde_json::from_str(&content).ok()?;

    settings.forge_provider
}

/// Read `remote.origin.url` from the git config of the repository.
async fn read_remote_origin_url(
    work_dir: &Path,
    scope: &crate::repository::ReadScope,
) -> Option<String> {
    let output =
        crate::repository::git_output(work_dir, &["config", "--get", "remote.origin.url"], scope)
            .await
            .ok()?;

    if !output.status.success() {
        return None;
    }

    let url = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if url.is_empty() { None } else { Some(url) }
}

// --- Internal types ---

/// Subset of workspace settings relevant to forge detection.
#[derive(Debug, Deserialize)]
struct WorkspaceSettings {
    #[serde(default)]
    forge_provider: Option<Provider>,
}

/// GitLab version endpoint response.
#[derive(Debug, Deserialize)]
struct GitLabVersionResponse {
    #[serde(default)]
    version: String,
}

/// Gitea version endpoint response.
#[derive(Debug, Deserialize)]
struct GiteaVersionResponse {
    #[serde(default)]
    version: String,
}

#[cfg(test)]
#[path = "detect_tests.rs"]
mod tests;
