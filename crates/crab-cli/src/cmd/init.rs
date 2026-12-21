//! `crab init {url}` — initialize a new crab repository.
//!
//! Parses the remote URL, creates the local `.crab/` directory, registers the crab git drivers
//! in the local git config, and logs the prefixes used by the remote layout.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::core::config::{Config, GcListProfile, StorageProvider};
use crate::core::credential_discovery::{CredentialSource, discover_credentials};
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::output::{OutputMode, emit_json};
use crate::core::project_config::{ProjectAuthConfig, ProjectConfig, RemoteConfig};
use crate::core::style::CliStyle;
use crate::git::url::CrabUrl;
use crate::storage::StoreLayout;

/// Remote prefixes that constitute a crab repository in object storage.
/// Per-repo prefixes live under `{repo}/`; content-addressed objects live
/// under the global `.crab/` prefix.
///
/// The single checksummed object at `{repo}/v2/root` is authoritative.
const REMOTE_PREFIXES: &[&str] = &[];

/// Protocol v2 has no bucket-global foreground data roots.
const GLOBAL_PREFIXES: &[&str] = &[];

/// Schema name for init JSON output.
const INIT_SCHEMA: &str = "init";
/// Schema version for init JSON output.
const INIT_VERSION: &str = "1.0";

/// Credential status included in the JSON init payload.
#[derive(Debug, Clone, Serialize)]
pub struct CredentialStatus {
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// JSON payload for `crab init --json`.
#[derive(Debug, Clone, Serialize)]
pub struct InitPayload {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gc_list_profile: Option<String>,
    pub credential_status: CredentialStatus,
}

#[derive(Debug, Clone)]
struct InitRemote {
    canonical_url: String,
    parsed: CrabUrl,
    inferred_storage_provider: Option<StorageProvider>,
}

/// Run the `crab init` command in the current working directory.
///
/// # Errors
///
/// Returns [`CrabError::Configuration`] if the URL cannot be parsed,
/// [`CrabError::Io`] on filesystem failures, or
/// [`CrabError::Cancelled`] if the cancellation token fires.
pub async fn run_init(url: &str, cancel: &CancellationToken) -> Result<()> {
    let cwd = std::env::current_dir()?;
    run_init_in(url, &cwd, cancel).await
}

/// Initialize a crab repository rooted at `root`.
///
/// Creates `{root}/crab.toml` and `{root}/.crab/local.toml`. The command entry
/// point publishes the canonical v2 repository root and generation-0 ref authority
/// after this local setup succeeds.
///
/// # Errors
///
/// Returns [`CrabError::Configuration`] if the URL cannot be parsed,
/// [`CrabError::Io`] on filesystem failures, or
/// [`CrabError::Cancelled`] if the cancellation token fires.
pub async fn run_init_in(url: &str, root: &Path, cancel: &CancellationToken) -> Result<()> {
    run_init_with_options(url, root, cancel, OutputMode::Text).await
}

/// Create the generation-zero capsule-protocol root after local init.
///
/// Existing roots are adopted, so this operation is safe to repeat and
/// concurrent callers converge on the root created by the first caller.
///
/// # Errors
///
/// Returns a configuration, authentication, storage, or cancellation error
/// when the remote cannot be opened or its v2 root cannot be created.
pub async fn initialize_remote_repository(
    url: &str,
    root: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    initialize_remote(url, root, cancel, false).await
}

async fn initialize_remote(
    url: &str,
    root: &Path,
    cancel: &CancellationToken,
    linked_refs: bool,
) -> Result<()> {
    check_cancelled(cancel)?;
    let remote = parse_init_remote(url)?;
    let config = Config::resolve_for_repo(root)?;
    if linked_refs
        && (config.replication.is_some()
            || config.auth.provider == crate::core::config::AuthProvider::CrabAuth)
    {
        return Err(CrabError::Configuration {
            key: "--linked-refs".into(),
            origin: "format 3 requires direct, unreplicated object storage".into(),
        });
    }
    let repo_prefix = remote.parsed.repo_path.clone();
    let store = crate::auth::build_store(&config, remote.parsed, "repo-create", cancel).await?;
    let router = StoreLayout::new(store.clone(), repo_prefix);
    let head = format!("refs/heads/{}", config.default_branch);

    initialize_store(&store, &router, &head, linked_refs).await?;
    tracing::info!(
        url = %remote.canonical_url,
        head = %head,
        "remote repository initialized"
    );
    Ok(())
}

pub(crate) async fn initialize_remote_repository_store(
    store: &crate::storage::Store,
    router: &StoreLayout,
    head: &str,
) -> Result<()> {
    initialize_store(store, router, head, false).await
}

async fn initialize_store(
    store: &crate::storage::Store,
    router: &StoreLayout,
    head: &str,
    linked_refs: bool,
) -> Result<()> {
    if linked_refs && (store.storage_scope().is_some() || store.staging_write_prefix().is_some()) {
        return Err(CrabError::Configuration {
            key: "--linked-refs".into(),
            origin: "format 3 requires unscoped origin authority".into(),
        });
    }
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let repository_id = blake3::hash(uuid::Uuid::now_v7().as_bytes())
        .to_hex()
        .to_string();
    if linked_refs {
        let winner =
            crab_write::capsule_protocol::initialize_linked(&layout, &repository_id, head).await?;
        // The prefix may already exist or another initializer may have won
        // the conditional create. Explicit format selection must never migrate it.
        if !winner.record().root().linked_refs() {
            return Err(CrabError::Configuration {
                key: "--linked-refs".into(),
                origin:
                    "the remote already uses another format. Choose a new, empty repository prefix"
                        .into(),
            });
        }
    } else {
        crab_write::capsule_protocol::initialize(&layout, &repository_id, head).await?;
    }
    Ok(())
}

/// Options-driven init implementation.
///
/// `crab init` is deliberately minimal: it only wires up the remote
/// connection. Tree walks (large-file scanning, `.gitattributes`
/// generation, filter-driver registration) are deferred to
/// [`crab setup`](crate::cmd::setup) so init completes instantly even
/// on repos with 50K+ commits.
pub async fn run_init_with_options(
    url: &str,
    root: &Path,
    cancel: &CancellationToken,
    mode: OutputMode,
) -> Result<()> {
    run_init_with_storage_provider(url, root, cancel, mode, None, None).await
}

/// Options-driven init implementation with an explicit storage backend.
pub async fn run_init_with_storage_provider(
    url: &str,
    root: &Path,
    cancel: &CancellationToken,
    mode: OutputMode,
    storage_provider: Option<StorageProvider>,
    gc_list_profile: Option<GcListProfile>,
) -> Result<()> {
    let payload = run_init_inner(
        url,
        root,
        cancel,
        mode,
        storage_provider,
        gc_list_profile,
        None,
    )
    .await?;
    emit_init_success(&payload, mode, true)
}

/// Apply local initialization, create the remote repository, then report success.
///
/// This is the standalone CLI boundary. It withholds terminal success output
/// until the canonical remote roots exist.
///
/// # Errors
///
/// Returns a local configuration, authentication, storage, or output error.
pub async fn run_init_command_with_storage_provider(
    url: &str,
    root: &Path,
    cancel: &CancellationToken,
    mode: OutputMode,
    storage_provider: Option<StorageProvider>,
    gc_list_profile: Option<GcListProfile>,
    linked_refs: bool,
) -> Result<()> {
    let payload = run_init_inner(
        url,
        root,
        cancel,
        mode,
        storage_provider,
        gc_list_profile,
        None,
    )
    .await?;
    if let Err(error) = initialize_remote(url, root, cancel, linked_refs).await {
        if !mode.is_machine() {
            eprintln!("Local configuration was saved, but the remote repository is not ready.");
        }
        return Err(error);
    }
    emit_init_success(&payload, mode, true)
}

/// Initialize a repository as the first phase of guided configuration.
pub(crate) async fn run_init_for_configure(
    url: &str,
    root: &Path,
    cancel: &CancellationToken,
    storage_provider: Option<StorageProvider>,
    gc_list_profile: Option<GcListProfile>,
    aws_profile: Option<&str>,
) -> Result<()> {
    run_init_inner(
        url,
        root,
        cancel,
        OutputMode::Text,
        storage_provider,
        gc_list_profile,
        aws_profile,
    )
    .await
    .map(|_| ())
}

async fn run_init_inner(
    url: &str,
    root: &Path,
    cancel: &CancellationToken,
    mode: OutputMode,
    storage_provider: Option<StorageProvider>,
    gc_list_profile: Option<GcListProfile>,
    aws_profile: Option<&str>,
) -> Result<InitPayload> {
    check_cancelled(cancel)?;

    // Parse and normalize the URL before doing any work. Provider-prefixed
    // repository URLs are only a creation convenience; persisted Git remotes
    // stay on `crab://` so later commands route through `git-remote-crab`.
    let remote = parse_init_remote(url)?;
    crate::auth::direct_repository(&Config::resolve_for_repo(root)?, &remote.canonical_url)?;
    let parsed = remote.parsed;
    let remote_url = remote.canonical_url;
    let host = parsed.bucket.clone();
    let path = parsed.repo_path.clone();

    tracing::info!(
        input_url = %url,
        url = %remote_url,
        host = %host,
        path = %path,
        "initializing crab repository"
    );

    // Auto-run `git init` if no .git directory exists.
    if !root.join(".git").exists() {
        tracing::info!(root = %root.display(), "no .git found, running git init");
        let output = Command::new("git")
            .args(["init", "--initial-branch=main"])
            .current_dir(root)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(CrabError::Configuration {
                key: "git init".to_owned(),
                origin: format!("git init failed: {stderr}"),
            });
        }
        eprintln!("Initialized git repository in {}", root.display());
    }

    // Create local .crab/ directory.
    let crab_dir = root.join(".crab");
    if crab_dir.exists() {
        tracing::warn!(dir = %crab_dir.display(), "local .crab/ directory already exists, updating config");
    }

    check_cancelled(cancel)?;

    let project_config_path = root.join("crab.toml");
    let existing_project_config = if project_config_path.exists() {
        Some(ProjectConfig::load(&project_config_path)?)
    } else {
        None
    };
    let existing_storage_provider = existing_project_config
        .as_ref()
        .and_then(|config| config.auth.as_ref())
        .and_then(|auth| auth.storage_provider.clone());
    let selected_storage_provider = select_init_storage_provider(
        storage_provider,
        existing_storage_provider,
        remote.inferred_storage_provider,
        url,
    )?;
    let config_path = crab_dir.join("local.toml");
    let gc_list_profile = match gc_list_profile {
        Some(profile) => Some(profile),
        None => existing_gc_list_profile(&config_path)?,
    };

    tokio::fs::create_dir_all(&crab_dir).await?;
    ensure_crab_dir_excluded(root)?;

    // Preserve machine-specific settings owned by other commands when init
    // is re-run. Project URL and provider live in the committed config.
    if !config_path.exists() || gc_list_profile.is_some() || aws_profile.is_some() {
        let config_content = merge_local_config(&config_path, gc_list_profile, aws_profile)?;
        tokio::fs::write(&config_path, config_content.as_bytes()).await?;
        tracing::info!(path = %config_path.display(), "wrote local settings");
    }

    check_cancelled(cancel)?;

    // Generate or update crab.toml so the project config travels with the repo.
    // No [track] section — auto-tracking is deferred to `crab setup`.
    let config_written = if let Some(mut existing) = existing_project_config {
        // Load existing config and update URL if it changed.
        let mut config_written = false;
        if existing.remote.url != remote_url {
            let old_url = existing.remote.url.clone();
            existing.remote.url = remote_url.clone();
            eprintln!("Updated crab.toml remote URL from {old_url} to {remote_url}");
            config_written = true;
        }
        if apply_storage_provider(&mut existing, selected_storage_provider.clone()) {
            config_written = true;
        }
        if config_written {
            ProjectConfig::write(&project_config_path, &existing)?;
        }
        config_written
    } else {
        let config = ProjectConfig {
            version: 1,
            remote: RemoteConfig {
                url: remote_url.clone(),
            },
            track: None,
            hydrate: None,
            mirror: None,
            replication: None,
            auth: selected_storage_provider
                .clone()
                .map(project_auth_config_with_storage_provider),
            prefetch: None,
            workflow: None,
        };
        ProjectConfig::write(&project_config_path, &config)?;
        true
    };

    // Stage crab.toml so it's included in the user's first commit.
    // Only run when the config was actually written/updated — a no-op
    // re-init with an unchanged URL leaves the file byte-identical, so
    // `git add` would just spawn the filter process for nothing. Running
    // this BEFORE `install_filter_driver` matters only on the first init
    // (when the driver is unregistered and `git add` can't spawn it); on
    // a URL update the driver is already registered but `crab.toml`
    // doesn't match any `filter=crab` pattern, so no filter spawns.
    if config_written && root.join(".git").exists() {
        crate::git::index::stage_paths(root, &["crab.toml"])?;
    }

    // Register the git drivers so `*.ext filter=crab diff=crab` in
    // .gitattributes actually invokes crab clean/smudge and diff.
    // Placed AFTER `git add` so the filter process isn't spawned during
    // init — the tree walk is paid on the first `crab setup` or
    // user-initiated `git add` instead.
    install_filter_driver(root)?;

    // Add a git remote so `git push <name>` works out of the box.
    // Use "origin" if no origin exists (git muscle memory), otherwise "crab".
    if root.join(".git").exists() {
        let remote_name = add_or_update_git_remote(root, &remote_url);
        if let Some(name) = remote_name {
            eprintln!("Remote '{name}' → {remote_url}");
        }
    }

    if let Some(provider) = selected_storage_provider.as_ref()
        && !mode.is_machine()
    {
        eprintln!("Storage provider → {}", provider.label());
    }
    if let Some(profile) = gc_list_profile
        && !mode.is_machine()
    {
        eprintln!("Bucket GC list profile → {}", profile.as_str());
    }

    // Run credential discovery and report the result.
    let credential_url = credential_discovery_url(&parsed, selected_storage_provider.as_ref());
    let resolved_config = Config::resolve_for_repo(root)?;
    let cred_result =
        discover_credentials(&credential_url, resolved_config.auth.aws.profile.as_deref()).await;

    let credential_status = if cred_result.source == CredentialSource::None {
        let style = CliStyle::resolve(mode);
        if !mode.is_machine() {
            eprintln!("{}", style.warn("Cloud credentials are not ready."));
            eprintln!("  {}", cred_result.description);
            eprintln!("  Verify after signing in: crab doctor");
        }
        CredentialStatus {
            found: false,
            source: None,
        }
    } else {
        let style = CliStyle::resolve(mode);
        if !mode.is_machine() {
            eprintln!(
                "{}",
                style.ok(&format!("Credentials: {}", cred_result.description))
            );
        }
        CredentialStatus {
            found: true,
            source: Some(cred_result.description.clone()),
        }
    };

    let payload = InitPayload {
        url: remote_url.clone(),
        storage_provider: selected_storage_provider
            .as_ref()
            .map(|provider| provider.toml_value().to_owned()),
        gc_list_profile: gc_list_profile.map(|profile| profile.as_str().to_owned()),
        credential_status,
    };

    // Remote publication runs after local setup has written the provider and
    // credential configuration needed to build the Store.
    for prefix in REMOTE_PREFIXES {
        tracing::info!(
            prefix = %prefix,
            host = %host,
            repo_path = %path,
            "remote per-repo prefix is materialized by v2 root creation",
        );
    }

    for prefix in GLOBAL_PREFIXES {
        tracing::info!(
            prefix = %prefix,
            host = %host,
            "remote global prefix is materialized by content upload",
        );
    }

    tracing::info!("local Crab configuration ready");
    Ok(payload)
}

fn emit_init_success(payload: &InitPayload, mode: OutputMode, show_next_steps: bool) -> Result<()> {
    if mode == OutputMode::Json {
        emit_json(INIT_SCHEMA, INIT_VERSION, payload)?;
    }
    tracing::info!(url = %payload.url, "crab init complete");
    if !mode.is_machine() && show_next_steps {
        eprintln!("Remote repository ready → {}", payload.url);
        eprintln!("\nNext:");
        eprintln!("  1. crab setup            # detect large files and write .gitattributes");
        eprintln!("  2. git status            # review crab.toml and tracking rules");
        eprintln!("  3. crab ship -m 'init'   # commit and push to Crab");
    }
    Ok(())
}

fn merge_local_config(
    path: &Path,
    gc_list_profile: Option<GcListProfile>,
    aws_profile: Option<&str>,
) -> Result<String> {
    let mut table = match std::fs::read_to_string(path) {
        Ok(content) => {
            content
                .parse::<toml::Table>()
                .map_err(|error| CrabError::Configuration {
                    key: format!("failed to parse TOML: {error}"),
                    origin: path.display().to_string(),
                })?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(error) => return Err(error.into()),
    };

    if let Some(profile) = gc_list_profile {
        let gc = table
            .entry("gc")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| CrabError::Configuration {
                key: "gc must be a table".to_owned(),
                origin: path.display().to_string(),
            })?;
        gc.insert(
            "list_profile".to_owned(),
            toml::Value::String(profile.as_str().to_owned()),
        );
    }

    if let Some(profile) = aws_profile {
        let auth = table
            .entry("auth")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| CrabError::Configuration {
                key: "auth must be a table".to_owned(),
                origin: path.display().to_string(),
            })?;
        auth.insert(
            "aws_profile".to_owned(),
            toml::Value::String(profile.to_owned()),
        );
    }

    let body = toml::to_string_pretty(&table).map_err(|error| CrabError::Configuration {
        key: format!("failed to serialize TOML: {error}"),
        origin: path.display().to_string(),
    })?;
    Ok(format!("# Crab local settings (not committed)\n\n{body}"))
}

fn existing_gc_list_profile(path: &Path) -> Result<Option<GcListProfile>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(CrabError::Io(error)),
    };
    let value =
        toml::from_str::<toml::Value>(&content).map_err(|error| CrabError::Configuration {
            key: "gc.list_profile".to_owned(),
            origin: format!("failed to parse {}: {error}", path.display()),
        })?;
    let Some(profile) = value.get("gc").and_then(|gc| gc.get("list_profile")) else {
        return Ok(None);
    };
    let profile = profile.as_str().ok_or_else(|| CrabError::Configuration {
        key: "gc.list_profile".to_owned(),
        origin: format!("{} must contain a string value", path.display()),
    })?;
    GcListProfile::parse(profile).map(Some)
}

fn project_auth_config_with_storage_provider(
    storage_provider: StorageProvider,
) -> ProjectAuthConfig {
    ProjectAuthConfig {
        storage_provider: Some(storage_provider),
    }
}

fn apply_storage_provider(
    config: &mut ProjectConfig,
    storage_provider: Option<StorageProvider>,
) -> bool {
    let Some(storage_provider) = storage_provider else {
        return false;
    };

    let Some(auth) = config.auth.as_mut() else {
        config.auth = Some(project_auth_config_with_storage_provider(storage_provider));
        return true;
    };

    if auth.storage_provider.as_ref() == Some(&storage_provider) {
        return false;
    }
    auth.storage_provider = Some(storage_provider);
    true
}

pub(crate) fn ensure_crab_dir_excluded(root: &Path) -> Result<()> {
    let output = Command::new("git")
        .args(["rev-parse", "--git-path", "info/exclude"])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(CrabError::Configuration {
            key: "git info/exclude".into(),
            origin: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }

    let raw_path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if raw_path.is_empty() {
        return Err(CrabError::Configuration {
            key: "git info/exclude".into(),
            origin: "git returned an empty exclude path".into(),
        });
    }
    ensure_crab_exclude(&resolve_git_path(root, &raw_path), ".crab/")
}

pub(crate) fn ensure_crab_exclude(exclude_path: &Path, pattern: &str) -> Result<()> {
    if let Some(parent) = exclude_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existing = match std::fs::read(exclude_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    if existing.split(|&byte| byte == b'\n').any(|line| {
        let line = line.trim_ascii_end();
        line == b".crab/" || line == pattern.as_bytes()
    }) {
        return Ok(());
    }

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exclude_path)?;
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        writeln!(file)?;
    }
    writeln!(file, "{pattern}")?;
    Ok(())
}

fn resolve_git_path(root: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

/// Default size threshold for auto-tracking: files above this size are
/// considered "large" and their extensions are auto-tracked.
const AUTO_TRACK_SIZE_THRESHOLD: u64 = 1_048_576; // 1 MiB

/// Well-known large-file extensions that are always worth tracking when
/// found, regardless of size. These are binary formats that git handles
/// poorly.
pub(crate) const WELL_KNOWN_LARGE_EXTENSIONS: &[&str] = &[
    "safetensors",
    "bin",
    "onnx",
    "pt",
    "pth",
    "h5",
    "hdf5",
    "pkl",
    "parquet",
    "arrow",
    "feather",
    "npy",
    "npz",
    "zarr",
    "fbx",
    "blend",
    "psd",
    "tiff",
    "exr",
    "dpx",
    "mov",
    "mp4",
    "avi",
    "mkv",
    "wav",
    "flac",
    "db",
    "sqlite",
    "sqlite3",
    "tar",
    "gz",
    "zip",
    "zst",
    "lz4",
];

/// Scan the working tree for large files and auto-track their extensions.
///
/// Returns the new patterns tracked. Skips extensions that are already in
/// `.gitattributes`.
pub fn auto_track_large_files(root: &Path) -> Result<Vec<String>> {
    use std::collections::BTreeSet;

    let ga_path = root.join(".gitattributes");
    let existing_content = std::fs::read_to_string(&ga_path).unwrap_or_default();
    let already_tracked: std::collections::HashSet<String> = existing_content
        .lines()
        .filter(|line| {
            let t = line.trim();
            !t.is_empty() && !t.starts_with('#') && t.contains("filter=crab")
        })
        .filter_map(|line| line.split_whitespace().next().map(String::from))
        .collect();

    let mut new_exts: BTreeSet<String> = BTreeSet::new();
    scan_for_large_files(root, &already_tracked, &mut new_exts)?;

    if new_exts.is_empty() {
        return Ok(Vec::new());
    }

    let joined: Vec<String> = new_exts.iter().map(|e| format!("*.{e}")).collect();
    for pattern in &joined {
        crate::cmd::track::run_track_in(pattern, root)?;
    }
    eprintln!("Detected large files — tracking: {}", joined.join(", "),);
    tracing::info!(extensions = ?new_exts, "auto-tracked large file extensions");

    Ok(joined)
}

/// Collect the patterns that auto-tracking would produce, without writing
/// anything. Used to populate `crab.toml` `[track]` patterns.
#[allow(dead_code)]
pub(crate) fn collect_auto_track_patterns(root: &Path) -> Vec<String> {
    use std::collections::BTreeSet;

    let ga_path = root.join(".gitattributes");
    let existing_content = std::fs::read_to_string(&ga_path).unwrap_or_default();
    let already_tracked: std::collections::HashSet<String> = existing_content
        .lines()
        .filter(|line| {
            let t = line.trim();
            !t.is_empty() && !t.starts_with('#') && t.contains("filter=crab")
        })
        .filter_map(|line| line.split_whitespace().next().map(String::from))
        .collect();

    let mut new_exts: BTreeSet<String> = BTreeSet::new();
    let _ = scan_for_large_files(root, &already_tracked, &mut new_exts);

    // Combine already-tracked patterns with newly-detected ones.
    let mut patterns: Vec<String> = already_tracked.into_iter().collect();
    for ext in new_exts {
        patterns.push(format!("*.{ext}"));
    }
    patterns.sort();
    patterns
}

/// Walk the working tree looking for files above the size threshold or
/// with well-known large-file extensions.
fn scan_for_large_files(
    dir: &Path,
    already_tracked: &std::collections::HashSet<String>,
    new_exts: &mut std::collections::BTreeSet<String>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Ok(()),
        Err(e) => return Err(e.into()),
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            // Skip hidden dirs and common non-content directories.
            if name_str.starts_with('.')
                || name_str == "node_modules"
                || name_str == "target"
                || name_str == "__pycache__"
                || name_str == "venv"
            {
                continue;
            }
            scan_for_large_files(&path, already_tracked, new_exts)?;
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let ext = match path.extension().and_then(|e| e.to_str()) {
            Some(e) => e.to_lowercase(),
            None => continue,
        };

        // Skip if already tracked.
        let glob = format!("*.{ext}");
        if already_tracked.contains(&glob) {
            continue;
        }

        // Check if this extension qualifies for auto-tracking.
        let is_well_known = WELL_KNOWN_LARGE_EXTENSIONS.contains(&ext.as_str());
        let is_large = if is_well_known {
            true // Always track well-known extensions when found
        } else {
            match std::fs::metadata(&path) {
                Ok(m) => m.len() >= AUTO_TRACK_SIZE_THRESHOLD,
                Err(_) => false,
            }
        };

        if is_large {
            new_exts.insert(ext);
        }
    }

    Ok(())
}

/// Create the initial unified manifest for a new repository.
///
/// Creates the manifest pointer at `{repo}/manifest` with generation 0,
/// empty refs, empty index hashes, and the given HEAD symref target.
/// Empty index hashes are the canonical zero-state representation; the first
/// committed push publishes real segmented indexes.
///
/// Uses `create_manifest` (If-None-Match: *) so a concurrent init doesn't
/// clobber an existing manifest.
///
/// # Errors
///
/// Returns [`CrabError::CasConflict`] if a manifest already exists, or
/// propagates store errors.
pub async fn create_initial_manifest(
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
    head: &str,
) -> Result<()> {
    use crate::metadata::manifest::{Manifest, create_manifest};

    let manifest = Manifest::default_for_repo(head);

    // Create the manifest pointer with If-None-Match: * semantics.
    create_manifest(store, router, &manifest).await?;

    tracing::info!(
        head = %head,
        shard_index_hash = %manifest.shard_index_hash,
        pack_index_hash = %manifest.pack_index_hash,
        "created initial manifest at generation 0"
    );

    Ok(())
}

/// Resolve the path to the crab binary for use in git config values.
///
/// Exported for reuse by the `install` command.
pub(crate) fn crab_binary_path() -> String {
    if let Some(path) = cargo_test_crab_binary_path() {
        return path;
    }

    if let Ok(exe) = std::env::current_exe() {
        // Resolve symlinks to get the real binary path.
        let resolved = exe.canonicalize().unwrap_or(exe);
        if is_cargo_test_harness(&resolved) {
            return unavailable_test_crab_binary_path();
        }

        // If the resolved path ends with git-remote-crab, replace
        // the filename with crab.
        if let Some(name) = resolved.file_name().and_then(|n| n.to_str())
            && name.starts_with("git-remote-")
            && let Some(parent) = resolved.parent()
        {
            let crab_path = parent.join("crab");
            if crab_path.exists() {
                return crab_path.to_str().unwrap_or("crab").to_owned();
            }
        }
        resolved.to_str().unwrap_or("crab").to_owned()
    } else {
        "crab".to_owned()
    }
}

fn cargo_test_crab_binary_path() -> Option<String> {
    std::env::var("CARGO_BIN_EXE_crab")
        .ok()
        .or_else(|| option_env!("CARGO_BIN_EXE_crab").map(str::to_owned))
}

fn unavailable_test_crab_binary_path() -> String {
    std::env::temp_dir()
        .join("crab-test-binary-unavailable")
        .to_str()
        .unwrap_or("crab-test-binary-unavailable")
        .to_owned()
}

fn is_cargo_test_harness(path: &Path) -> bool {
    // Cargo can run harnesses from build/<package>/<unit>/out rather than deps.
    let cargo_output = path.parent().and_then(Path::file_name);
    let shared_build = cargo_output == Some("out".as_ref())
        && path.ancestors().nth(4).and_then(Path::file_name) == Some("build".as_ref());
    if cargo_output != Some("deps".as_ref()) && !shared_build {
        return false;
    }

    let Some(stem) = path.file_stem().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some((_, suffix)) = stem.rsplit_once('-') else {
        return false;
    };

    suffix.len() >= 8 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Register crab's git drivers in the local git config.
///
/// Runs `git config --local` for each key so the driver is scoped to
/// this repository. Idempotent — safe to call on repeated `crab init`.
///
/// Skips silently (with a debug log) when `root` is not a git
/// repository. `crab init` is legitimately callable on a bare
/// directory to pre-populate `.crab/local.toml`; the git drivers
/// can be registered later via `crab install` once the user runs
/// `git init`. Failing here would make the `init` UX worse for no
/// correctness benefit — the drivers can't fire without a git repo
/// anyway.
///
/// # Errors
///
/// Returns [`CrabError::Io`] if `git` cannot be spawned, or
/// [`CrabError::Configuration`] if `git config` exits non-zero
/// within an actual git repository.
pub fn install_filter_driver(root: &Path) -> Result<()> {
    // Cheap detection: `.git` is either a directory (non-worktree) or
    // a file pointing at the real gitdir (linked worktree / submodule).
    // Both cases satisfy `exists()`.
    if !root.join(".git").exists() {
        tracing::debug!(
            root = %root.display(),
            "skipping git driver registration: not a git repository yet"
        );
        return Ok(());
    }

    let values = crab_remote::local::filter_driver_values(Path::new(&crab_binary_path())).map_err(
        |error| CrabError::Configuration {
            key: "filter.crab.process".to_owned(),
            origin: error.to_string(),
        },
    )?;

    for (key, value) in values {
        // SHELLOUT: `git config --local` one-shot write registering
        // the git drivers. Keep-table rationale in `requirements.md`
        // Per-Site Decision Matrix: gix-config's write API is less
        // polished than read, and this runs once at `crab init`.
        let output = Command::new("git")
            .args(["config", "--local", key, &value])
            .current_dir(root)
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(CrabError::Configuration {
                key: key.to_owned(),
                origin: format!("git config failed: {stderr}"),
            });
        }

        tracing::debug!(key, value, "set git driver config");
    }

    tracing::info!("crab git drivers registered in local git config");
    Ok(())
}

/// Add or update a git remote for the crab URL.
///
/// Prefers `origin` if no remote named `origin` exists (git muscle memory).
/// Otherwise uses `crab` as the remote name. Returns the remote name that
/// was added/updated, or `None` if the operation was skipped.
fn add_or_update_git_remote(root: &Path, url: &str) -> Option<String> {
    // Determine which remote name to use: prefer "origin" if it doesn't exist.
    let origin_exists = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()
        .is_some_and(|s| s.success());

    let remote_name = if origin_exists { "crab" } else { "origin" };

    // Check if the chosen remote already exists.
    let remote_exists = Command::new("git")
        .args(["remote", "get-url", remote_name])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()
        .is_some_and(|s| s.success());

    if remote_exists {
        // Update the existing remote URL.
        let status = Command::new("git")
            .args(["remote", "set-url", remote_name, url])
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok();
        if status.is_some_and(|s| s.success()) {
            return Some(remote_name.to_owned());
        }
    } else {
        // Add the remote.
        let status = Command::new("git")
            .args(["remote", "add", remote_name, url])
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok();
        match status {
            Some(s) if s.success() => return Some(remote_name.to_owned()),
            _ => {
                // If add failed (e.g. remote already exists with same URL), treat as success.
                tracing::debug!(
                    remote = remote_name,
                    "git remote add failed, likely already exists — treating as no-op"
                );
                return Some(remote_name.to_owned());
            }
        }
    }

    None
}

/// Set up mirror mode for a repository.
///
/// Validates that the specified git remote exists, adds a `crab` remote
/// pointing to the crab URL, writes the `[mirror]` section to `crab.toml`,
/// installs mirror hooks, and prints a summary.
pub fn setup_mirror_mode(root: &Path, crab_url: &str, mirror_remote: &str) -> Result<()> {
    let crab_url = parse_init_remote(crab_url)?.canonical_url;

    // Validate that the specified remote exists.
    let check = Command::new("git")
        .args(["remote", "get-url", mirror_remote])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    match check {
        Ok(s) if s.success() => {}
        _ => {
            return Err(CrabError::Configuration {
                key: "mirror".into(),
                origin: format!(
                    "Remote '{mirror_remote}' not found. Run: git remote add {mirror_remote} <url>"
                ),
            });
        }
    }

    // Always add as "crab" in mirror mode, regardless of whether origin exists.
    let crab_remote_exists = Command::new("git")
        .args(["remote", "get-url", "crab"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()
        .is_some_and(|s| s.success());

    if crab_remote_exists {
        let _ = Command::new("git")
            .args(["remote", "set-url", "crab", &crab_url])
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    } else {
        let _ = Command::new("git")
            .args(["remote", "add", "crab", &crab_url])
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    // Write [mirror] section to crab.toml.
    let config_path = root.join("crab.toml");
    let mut config = if config_path.exists() {
        ProjectConfig::load(&config_path)?
    } else {
        ProjectConfig {
            version: 1,
            remote: RemoteConfig {
                url: crab_url.clone(),
            },
            track: None,
            hydrate: None,
            mirror: None,
            replication: None,
            auth: None,
            prefetch: None,
            workflow: None,
        }
    };

    config.mirror = Some(crate::core::project_config::MirrorConfig {
        origin_remote: mirror_remote.to_owned(),
        crab_remote: "crab".to_owned(),
    });
    config.remote.url = crab_url;

    ProjectConfig::write(&config_path, &config)?;

    // Install mirror hooks.
    crate::cmd::install::install_mirror_hooks(root)?;

    eprintln!("Mirror mode: git push {mirror_remote} will sync large files to Crab transparently.");

    Ok(())
}

fn parse_init_remote(url: &str) -> Result<InitRemote> {
    let scheme = url
        .trim()
        .split_once("://")
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let parsed = if scheme.as_deref() == Some("crab") {
        let direct = crate::git::url::CrabUrl::parse(url)?;
        crab_git::RepositoryUrl {
            bucket: direct.bucket,
            repo_prefix: direct.repo_path,
        }
    } else {
        crab_git::url::RepositoryUrl::parse(url).map_err(CrabError::from)?
    };
    let canonical_url = format!("crab://{}/{}", parsed.bucket, parsed.repo_prefix);
    let inferred_storage_provider = scheme.as_deref().and_then(storage_provider_for_init_scheme);

    Ok(InitRemote {
        canonical_url,
        parsed: CrabUrl {
            bucket: parsed.bucket,
            repo_path: parsed.repo_prefix,
        },
        inferred_storage_provider,
    })
}

pub(crate) fn canonical_remote_url_and_storage_provider(
    url: &str,
) -> Result<(String, Option<StorageProvider>)> {
    if url.trim().to_ascii_lowercase().starts_with("file://") {
        return Ok((url.trim().to_owned(), None));
    }
    let remote = parse_init_remote(url)?;
    Ok((remote.canonical_url, remote.inferred_storage_provider))
}

fn storage_provider_for_init_scheme(scheme: &str) -> Option<StorageProvider> {
    if scheme.eq_ignore_ascii_case("crab") {
        None
    } else {
        StorageProvider::parse_config_value(scheme)
    }
}

fn select_init_storage_provider(
    explicit: Option<StorageProvider>,
    existing: Option<StorageProvider>,
    inferred: Option<StorageProvider>,
    input_url: &str,
) -> Result<Option<StorageProvider>> {
    let Some(inferred) = inferred else {
        return Ok(explicit.or(existing));
    };

    if let Some(explicit) = explicit
        && explicit.storage_provider_kind().is_some()
        && explicit != inferred
    {
        return Err(CrabError::Configuration {
            key: "storage-provider".into(),
            origin: format!(
                "{input_url} implies storage_provider = {:?}, but --storage-provider was {:?}",
                inferred.toml_value(),
                explicit.toml_value()
            ),
        });
    }

    Ok(Some(inferred))
}

/// Parse a storage backend name accepted by `crab init --storage-provider`.
pub fn parse_storage_provider_arg(value: &str) -> Result<StorageProvider> {
    let trimmed = value.trim();
    StorageProvider::parse_config_value(trimmed).ok_or_else(|| CrabError::Configuration {
        key: "storage-provider".into(),
        origin: format!(
            "unsupported storage provider {trimmed:?}; expected s3, gcs, azure, or auto"
        ),
    })
}

fn credential_discovery_url(url: &CrabUrl, provider: Option<&StorageProvider>) -> String {
    let provider = match provider {
        Some(StorageProvider::Auto) | None => storage_provider_from_env(),
        Some(provider) => Some(provider.clone()),
    };

    if let Some(scheme) = provider
        .as_ref()
        .and_then(StorageProvider::credential_discovery_scheme)
    {
        format!("{scheme}://{}/{}", url.bucket, url.repo_path)
    } else {
        format!("crab://{}/{}", url.bucket, url.repo_path)
    }
}

fn storage_provider_from_env() -> Option<StorageProvider> {
    let value = std::env::var("CRAB_STORAGE_PROVIDER").ok()?;
    StorageProvider::parse_config_value(&value)
}

/// Interactive URL prompt implementation.
///
/// Detects TTY, displays the canonical Crab remote URL shape, validates input,
/// and re-prompts up to 3 times on invalid input.
///
/// Returns the validated URL on success.
///
/// # Errors
///
/// Returns [`CrabError::Configuration`] if stdin is not a TTY, OutputMode is
/// machine-readable, or the user exhausts all attempts.
/// Returns [`CrabError::Io`] on terminal read failure.
pub fn prompt_init_url_interactive(mode: OutputMode) -> Result<String> {
    // Machine-output modes skip interactive prompting entirely.
    if mode.is_machine() {
        return Err(CrabError::Configuration {
            key: "url".into(),
            origin: "No URL provided and no crab.toml found. Usage: crab init <url>".into(),
        });
    }

    if !std::io::stdin().is_terminal() {
        return Err(CrabError::Configuration {
            key: "url".into(),
            origin: "No URL provided and no crab.toml found. Usage: crab init <url>".into(),
        });
    }

    let term = console::Term::stderr();

    eprintln!("No crab.toml found. Let's set up your repository.\n");
    eprintln!("Supported URL formats:");
    eprintln!("  crab://bucket/repo     (Crab Git remote)");
    eprintln!("  s3://bucket/repo       (initializes as crab://bucket/repo)");
    eprintln!("  gs://bucket/repo       (initializes as crab://bucket/repo)");
    eprintln!("  azure://container/repo (initializes as crab://container/repo)\n");

    for attempt in 0..3 {
        eprint!("Remote URL: ");
        let input = term.read_line().map_err(CrabError::Io)?;
        let url = input.trim();

        if is_valid_init_url(url) {
            return Ok(url.to_owned());
        }

        if attempt < 2 {
            eprintln!("Invalid URL format. Use crab://, s3://, gs://, gcs://, az://, or azure://.");
        }
    }

    Err(CrabError::Configuration {
        key: "url".into(),
        origin: "Invalid URL after 3 attempts. Usage: crab init <url>".into(),
    })
}

/// Returns true if the given URL is valid for `crab init`.
pub fn is_valid_init_url(url: &str) -> bool {
    parse_init_remote(url).is_ok()
}

#[cfg(test)]
#[path = "init_tests.rs"]
mod tests;
