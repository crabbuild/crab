//! `crab data workflow push-cache` — backfill remote cache from local entries.
//!
//! Scans all local stage cache entries under `.crab/cache/stages/`
//! and pushes any that lack a corresponding remote ref. This is the
//! batch counterpart to `crab data run --cache-push` which pushes
//! incrementally after each stage commits.

use std::path::Path;
use std::sync::Arc;

use clap::Parser;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::core::config::Config;
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::output::{OutputMode, emit_json};
use crate::git::url::CrabUrl;
use crate::workflow::WorkflowStore;
use crate::workflow::cache::{self, RemoteArtifactStores};

/// Structured-output schema label for `crab data workflow push-cache`.
pub const WORKFLOW_PUSH_CACHE_SCHEMA: &str = "workflow.push_cache";

/// Clap args for `crab data workflow push-cache`.
#[derive(Debug, Clone, Parser)]
pub struct PushCacheArgs {
    /// Push all local stage cache entries that are missing from the
    /// remote. Without this flag, only entries from the current run
    /// would be pushed (but that's handled by `--cache-push` on
    /// `crab data run`).
    #[arg(long, default_value_t = false)]
    pub all: bool,

    /// Structured JSON output.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

impl PushCacheArgs {
    pub fn output_mode(&self) -> OutputMode {
        OutputMode::from_flags(self.json, false)
    }
}

/// Structured output payload for `push-cache`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PushCacheResult {
    pub pushed: u32,
    pub skipped: u32,
    pub errors: u32,
}

/// Execute `crab data workflow push-cache`.
pub async fn exec_push_cache(args: PushCacheArgs) -> Result<()> {
    exec_push_cache_with_cancel(args, &CancellationToken::new()).await
}

/// Execute `crab data workflow push-cache` while honoring the process shutdown token.
pub async fn exec_push_cache_with_cancel(
    args: PushCacheArgs,
    cancel: &CancellationToken,
) -> Result<()> {
    check_cancelled(cancel)?;
    let cwd = std::env::current_dir().map_err(CrabError::Io)?;
    let worktree = crate::git::worktree::WorktreeContext::resolve_from_path(&cwd)?;
    exec_push_cache_in_with_cancel(&args, &worktree.current_worktree_root, cancel).await
}

/// Testable entry point.
pub async fn exec_push_cache_in(args: &PushCacheArgs, repo_root: &Path) -> Result<()> {
    exec_push_cache_in_with_cancel(args, repo_root, &CancellationToken::new()).await
}

async fn exec_push_cache_in_with_cancel(
    args: &PushCacheArgs,
    repo_root: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    check_cancelled(cancel)?;
    let config = Config::resolve_for_repo(repo_root)?;
    if !config.workflow.enabled {
        return Err(CrabError::WorkflowDisabled);
    }

    if !args.all {
        return Err(CrabError::Configuration {
            key: "`crab data workflow push-cache` requires --all".into(),
            origin: "cli".into(),
        });
    }

    let cache_root = repo_root.join(".crab").join("cache");
    if !cache_root.exists() {
        info!("no local cache entries found; nothing to push");
        let result = PushCacheResult {
            pushed: 0,
            skipped: 0,
            errors: 0,
        };
        let mode = args.output_mode();
        if mode == OutputMode::Json {
            emit_json(WORKFLOW_PUSH_CACHE_SCHEMA, "1", &result)?;
        }
        return Ok(());
    }

    // Build the remote store from the repo's crab remote config.
    let (store, prefix) = build_remote_store_for(repo_root, &config, None, cancel).await?;
    let artifact_stores = build_workflow_artifact_stores(&config, cancel).await;
    check_cancelled(cancel)?;
    let artifact_stores = (!artifact_stores.is_empty()).then_some(artifact_stores);

    let push_result = tokio::select! {
        _ = cancel.cancelled() => return Err(CrabError::Cancelled),
        result = cache::push_all_local_with_artifact_stores_and_cancel(
            &store,
            &prefix,
            artifact_stores.as_ref(),
            &cache_root,
            cancel,
        ) => result?,
    };
    check_cancelled(cancel)?;

    info!(
        pushed = push_result.pushed,
        skipped = push_result.skipped,
        errors = push_result.errors,
        "push-cache --all complete"
    );

    let mode = args.output_mode();
    if mode == OutputMode::Json {
        let result = PushCacheResult {
            pushed: push_result.pushed,
            skipped: push_result.skipped,
            errors: push_result.errors,
        };
        emit_json(WORKFLOW_PUSH_CACHE_SCHEMA, "1", &result)?;
    } else {
        println!(
            "Pushed {} entries, skipped {} (already remote), {} errors",
            push_result.pushed, push_result.skipped, push_result.errors
        );
    }

    ensure_push_succeeded(push_result.errors)
}

fn ensure_push_succeeded(errors: u32) -> Result<()> {
    if errors > 0 {
        return Err(CrabError::Internal(format!(
            "workflow cache push failed for {} local entr{}",
            errors,
            if errors == 1 { "y" } else { "ies" }
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_push_errors_fail_the_command() {
        let error = ensure_push_succeeded(2).unwrap_err();

        assert!(error.to_string().contains("2 local entries"));
    }

    #[tokio::test]
    async fn push_cache_honors_cancellation_before_repository_resolution() {
        let repo = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();

        let error = exec_push_cache_in_with_cancel(
            &PushCacheArgs {
                all: true,
                json: false,
            },
            repo.path(),
            &cancel,
        )
        .await
        .unwrap_err();

        assert!(matches!(error, CrabError::Cancelled));
    }

    #[tokio::test]
    async fn remote_resolution_classifies_installed_profiles_before_credentials() {
        use crab_auth::managed::{
            ServiceProfile, ServiceProfileStore, ServiceTrust, service_profile_directory,
        };

        let repo = tempfile::tempdir().unwrap();
        let tokens = repo.path().join("tokens");
        ServiceProfileStore::new(service_profile_directory(&tokens))
            .store(&ServiceProfile::new("code.corp.example", ServiceTrust::default()).unwrap())
            .unwrap();
        std::fs::write(
            repo.path().join("crab.toml"),
            "[remote]\nurl = 'crab://code.corp.example/team/models'\n",
        )
        .unwrap();
        let mut config = Config::default();
        config.auth.token_cache_path = tokens.to_string_lossy().into_owned();
        // A direct-store attempt fails locally for this incomplete provider,
        // without reading ambient credentials or contacting any endpoint.
        config.auth.provider = crate::core::config::AuthProvider::AwsOidc;
        let error = build_remote_store_for(repo.path(), &config, None, &CancellationToken::new())
            .await
            .err()
            .unwrap();
        assert!(matches!(error, CrabError::Configuration { key, origin }
            if key.contains("managed repository support is not enabled") && origin == "code.corp.example"));
    }
}

pub(crate) async fn build_remote_store_for(
    repo_root: &Path,
    config: &Config,
    remote_name: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(WorkflowStore, String)> {
    check_cancelled(cancel)?;
    // Read the project remote, or an explicitly selected Git remote.
    let url_str = read_crab_remote_url_for(repo_root, remote_name)?;
    let crab_url = CrabUrl::parse(&url_str)?;
    let prefix = crab_url.repo_path.clone();

    let store =
        crate::auth::build_repository_url_store(config, &crab_url, "workflow-push-cache", cancel)
            .await?;

    Ok((WorkflowStore::from_storage(store.into_storage()), prefix))
}

pub(crate) async fn build_workflow_artifact_stores(
    config: &Config,
    cancel: &CancellationToken,
) -> RemoteArtifactStores {
    let mut stores = RemoteArtifactStores::default();
    for (name, remote) in &config.workflow.remotes {
        if cancel.is_cancelled() {
            return stores;
        }
        let parsed = match CrabUrl::parse(remote.url.trim()) {
            Ok(parsed) => parsed,
            Err(e) => {
                debug!(
                    remote = %name,
                    error = %e,
                    "workflow remote is not a Crab artifact remote; keeping it available for remote:// aliases"
                );
                let _ = stores.insert_failure(name.clone(), e.to_string());
                continue;
            }
        };

        let operation = format!("workflow-artifact-remote-{name}");
        match crate::auth::build_repository_url_store(config, &parsed, &operation, cancel).await {
            Ok(store) => {
                let store = WorkflowStore::from_storage(store.into_storage());
                if let Err(e) =
                    stores.insert(name.clone(), Arc::new(store), parsed.repo_path.clone())
                {
                    warn!(
                        remote = %name,
                        error = %e,
                        "workflow artifact remote name is invalid"
                    );
                    let _ = stores.insert_failure(name.clone(), e.to_string());
                }
            }
            Err(e) => {
                warn!(
                    remote = %name,
                    error = %e,
                    "workflow artifact remote could not be opened"
                );
                let _ = stores.insert_failure(name.clone(), e.to_string());
            }
        }
    }
    stores
}

/// Read the canonical repository URL from `crab.toml`.
pub fn read_crab_remote_url(repo_root: &Path) -> Result<String> {
    read_crab_remote_url_for(repo_root, None)
}

/// Read the project URL, or an explicitly named Crab Git remote.
pub fn read_crab_remote_url_for(repo_root: &Path, remote_name: Option<&str>) -> Result<String> {
    let Some(remote_name) = remote_name.map(str::trim).filter(|name| !name.is_empty()) else {
        return crate::core::project_config::ProjectConfig::remote_url(repo_root);
    };

    let mut command = std::process::Command::new("git");
    command
        .args(["remote", "get-url", remote_name])
        .current_dir(repo_root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_QUARANTINE_PATH")
        .env_remove("GIT_NAMESPACE");
    let output = command.output().map_err(CrabError::Io)?;

    if output.status.success() {
        let url = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if url.starts_with("crab://") {
            return Ok(url);
        }
    }

    Err(CrabError::Configuration {
        key: format!("Git remote {remote_name} is not configured with a crab:// URL"),
        origin: "workflow remote cache".into(),
    })
}
