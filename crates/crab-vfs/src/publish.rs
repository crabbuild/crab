//! Overlay publish helpers for writable VFS mounts.

use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crab_git::FilterKind;
use crab_staging::{StagingArea, StagingAreaReadOnly, StagingBatchId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::core::error::{CrabError, Result};
use crate::overlay::{OverlayRecord, OverlayStore};
use crate::resolver::OverlayKind;
use crate::snapshot::SnapshotStore;

const DELETIONS_MANIFEST: &str = ".crab-overlay-deletions";
const OVERLAY_RESET_DRAIN: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OverlayChangeKind {
    Create,
    Modify,
    Delete,
    Rename,
    Mkdir,
    Symlink,
}

impl std::fmt::Display for OverlayChangeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Create => write!(f, "create"),
            Self::Modify => write!(f, "modify"),
            Self::Delete => write!(f, "delete"),
            Self::Rename => write!(f, "rename"),
            Self::Mkdir => write!(f, "mkdir"),
            Self::Symlink => write!(f, "symlink"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub struct OverlayChange {
    pub path: String,
    pub kind: OverlayChangeKind,
    pub size_bytes: u64,
    pub mode: u32,
    pub has_backing_file: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub struct OverlayDiff {
    pub changes: Vec<OverlayChange>,
    pub estimated_upload_bytes: u64,
    pub deletion_count: u64,
}

#[derive(Debug, Clone)]
pub struct OverlayPaths {
    pub cache_dir: PathBuf,
    pub db_path: PathBuf,
    pub upper_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct OverlayCommitOptions {
    pub cache_dir: PathBuf,
    pub git_dir: PathBuf,
    pub ref_name: String,
    pub message: String,
    pub push: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub struct OverlayCommitResult {
    pub transaction_id: String,
    pub commit_oid: Option<String>,
    pub pushed: bool,
    pub overlay_cleaned: bool,
    pub diff: OverlayDiff,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct PublishTransaction {
    id: String,
    status: String,
    ref_name: String,
    base_oid: Option<String>,
    commit_oid: Option<String>,
    pushed: bool,
    error: Option<String>,
    #[serde(default)]
    overlay_fingerprint: Vec<String>,
    // Scope is recorded before commit creation; recovery may retire only these paths.
    published_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct PointerOverlayFile {
    filter: FilterKind,
    path: String,
    source_path: PathBuf,
    mode: u32,
}

#[derive(Debug)]
struct DirectPointerEntry {
    path: String,
    abs_path: PathBuf,
    file_hash: [u8; 32],
    size: u64,
    mode: u32,
    batch_id: StagingBatchId,
}

struct GitIndexEntry {
    path: String,
    mode: String,
    sha: String,
}

impl OverlayPaths {
    #[must_use]
    pub fn from_cache_dir(cache_dir: &Path) -> Self {
        Self {
            cache_dir: cache_dir.to_path_buf(),
            db_path: cache_dir.join("overlay.db"),
            upper_dir: cache_dir.join("overlay/upper"),
        }
    }
}

pub fn inspect_overlay(paths: &OverlayPaths) -> Result<OverlayDiff> {
    if !paths.db_path.exists() {
        return Ok(empty_diff());
    }

    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir)?;
    inspect_overlay_store(&store)
}

pub fn inspect_overlay_store(store: &OverlayStore) -> Result<OverlayDiff> {
    diff_from_store(store)
}

/// Export saved backing files while excluding live cache owners.
pub fn export_overlay(paths: &OverlayPaths, destination: &Path) -> Result<OverlayDiff> {
    // A starting helper must not adopt this cache while an offline copy owns it.
    let _cache = crate::clone_cache::MountCacheLock::acquire(&paths.cache_dir)?;
    let destination = prepare_export_destination(paths, destination, None)?;
    if !paths.db_path.exists() {
        return Ok(empty_diff());
    }
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir)?;
    export_overlay_store(&store, &destination, None)
}

pub(crate) fn export_overlay_store(
    store: &OverlayStore,
    destination: &Path,
    engine: Option<&crate::engine::VfsEngine>,
) -> Result<OverlayDiff> {
    let _freeze = store.freeze_writes()?;
    let all_records = store.records()?;
    let records = publishable_records(&all_records);
    let mut deletion_manifest = Vec::new();
    for record in &records {
        let kind = change_kind(record.kind);
        match kind {
            OverlayChangeKind::Delete => {
                deletion_manifest.push(record.path.clone());
            }
            OverlayChangeKind::Mkdir => {
                std::fs::create_dir_all(safe_join(destination, &record.path)?)?;
            }
            OverlayChangeKind::Symlink => {
                let Some(backing) = &record.backing_path else {
                    continue;
                };
                materialize_symlink(backing, &safe_join(destination, &record.path)?)?;
            }
            OverlayChangeKind::Create | OverlayChangeKind::Modify | OverlayChangeKind::Rename => {
                if is_metadata_base_rename(record) {
                    let Some(engine) = engine else {
                        return Err(CrabError::Internal(format!(
                            "overlay entry {} requires an active mount for export",
                            record.path
                        )));
                    };
                    export_from_engine(record, engine, destination)?;
                    continue;
                }
                let Some(backing) = &record.backing_path else {
                    continue;
                };
                let target = safe_join(destination, &record.path)?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(backing, &target)?;
                set_regular_permissions(&target, record.mode)?;
            }
        }
    }

    if !deletion_manifest.is_empty() {
        deletion_manifest.sort();
        let content = deletion_manifest.join("\n") + "\n";
        std::fs::write(destination.join(DELETIONS_MANIFEST), content)?;
    }

    Ok(diff_from_records(&records))
}

pub(crate) fn prepare_export_destination(
    paths: &OverlayPaths,
    destination: &Path,
    view_root: Option<&Path>,
) -> Result<PathBuf> {
    let name = destination
        .file_name()
        .ok_or_else(|| CrabError::Configuration {
            key: "export destination must name a new directory".into(),
            origin: "crab mount export".into(),
        })?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let destination = std::fs::canonicalize(parent.unwrap_or_else(|| Path::new(".")))?.join(name);
    for protected in [Some(paths.cache_dir.as_path()), view_root]
        .into_iter()
        .flatten()
    {
        let protected = std::fs::canonicalize(protected)?;
        if destination.starts_with(&protected) || protected.starts_with(&destination) {
            return Err(CrabError::Configuration {
                key: "export destination must be outside the mount and its cache".into(),
                origin: "crab mount export".into(),
            });
        }
    }
    // Never merge into an existing tree: a destination symlink could alias
    // unpublished backing bytes. Reject before taking any overlay freeze or
    // writing through the mounted view, whose callbacks need that same freeze.
    std::fs::create_dir(&destination)?;
    Ok(destination)
}

fn export_from_engine(
    record: &crate::overlay::OverlayRecord,
    engine: &crate::engine::VfsEngine,
    destination: &Path,
) -> Result<()> {
    use std::io::Write;

    let target = safe_join(destination, &record.path)?;
    let (mode, _, node_type, _) = engine.getattr(&record.path)?;
    if node_type == crate::snapshot::NodeType::Dir {
        std::fs::create_dir_all(&target)?;
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if node_type == crate::snapshot::NodeType::Symlink {
        return create_platform_symlink(&engine.symlink_target(&record.path)?, &target);
    }
    let runtime = tokio::runtime::Handle::current();
    let lease = engine.open_read(&record.path)?;
    // Per-window reads cannot retain an unpublished recipe across push/GC.
    // Keep its ready pin until the complete captured file has been copied.
    let _staged = runtime.block_on(lease.pin_staged_file())?;
    let mut output = std::fs::File::create(&target)?;
    let mut offset = 0;
    loop {
        let bytes = runtime.block_on(engine.read_at(&lease, offset, 1024 * 1024))?;
        if bytes.is_empty() {
            break;
        }
        output.write_all(&bytes)?;
        offset += bytes.len() as u64;
    }
    if lease.known_size().is_some_and(|size| size != offset) {
        return Err(CrabError::CorruptObject {
            path: record.path.clone(),
            reason: format!("exported {offset} bytes from a captured file of different size"),
        });
    }
    set_regular_permissions(&target, mode)
}

pub fn reset_overlay(paths: &OverlayPaths) -> Result<OverlayDiff> {
    if !paths.db_path.exists() {
        return Ok(empty_diff());
    }
    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir)?;
    reset_overlay_store(&store)
}

pub fn reset_overlay_store(store: &OverlayStore) -> Result<OverlayDiff> {
    let _freeze = store.freeze_writes()?;
    let diff = diff_from_store(store)?;
    std::thread::sleep(OVERLAY_RESET_DRAIN);
    store.clear()?;
    Ok(diff)
}

/// Commit offline overlay edits using the captured authority for snapshot installation.
/// Pass `None` only for a source with no native catalog; configured capture failures must propagate before this call.
pub fn commit_overlay(
    options: &OverlayCommitOptions,
    reader: Option<&crab_read::PointerReader>,
) -> Result<OverlayCommitResult> {
    let snapshot_path = options.cache_dir.join("snapshot.sqlite");
    let mut view = OfflineCommitView {
        snapshot: snapshot_path.exists().then_some(snapshot_path),
        reader,
    };
    commit_overlay_with_view(options, &mut view)
}

pub(crate) trait CommitView {
    fn head_oid(&self) -> Result<Option<String>>;
    fn install(
        &mut self,
        options: &OverlayCommitOptions,
        oid: &str,
        records: &[OverlayRecord],
    ) -> Result<()>;
}

struct OfflineCommitView<'a> {
    snapshot: Option<PathBuf>,
    reader: Option<&'a crab_read::PointerReader>,
}

impl CommitView for OfflineCommitView<'_> {
    fn head_oid(&self) -> Result<Option<String>> {
        self.snapshot
            .as_ref()
            .map(|path| SnapshotStore::open_existing(path)?.head_oid())
            .transpose()
            .map(Option::flatten)
    }

    fn install(
        &mut self,
        options: &OverlayCommitOptions,
        oid: &str,
        _records: &[OverlayRecord],
    ) -> Result<()> {
        if let Some(path) = &self.snapshot {
            let snapshot = SnapshotStore::open_or_create(path)?;
            snapshot.publish_generation_from_git(
                &options.git_dir,
                oid,
                &options.ref_name,
                self.reader,
            )?;
        }
        Ok(())
    }
}

pub(crate) fn commit_overlay_with_view(
    options: &OverlayCommitOptions,
    view: &mut dyn CommitView,
) -> Result<OverlayCommitResult> {
    let paths = OverlayPaths::from_cache_dir(&options.cache_dir);
    let transaction_id = transaction_id();
    if !paths.db_path.exists() {
        if options.push {
            let commit_oid = push_current_ref(options)?;
            view.install(options, &commit_oid, &[])?;
            return Ok(OverlayCommitResult {
                transaction_id,
                commit_oid: Some(commit_oid),
                pushed: true,
                overlay_cleaned: false,
                diff: empty_diff(),
            });
        }
        return Ok(OverlayCommitResult {
            transaction_id,
            commit_oid: None,
            pushed: false,
            overlay_cleaned: false,
            diff: empty_diff(),
        });
    }

    let store = OverlayStore::open(&paths.db_path, &paths.upper_dir)?;
    let _freeze = store.freeze_writes()?;
    let all_records = store.records()?;
    let records = publishable_records(&all_records);
    let diff = diff_from_records(&records);
    let mut transaction = PublishTransaction {
        id: transaction_id.clone(),
        status: "started".to_owned(),
        ref_name: options.ref_name.clone(),
        base_oid: view.head_oid()?,
        commit_oid: None,
        pushed: false,
        error: None,
        overlay_fingerprint: Vec::new(),
        published_paths: None,
    };
    let result = (|| {
        if records.is_empty() {
            let cleaned_ignored = if all_records.is_empty() {
                false
            } else {
                store.clear()?;
                true
            };
            if options.push {
                let commit_oid = push_current_ref(options).inspect_err(|error| {
                    set_transaction_status(&mut transaction, "failed");
                    transaction.error = Some(error.to_string());
                    let _ = write_transaction(&options.cache_dir, &transaction);
                })?;
                transaction.commit_oid = Some(commit_oid.clone());
                transaction.pushed = true;
                view.install(options, &commit_oid, &records)?;
                set_transaction_status(&mut transaction, "pushed_cleaned");
                write_transaction(&options.cache_dir, &transaction)?;
                return Ok(OverlayCommitResult {
                    transaction_id,
                    commit_oid: Some(commit_oid),
                    pushed: true,
                    overlay_cleaned: cleaned_ignored,
                    diff,
                });
            }
            set_transaction_status(&mut transaction, "empty");
            write_transaction(&options.cache_dir, &transaction)?;
            return Ok(OverlayCommitResult {
                transaction_id,
                commit_oid: None,
                pushed: false,
                overlay_cleaned: cleaned_ignored,
                diff,
            });
        }

        let current_oid = rev_parse(&options.git_dir, &options.ref_name)?;
        if let Some(result) =
            try_finalize_recorded_publish(options, &store, &current_oid, &records, view)?
        {
            return Ok(result);
        }
        if let Some(base_oid) = transaction.base_oid.as_deref()
            && current_oid != base_oid
        {
            transaction.error = Some(format!(
                "base ref moved from {base_oid} to {current_oid}; refresh or remount before committing overlay changes"
            ));
            set_transaction_status(&mut transaction, "failed");
            write_transaction(&options.cache_dir, &transaction)?;
            return Err(CrabError::Internal(
                transaction.error.clone().unwrap_or_default(),
            ));
        }

        write_transaction(&options.cache_dir, &transaction)?;
        let mut worktree = PublishWorktree::create(&options.git_dir)?;
        let base = transaction
            .base_oid
            .clone()
            .unwrap_or_else(|| options.ref_name.clone());
        run_git(
            Command::new("git")
                .arg("--git-dir")
                .arg(&options.git_dir)
                .args(["worktree", "add", "--detach", "--no-checkout"])
                .arg(worktree.path())
                .arg(&base),
            "git worktree add",
        )
        .inspect_err(|e| {
            set_transaction_status(&mut transaction, "failed");
            transaction.error = Some(e.to_string());
            let _ = write_transaction(&options.cache_dir, &transaction);
        })?;
        worktree.mark_registered();

        run_git(
            Command::new("git")
                .arg("-C")
                .arg(worktree.path())
                .args(["read-tree", &base]),
            "git read-tree",
        )?;

        ensure_git_commit_identity(worktree.path()).inspect_err(|e| {
            set_transaction_status(&mut transaction, "failed");
            transaction.error = Some(e.to_string());
            let _ = write_transaction(&options.cache_dir, &transaction);
        })?;

        let applied_base_renames = apply_metadata_base_renames(&records, worktree.path())?;
        materialize_git_policy_files(worktree.path())?;
        if overlay_changes_git_policy(&records) {
            let policy_records = records
                .iter()
                .filter(|record| is_git_policy_path(&record.path))
                .cloned()
                .collect::<Vec<_>>();
            apply_records(
                &policy_records,
                worktree.path(),
                &std::collections::HashSet::new(),
                &applied_base_renames,
            )?;
            let policy_records = select_committed_records(worktree.path(), &policy_records)?;
            run_git_add(worktree.path(), &policy_records, &[], &applied_base_renames)?;
        }
        let committed = select_committed_records(worktree.path(), &records)?;
        let published_paths = committed
            .iter()
            .map(|record| record.path.clone())
            .collect::<Vec<_>>();
        transaction.published_paths = Some(published_paths.clone());
        write_transaction(&options.cache_dir, &transaction)?;
        let diff = diff_from_records(&committed);
        if committed.is_empty() {
            let commit_oid = if options.push {
                let oid = push_current_ref(options)?;
                view.install(options, &oid, &[])?;
                Some(oid)
            } else {
                None
            };
            let overlay_cleaned = clear_committed_overlay(&store, &[])?;
            transaction.commit_oid.clone_from(&commit_oid);
            transaction.pushed = options.push;
            set_transaction_status(&mut transaction, "retained");
            write_transaction(&options.cache_dir, &transaction)?;
            return Ok(OverlayCommitResult {
                transaction_id,
                commit_oid,
                pushed: options.push,
                overlay_cleaned,
                diff,
            });
        }
        // Recovery acknowledges the same frozen mutation set, not an older
        // partial commit while newer pending writes remain unreported.
        transaction.overlay_fingerprint = overlay_records_fingerprint(&records, &published_paths)?;
        write_transaction(&options.cache_dir, &transaction)?;
        let records = committed;
        let pointer_files = pointer_overlay_files(&records, worktree.path())?;
        let skipped_pointer_paths = pointer_files
            .iter()
            .map(|file| file.path.clone())
            .collect::<std::collections::HashSet<_>>();

        if let Err(err) = apply_records(
            &records,
            worktree.path(),
            &skipped_pointer_paths,
            &applied_base_renames,
        ) {
            set_transaction_status(&mut transaction, "failed");
            transaction.error = Some(err.to_string());
            write_transaction(&options.cache_dir, &transaction)?;
            return Err(err);
        }

        run_git_add(
            worktree.path(),
            &records,
            &pointer_files,
            &applied_base_renames,
        )
        .inspect_err(|e| {
            set_transaction_status(&mut transaction, "failed");
            transaction.error = Some(e.to_string());
            let _ = write_transaction(&options.cache_dir, &transaction);
        })?;

        stage_lfs_overlay_files(&pointer_files, worktree.path(), &options.git_dir)?;

        if pointer_files
            .iter()
            .any(|file| file.filter == FilterKind::Crab)
        {
            let pointer_entries =
                stage_crab_overlay_files(&pointer_files, worktree.path(), &options.git_dir)
                    .inspect_err(|e| {
                        set_transaction_status(&mut transaction, "failed");
                        transaction.error = Some(e.to_string());
                        let _ = write_transaction(&options.cache_dir, &transaction);
                    })?;
            if let Err(error) =
                write_pointer_entries_to_git_index(worktree.path(), &pointer_entries)
            {
                if let Err(rollback_error) =
                    rollback_staged_pointer_entries(&options.git_dir, &pointer_entries)
                {
                    tracing::warn!(
                        error = %rollback_error,
                        "failed to roll back mount staging after Git index publication failed"
                    );
                }
                set_transaction_status(&mut transaction, "failed");
                transaction.error = Some(error.to_string());
                write_transaction(&options.cache_dir, &transaction)?;
                return Err(error);
            }
            if let Err(error) =
                mark_staged_pointer_entries_published(&options.git_dir, &pointer_entries)
            {
                if let Err(rollback_error) =
                    rollback_staged_pointer_entries(&options.git_dir, &pointer_entries)
                {
                    tracing::warn!(
                        error = %rollback_error,
                        "failed to roll back mount staging after batch publication failed"
                    );
                }
                set_transaction_status(&mut transaction, "failed");
                transaction.error = Some(error.to_string());
                write_transaction(&options.cache_dir, &transaction)?;
                return Err(error);
            }
        }

        let tree_oid = command_stdout(
            Command::new("git")
                .arg("-C")
                .arg(worktree.path())
                .arg("write-tree"),
            "git write-tree",
        )?;
        let base_tree = rev_parse(&options.git_dir, &format!("{base}^{{tree}}"))?;
        if tree_oid == base_tree {
            let error = CrabError::Internal("overlay has no publishable Git changes".into());
            set_transaction_status(&mut transaction, "failed");
            transaction.error = Some(error.to_string());
            write_transaction(&options.cache_dir, &transaction)?;
            return Err(error);
        }
        let commit_oid = command_stdout(
            Command::new("git")
                .arg("-C")
                .arg(worktree.path())
                .arg("commit-tree")
                .arg(&tree_oid)
                .arg("-p")
                .arg(&base)
                .arg("-m")
                .arg(&options.message),
            "git commit-tree",
        )
        .inspect_err(|e| {
            set_transaction_status(&mut transaction, "failed");
            transaction.error = Some(e.to_string());
            let _ = write_transaction(&options.cache_dir, &transaction);
        })?;
        transaction.commit_oid = Some(commit_oid.clone());
        set_transaction_status(&mut transaction, "created");
        write_transaction(&options.cache_dir, &transaction)?;

        if options.push {
            let refspec = format!("{commit_oid}:{}", options.ref_name);
            run_git(
                Command::new("git")
                    .arg("-C")
                    .arg(worktree.path())
                    .args(["push", "origin", &refspec]),
                "git push",
            )
            .inspect_err(|e| {
                set_transaction_status(&mut transaction, "failed");
                transaction.error = Some(e.to_string());
                let _ = write_transaction(&options.cache_dir, &transaction);
            })?;
            set_transaction_status(&mut transaction, "pushed");
            transaction.pushed = true;
            write_transaction(&options.cache_dir, &transaction)?;
        }

        update_published_ref(
            &options.git_dir,
            &options.ref_name,
            &commit_oid,
            transaction.base_oid.as_deref(),
            transaction.pushed,
        )
        .inspect_err(|e| {
            set_transaction_status(&mut transaction, "failed");
            transaction.error = Some(e.to_string());
            let _ = write_transaction(&options.cache_dir, &transaction);
        })?;

        if !transaction.pushed {
            set_transaction_status(&mut transaction, "committed");
            write_transaction(&options.cache_dir, &transaction)?;
        }

        let overlay_cleaned =
            finalize_committed_overlay(&store, options, &commit_oid, &records, view)?;
        let final_status = if transaction.pushed {
            "pushed_cleaned"
        } else {
            "committed_cleaned"
        };
        set_transaction_status(&mut transaction, final_status);
        write_transaction(&options.cache_dir, &transaction)?;

        Ok(OverlayCommitResult {
            transaction_id,
            commit_oid: Some(commit_oid),
            pushed: transaction.pushed,
            overlay_cleaned,
            diff,
        })
    })();
    if let Err(error) = &result {
        set_transaction_status(&mut transaction, "failed");
        transaction.error = Some(error.to_string());
        if let Err(write_error) = write_transaction(&options.cache_dir, &transaction) {
            tracing::warn!(
                error = %write_error,
                transaction_id = %transaction.id,
                "failed to record publish transaction failure"
            );
        }
    }
    result
}

fn push_current_ref(options: &OverlayCommitOptions) -> Result<String> {
    let commit_oid = rev_parse(&options.git_dir, &options.ref_name)?;
    let refspec = format!("{}:{}", options.ref_name, options.ref_name);
    run_git(
        Command::new("git")
            .arg("--git-dir")
            .arg(&options.git_dir)
            .args(["push", "origin", &refspec]),
        "git push",
    )?;
    Ok(commit_oid)
}

fn diff_from_store(store: &OverlayStore) -> Result<OverlayDiff> {
    let records = store.records()?;
    let records = publishable_records(&records);
    Ok(diff_from_records(&records))
}

fn empty_diff() -> OverlayDiff {
    OverlayDiff {
        changes: Vec::new(),
        estimated_upload_bytes: 0,
        deletion_count: 0,
    }
}

fn set_transaction_status(transaction: &mut PublishTransaction, status: &str) {
    status.clone_into(&mut transaction.status);
}

fn try_finalize_recorded_publish(
    options: &OverlayCommitOptions,
    store: &OverlayStore,
    current_oid: &str,
    records: &[OverlayRecord],
    view: &mut dyn CommitView,
) -> Result<Option<OverlayCommitResult>> {
    let cache_dir = &options.cache_dir;
    let mut transactions = read_publish_transactions(cache_dir)?;
    transactions.sort_by(|left, right| right.id.cmp(&left.id));
    for mut transaction in transactions {
        if transaction.ref_name != options.ref_name
            || transaction.commit_oid.as_deref() != Some(current_oid)
            || transaction.overlay_fingerprint.is_empty()
            || matches!(
                transaction.status.as_str(),
                "committed_cleaned" | "pushed_cleaned"
            )
        {
            continue;
        }
        let published_paths =
            transaction
                .published_paths
                .as_ref()
                .ok_or_else(|| CrabError::CorruptObject {
                    path: transaction.id.clone(),
                    reason: "recorded publication has no committed path scope".into(),
                })?;
        let scope = published_paths
            .iter()
            .collect::<std::collections::HashSet<_>>();
        let committed = records
            .iter()
            .filter(|record| scope.contains(&record.path))
            .cloned()
            .collect::<Vec<_>>();
        if committed.len() != scope.len()
            || overlay_records_fingerprint(records, published_paths)?
                != transaction.overlay_fingerprint
        {
            continue;
        }
        let overlay_cleaned =
            finalize_committed_overlay(store, options, current_oid, &committed, view)?;
        let final_status = if transaction.pushed {
            "pushed_cleaned"
        } else {
            "committed_cleaned"
        };
        set_transaction_status(&mut transaction, final_status);
        transaction.error = None;
        write_transaction(cache_dir, &transaction)?;
        return Ok(Some(OverlayCommitResult {
            transaction_id: transaction.id,
            commit_oid: Some(current_oid.to_owned()),
            pushed: transaction.pushed,
            overlay_cleaned,
            diff: diff_from_records(&committed),
        }));
    }
    Ok(None)
}

fn read_publish_transactions(cache_dir: &Path) -> Result<Vec<PublishTransaction>> {
    let dir = cache_dir.join("publish/transactions");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(CrabError::Io(err)),
    };

    let mut transactions = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let bytes = std::fs::read(&path)?;
        match serde_json::from_slice::<PublishTransaction>(&bytes) {
            Ok(transaction) => transactions.push(transaction),
            Err(err) => debug!(
                path = %path.display(),
                error = %err,
                "skipping unreadable publish transaction"
            ),
        }
    }
    Ok(transactions)
}

fn overlay_records_fingerprint(
    records: &[OverlayRecord],
    published_paths: &[String],
) -> Result<Vec<String>> {
    let mut entries = records
        .iter()
        .map(|record| {
            let backing = match &record.backing_path {
                Some(path) => format!("{}\0{}", path.display(), backing_file_fingerprint(path)?),
                None => String::new(),
            };
            Ok(format!(
                "{}\0{}\0{}\0{}\0{}\0{}\0{}",
                record.path,
                change_kind(record.kind),
                record.base_path.as_deref().unwrap_or_default(),
                record.mode,
                record.size,
                record.mtime_ns,
                backing
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    // Cleanup scope is part of the proof: changing a valid path list must not
    // redirect recovery to retire bytes that the recorded transaction excluded.
    entries.push(format!(
        "scope:{}",
        blake3::hash(&serde_json::to_vec(published_paths)?)
    ));
    entries.sort();
    Ok(entries)
}

fn backing_file_fingerprint(path: &Path) -> Result<String> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        // Directory records create namespace entries; apply_records copies each
        // tracked child separately. Their own fingerprints cover all byte data.
        return Ok("dir".into());
    }
    if !metadata.is_file() {
        return Err(CrabError::CorruptObject {
            path: path.display().to_string(),
            reason: "overlay backing is not a regular file".into(),
        });
    }
    // Retry may retire these bytes without staging them again. Size and mtime
    // cannot prove they still match the prior publication; hash under the freeze
    // lease so an interrupted metadata update cannot hide newer content.
    let mut hash = blake3::Hasher::new();
    hash.update_reader(std::fs::File::open(path)?)?;
    Ok(format!("file:{}:{}", metadata.len(), hash.finalize()))
}

fn diff_from_records(records: &[OverlayRecord]) -> OverlayDiff {
    let mut estimated_upload_bytes = 0u64;
    let mut deletion_count = 0u64;
    let mut changes = Vec::with_capacity(records.len());

    for record in records {
        if is_macos_appledouble_path(&record.path) {
            continue;
        }
        let kind = change_kind(record.kind);
        let has_backing_file = record
            .backing_path
            .as_ref()
            .is_some_and(|path| path.exists());
        if kind == OverlayChangeKind::Delete {
            deletion_count += 1;
        } else if matches!(
            kind,
            OverlayChangeKind::Create
                | OverlayChangeKind::Modify
                | OverlayChangeKind::Rename
                | OverlayChangeKind::Symlink
        ) && has_backing_file
        {
            estimated_upload_bytes = estimated_upload_bytes.saturating_add(record.size);
        }
        changes.push(OverlayChange {
            path: record.path.clone(),
            kind,
            size_bytes: record.size,
            mode: record.mode,
            has_backing_file,
        });
    }

    OverlayDiff {
        changes,
        estimated_upload_bytes,
        deletion_count,
    }
}

fn publishable_records(records: &[OverlayRecord]) -> Vec<OverlayRecord> {
    records
        .iter()
        .filter(|record| !is_macos_appledouble_path(&record.path))
        .cloned()
        .collect()
}

fn is_macos_appledouble_path(path: &str) -> bool {
    path.split('/')
        .any(|component| component.len() > 2 && component.starts_with("._"))
}

fn apply_records(
    records: &[crate::overlay::OverlayRecord],
    worktree: &Path,
    skipped_pointer_paths: &std::collections::HashSet<String>,
    applied_base_renames: &[AppliedBaseRename],
) -> Result<()> {
    for record in records {
        if is_applied_metadata_base_rename(record, applied_base_renames) {
            continue;
        }
        match change_kind(record.kind) {
            OverlayChangeKind::Delete => {
                let target = safe_join(worktree, &record.path)?;
                if target.is_dir() {
                    std::fs::remove_dir_all(target)?;
                } else if target.exists() {
                    std::fs::remove_file(target)?;
                }
            }
            OverlayChangeKind::Mkdir => {
                std::fs::create_dir_all(safe_join(worktree, &record.path)?)?;
            }
            OverlayChangeKind::Symlink => {
                let backing = record.backing_path.as_ref().ok_or_else(|| {
                    CrabError::Internal(format!(
                        "overlay entry {} has no backing file",
                        record.path
                    ))
                })?;
                materialize_symlink(backing, &safe_join(worktree, &record.path)?)?;
            }
            OverlayChangeKind::Create | OverlayChangeKind::Modify | OverlayChangeKind::Rename => {
                if skipped_pointer_paths.contains(&record.path)
                    && overlay_record_has_regular_backing(record)
                {
                    continue;
                }
                let backing = record.backing_path.as_ref().ok_or_else(|| {
                    CrabError::Internal(format!(
                        "overlay entry {} has no backing file",
                        record.path
                    ))
                })?;
                let target = safe_join(worktree, &record.path)?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(backing, &target)?;
                set_regular_permissions(&target, record.mode)?;
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct AppliedBaseRename {
    old_path: String,
    new_path: String,
}

fn apply_metadata_base_renames(
    records: &[crate::overlay::OverlayRecord],
    worktree: &Path,
) -> Result<Vec<AppliedBaseRename>> {
    let mut candidates = records
        .iter()
        .filter(|record| is_metadata_base_rename(record))
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        path_depth(&a.path)
            .cmp(&path_depth(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut applied = Vec::new();
    for record in candidates {
        if is_applied_metadata_base_rename(record, &applied) {
            continue;
        }
        let base_path = record.base_path.as_deref().ok_or_else(|| {
            CrabError::Internal(format!("metadata rename {} has no base path", record.path))
        })?;
        rename_git_index_subtree(worktree, base_path, &record.path)?;
        applied.push(AppliedBaseRename {
            old_path: base_path.to_owned(),
            new_path: record.path.clone(),
        });
    }
    Ok(applied)
}

fn rename_git_index_subtree(worktree: &Path, old_path: &str, new_path: &str) -> Result<()> {
    let source_entries = git_index_entries_under(worktree, old_path)?;
    let mut removed_paths = source_entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    removed_paths.extend(
        git_index_entries_under(worktree, new_path)?
            .into_iter()
            .map(|entry| entry.path),
    );
    remove_git_index_paths(worktree, &removed_paths)?;

    let moved_entries = source_entries
        .into_iter()
        .map(|entry| GitIndexEntry {
            path: replace_path_prefix(&entry.path, old_path, new_path),
            mode: entry.mode,
            sha: entry.sha,
        })
        .collect::<Vec<_>>();
    publish_git_index_entries(worktree, &moved_entries)
}

fn replace_path_prefix(path: &str, old_path: &str, new_path: &str) -> String {
    if path == old_path {
        return new_path.to_owned();
    }
    format!("{new_path}{}", &path[old_path.len()..])
}

fn git_index_entries_under(worktree: &Path, path: &str) -> Result<Vec<GitIndexEntry>> {
    let pathspec = format!(":(literal){path}");
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["ls-files", "-s", "-z", "--", &pathspec])
        .output()
        .map_err(CrabError::Io)?;
    if !output.status.success() {
        return Err(CrabError::Internal(format!(
            "git ls-files failed: {}",
            command_diagnostics(&output)
        )));
    }

    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(parse_git_index_entry)
        .collect()
}

fn parse_git_index_entry(entry: &[u8]) -> Result<GitIndexEntry> {
    let separator = entry
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(|| CrabError::Internal("git ls-files returned malformed index entry".into()))?;
    let metadata = &entry[..separator];
    let path = &entry[separator + 1..];
    let fields = metadata
        .split(|byte| *byte == b' ')
        .filter(|field| !field.is_empty())
        .collect::<Vec<_>>();
    if fields.len() != 3 || fields[2] != b"0" {
        return Err(CrabError::Internal(
            "git ls-files returned an unsupported staged index entry".into(),
        ));
    }
    Ok(GitIndexEntry {
        path: String::from_utf8(path.to_vec())
            .map_err(|error| CrabError::Internal(format!("git index path utf8: {error}")))?,
        mode: String::from_utf8(fields[0].to_vec())
            .map_err(|error| CrabError::Internal(format!("git index mode utf8: {error}")))?,
        sha: String::from_utf8(fields[1].to_vec())
            .map_err(|error| CrabError::Internal(format!("git index oid utf8: {error}")))?,
    })
}

fn remove_git_index_paths(worktree: &Path, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["update-index", "--force-remove", "-z", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(CrabError::Io)?;
    {
        use std::io::Write;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| CrabError::Internal("git update-index stdin missing".into()))?;
        for path in paths {
            stdin.write_all(path.as_bytes())?;
            stdin.write_all(b"\0")?;
        }
    }
    command_child_status(child, "git update-index --force-remove")
}

fn materialize_git_policy_files(worktree: &Path) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["ls-files", "-z"])
        .output()
        .map_err(CrabError::Io)?;
    if !output.status.success() {
        return Err(CrabError::Internal(format!(
            "git ls-files failed: {}",
            command_diagnostics(&output)
        )));
    }
    let paths = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| {
            path.rsplit(|byte| *byte == b'/')
                .next()
                .is_some_and(|name| name == b".gitignore" || name == b".gitattributes")
        })
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return Ok(());
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["checkout-index", "--force", "-z", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(CrabError::Io)?;
    {
        use std::io::Write;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| CrabError::Internal("git checkout-index stdin missing".into()))?;
        for path in paths {
            stdin.write_all(path)?;
            stdin.write_all(b"\0")?;
        }
    }
    command_child_status(child, "git checkout-index policy files")
}

fn is_metadata_base_rename(record: &crate::overlay::OverlayRecord) -> bool {
    change_kind(record.kind) == OverlayChangeKind::Rename
        && record.backing_path.is_none()
        && record.base_path.is_some()
}

fn is_applied_metadata_base_rename(
    record: &crate::overlay::OverlayRecord,
    applied: &[AppliedBaseRename],
) -> bool {
    applied.iter().any(|rename| {
        record.base_path.as_deref().is_some_and(|base_path| {
            path_is_at_or_under(&record.path, &rename.new_path)
                && path_is_at_or_under(base_path, &rename.old_path)
        }) || (change_kind(record.kind) == OverlayChangeKind::Delete
            && path_is_at_or_under(&record.path, &rename.old_path))
    })
}

fn path_depth(path: &str) -> usize {
    path.split('/').filter(|part| !part.is_empty()).count()
}

fn path_is_at_or_under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn materialize_symlink(backing: &Path, target: &Path) -> Result<()> {
    let link_target = std::fs::read_to_string(backing)?;
    remove_existing_path(target)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    create_platform_symlink(&link_target, target)
}

fn remove_existing_path(path: &Path) -> Result<()> {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_regular_permissions(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_regular_permissions(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn create_platform_symlink(link_target: &str, path: &Path) -> Result<()> {
    std::os::unix::fs::symlink(link_target, path)?;
    Ok(())
}

#[cfg(not(unix))]
fn create_platform_symlink(_link_target: &str, _path: &Path) -> Result<()> {
    Err(CrabError::Configuration {
        key: "symlink publish is unsupported on this platform".into(),
        origin: "crab mount commit".into(),
    })
}

fn select_committed_records(
    worktree: &Path,
    records: &[OverlayRecord],
) -> Result<Vec<OverlayRecord>> {
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let paths: std::collections::BTreeSet<_> = records
        .iter()
        .filter(|record| record.kind != OverlayKind::Mkdir)
        .map(|record| record.path.clone())
        .collect();
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let ignored = git_ignored_paths(worktree, &paths)?;
    let mut committed = records
        .iter()
        .filter(|record| {
            record.kind != OverlayKind::Mkdir
                && (record.kind == OverlayKind::Delete || !ignored.contains(&record.path))
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut directories = std::collections::HashSet::new();
    for record in &committed {
        if record.kind == OverlayKind::Delete {
            continue;
        }
        let mut path = record.path.as_str();
        while let Some((parent, _)) = path.rsplit_once('/') {
            directories.insert(parent.to_owned());
            path = parent;
        }
    }
    // Git cannot publish empty directories. Keep their overlay rows, including
    // parents whose only children are ignored, so those namespaces survive remount.
    committed.extend(
        records
            .iter()
            .filter(|record| {
                record.kind == OverlayKind::Mkdir && directories.contains(&record.path)
            })
            .cloned(),
    );
    committed.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(committed)
}

fn pointer_overlay_files(
    records: &[crate::overlay::OverlayRecord],
    worktree: &Path,
) -> Result<Vec<PointerOverlayFile>> {
    let candidates = records
        .iter()
        .filter(|record| overlay_record_has_regular_backing(record))
        .collect::<Vec<_>>();
    let candidate_paths = candidates
        .iter()
        .map(|record| record.path.clone())
        .collect::<Vec<_>>();
    let filters = git_pointer_filters(worktree, &candidate_paths)?;
    let mut files = Vec::new();
    for record in candidates {
        let Some(&filter) = filters.get(&record.path) else {
            continue;
        };
        let source_path = record.backing_path.clone().ok_or_else(|| {
            CrabError::Internal(format!("overlay entry {} has no backing file", record.path))
        })?;
        files.push(PointerOverlayFile {
            filter,
            path: record.path.clone(),
            source_path,
            mode: record.mode,
        });
    }
    Ok(files)
}

fn overlay_changes_git_policy(records: &[crate::overlay::OverlayRecord]) -> bool {
    records.iter().any(|record| {
        is_git_policy_path(&record.path)
            || record.base_path.as_deref().is_some_and(is_git_policy_path)
    })
}

fn is_git_policy_path(path: &str) -> bool {
    matches!(
        path.rsplit('/').next(),
        Some(".gitattributes" | ".gitignore")
    )
}

fn git_pointer_filters(
    worktree: &Path,
    paths: &[String],
) -> Result<std::collections::HashMap<String, FilterKind>> {
    if paths.is_empty() {
        return Ok(std::collections::HashMap::new());
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["check-attr", "--cached", "-z", "--stdin", "filter"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(CrabError::Io)?;

    {
        use std::io::Write;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| CrabError::Internal("git check-attr stdin missing".into()))?;
        for path in paths {
            stdin.write_all(path.as_bytes())?;
            stdin.write_all(b"\0")?;
        }
    }

    let output = child.wait_with_output().map_err(CrabError::Io)?;
    if !output.status.success() {
        return Err(CrabError::Internal(format!(
            "git check-attr failed: {}",
            command_diagnostics(&output)
        )));
    }

    let fields = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .collect::<Vec<_>>();
    if fields.len() % 3 != 0 {
        return Err(CrabError::Internal(
            "git check-attr returned malformed output".into(),
        ));
    }

    let mut filters = std::collections::HashMap::new();
    for chunk in fields.chunks(3) {
        let filter = match (chunk[1], chunk[2]) {
            (b"filter", b"crab") => FilterKind::Crab,
            (b"filter", b"lfs") => FilterKind::Lfs,
            _ => continue,
        };
        let path = std::str::from_utf8(chunk[0])
            .map_err(|e| CrabError::Internal(format!("git check-attr path utf8: {e}")))?;
        filters.insert(path.to_owned(), filter);
    }
    Ok(filters)
}

fn overlay_record_has_regular_backing(record: &crate::overlay::OverlayRecord) -> bool {
    if record.backing_path.is_none() {
        return false;
    }
    if !matches!(
        change_kind(record.kind),
        OverlayChangeKind::Create | OverlayChangeKind::Modify | OverlayChangeKind::Rename
    ) {
        return false;
    }

    let file_type = record.mode & 0o170_000;
    file_type == 0 || file_type == 0o100_000
}

fn run_git_add(
    worktree: &Path,
    records: &[OverlayRecord],
    pointer_files: &[PointerOverlayFile],
    applied_base_renames: &[AppliedBaseRename],
) -> Result<()> {
    let pointer_paths = pointer_files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut paths = std::collections::BTreeSet::new();
    for record in records {
        if is_applied_metadata_base_rename(record, applied_base_renames) {
            continue;
        }
        if !pointer_paths.contains(record.path.as_str()) {
            paths.insert(record.path.clone());
        }
        if let Some(base_path) = record.base_path.as_deref()
            && base_path != record.path
        {
            paths.insert(base_path.to_owned());
        }
    }
    if paths.is_empty() {
        return Ok(());
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(CrabError::Io)?;

    {
        use std::io::Write;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| CrabError::Internal("git add stdin missing".into()))?;
        for path in paths {
            stdin.write_all(b":(literal)")?;
            stdin.write_all(path.as_bytes())?;
            stdin.write_all(b"\0")?;
        }
    }

    let output = child.wait_with_output().map_err(CrabError::Io)?;
    if output.status.success() {
        return Ok(());
    }
    Err(CrabError::Internal(format!(
        "git add failed: {}",
        command_diagnostics(&output)
    )))
}

fn git_ignored_paths(
    worktree: &Path,
    paths: &std::collections::BTreeSet<String>,
) -> Result<std::collections::HashSet<String>> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(CrabError::Io)?;
    {
        use std::io::Write;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| CrabError::Internal("git check-ignore stdin missing".into()))?;
        for path in paths {
            stdin.write_all(path.as_bytes())?;
            stdin.write_all(b"\0")?;
        }
    }
    let output = child.wait_with_output().map_err(CrabError::Io)?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(CrabError::Internal(format!(
            "git check-ignore failed: {}",
            command_diagnostics(&output)
        )));
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            String::from_utf8(path.to_vec())
                .map_err(|error| CrabError::Internal(format!("git ignored path utf8: {error}")))
        })
        .collect()
}

fn stage_lfs_overlay_files(
    files: &[PointerOverlayFile],
    worktree: &Path,
    git_dir: &Path,
) -> Result<()> {
    let files = files
        .iter()
        .filter(|file| file.filter == FilterKind::Lfs)
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(());
    }
    let extensions = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args([
            "config",
            "--includes",
            "--null",
            "--get-regexp",
            "^lfs\\.extension\\.",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()?;
    if extensions.status.success() {
        return Err(CrabError::Configuration {
            key: "Git LFS extensions require smudge support in VFS".into(),
            origin: "mount publication".into(),
        });
    }
    if extensions.status.code() != Some(1) {
        return Err(CrabError::Internal(format!(
            "Git LFS extension lookup failed: {}",
            command_diagnostics(&extensions)
        )));
    }
    let storage = crab_lfs::local::storage_from_git(git_dir)?;
    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        let mut source = std::fs::File::open(&file.source_path)?;
        let mut writer = crab_lfs::local::ObjectWriter::new(&storage)?;
        std::io::copy(&mut source, &mut writer)?;
        let staged = writer.finish()?;
        let pointer = crab_git::LfsPointer {
            oid: *staged.oid(),
            size: staged.size(),
            extensions: Vec::new(),
        };
        // Publish the local payload before its Git pointer. Failed commits retain
        // content-addressed bytes for retry, as the normal clean path does.
        staged.install(&storage)?;
        entries.push(GitIndexEntry {
            path: file.path.clone(),
            mode: git_index_mode(file.mode, &file.source_path).into(),
            sha: write_pointer_blob(worktree, &pointer.serialize())?,
        });
    }
    publish_git_index_entries(worktree, &entries)
}

fn stage_crab_overlay_files(
    files: &[PointerOverlayFile],
    worktree: &Path,
    git_dir: &Path,
) -> Result<Vec<DirectPointerEntry>> {
    let files = files
        .iter()
        .filter(|file| file.filter == FilterKind::Crab)
        .cloned()
        .collect::<Vec<_>>();
    let worktree = worktree.to_path_buf();
    let staging_root = crate::repository::staging_root_for_git_dir(git_dir)?;
    block_on_publish_runtime(async move {
        let staging = StagingArea::open_blocking_default(staging_root.clone())
            .await
            .map_err(CrabError::from)?;
        let mut entries = Vec::with_capacity(files.len());
        let cancel = CancellationToken::new();

        let stage_result = Box::pin(async {
            for file in &files {
                let result = Box::pin(crab_staging::stream::stage_file_streaming_as(
                    &file.source_path,
                    &worktree,
                    Path::new(&file.path),
                    &staging,
                    crab_staging::stream::StreamStageProgress::default(),
                    &cancel,
                ))
                .await?;
                entries.push(DirectPointerEntry {
                    path: file.path.clone(),
                    abs_path: file.source_path.clone(),
                    file_hash: result.file_hash,
                    size: result.size,
                    mode: file.mode,
                    batch_id: result.batch_id,
                });
            }
            Ok(())
        })
        .await;

        if let Err(err) = stage_result {
            for entry in &entries {
                if let Err(rollback_error) = staging.rollback_batch(&entry.batch_id) {
                    tracing::warn!(
                        error = %rollback_error,
                        "failed to roll back earlier mount staging batch"
                    );
                }
            }
            let _ = staging.close().await;
            return Err(err);
        }

        if let Err(error) = staging.close().await {
            if let Ok(staging) = StagingAreaReadOnly::open(staging_root).await {
                for entry in &entries {
                    if let Err(rollback_error) = staging.rollback_batch(&entry.batch_id).await {
                        tracing::warn!(
                            error = %rollback_error,
                            "failed to roll back mount staging after close failed"
                        );
                    }
                }
            }
            return Err(CrabError::from(error));
        }
        Ok(entries)
    })
}

fn mark_staged_pointer_entries_published(
    git_dir: &Path,
    entries: &[DirectPointerEntry],
) -> Result<()> {
    let staging_root = crate::repository::staging_root_for_git_dir(git_dir)?;
    let batch_ids = entries
        .iter()
        .map(|entry| entry.batch_id.clone())
        .collect::<Vec<_>>();
    block_on_publish_runtime(async move {
        let staging = StagingAreaReadOnly::open(staging_root)
            .await
            .map_err(CrabError::from)?;
        for batch_id in &batch_ids {
            staging
                .mark_batch_history_published(batch_id)
                .map_err(CrabError::from)?;
        }
        Ok(())
    })
}

fn rollback_staged_pointer_entries(git_dir: &Path, entries: &[DirectPointerEntry]) -> Result<()> {
    let staging_root = crate::repository::staging_root_for_git_dir(git_dir)?;
    let batch_ids = entries
        .iter()
        .map(|entry| entry.batch_id.clone())
        .collect::<Vec<_>>();
    block_on_publish_runtime(async move {
        let staging = StagingAreaReadOnly::open(staging_root)
            .await
            .map_err(CrabError::from)?;
        for batch_id in &batch_ids {
            staging
                .rollback_batch(batch_id)
                .await
                .map_err(CrabError::from)?;
        }
        Ok(())
    })
}

fn block_on_publish_runtime<F, T>(future: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>> + Send,
    T: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    let rt = tokio::runtime::Runtime::new()
                        .map_err(|e| CrabError::Internal(format!("tokio: {e}")))?;
                    rt.block_on(future)
                })
                .join()
                .map_err(|_| CrabError::Internal("publish runtime thread panicked".into()))?
        })
    } else {
        let rt = tokio::runtime::Runtime::new()
            .map_err(|e| CrabError::Internal(format!("tokio: {e}")))?;
        rt.block_on(future)
    }
}

fn write_pointer_entries_to_git_index(
    worktree: &Path,
    entries: &[DirectPointerEntry],
) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }

    // This repository-only boundary has no resolved storage identity. Using
    // process-global hints could attach a shard from another bucket or managed
    // view, so mount publication takes the advisory miss path.
    let shard_hints = crab_cache::ShardHintCache::new();

    let mut index_entries = Vec::with_capacity(entries.len());
    for entry in entries {
        let pointer = shard_hints.pointer_for(entry.file_hash, entry.size);
        let payload = pointer.serialize();
        let sha = write_pointer_blob(worktree, &payload)?;
        index_entries.push(GitIndexEntry {
            path: entry.path.clone(),
            mode: git_index_mode(entry.mode, &entry.abs_path).to_owned(),
            sha,
        });
    }

    publish_git_index_entries(worktree, &index_entries)
}

fn write_pointer_blob(worktree: &Path, payload: &[u8]) -> Result<String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(CrabError::Io)?;

    {
        use std::io::Write;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| CrabError::Internal("git hash-object stdin missing".into()))?;
        stdin.write_all(payload)?;
    }

    command_child_stdout(child, "git hash-object")
}

fn publish_git_index_entries(worktree: &Path, entries: &[GitIndexEntry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .arg("update-index")
        .arg("--add")
        .arg("--replace")
        .arg("-z")
        .arg("--index-info")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(CrabError::Io)?;

    {
        use std::io::Write;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| CrabError::Internal("git update-index stdin missing".into()))?;
        for entry in entries {
            stdin.write_all(entry.mode.as_bytes())?;
            stdin.write_all(b" ")?;
            stdin.write_all(entry.sha.as_bytes())?;
            stdin.write_all(b"\t")?;
            stdin.write_all(entry.path.as_bytes())?;
            stdin.write_all(b"\0")?;
        }
    }

    command_child_status(child, "git update-index")
}

fn git_index_mode(mode: u32, abs_path: &Path) -> &'static str {
    if mode & 0o111 != 0 || worktree_file_is_executable(abs_path) {
        "100755"
    } else {
        "100644"
    }
}

#[cfg(unix)]
fn worktree_file_is_executable(abs_path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(abs_path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn worktree_file_is_executable(_abs_path: &Path) -> bool {
    false
}

fn finalize_committed_overlay(
    store: &OverlayStore,
    options: &OverlayCommitOptions,
    commit_oid: &str,
    records: &[OverlayRecord],
    view: &mut dyn CommitView,
) -> Result<bool> {
    // Only committed incarnations may acquire publication bindings. Retained
    // files still own their backing paths and must never be adopted as Git data.
    view.install(options, commit_oid, records)?;
    clear_committed_overlay(store, records)
}

fn clear_committed_overlay(store: &OverlayStore, records: &[OverlayRecord]) -> Result<bool> {
    let committed = records
        .iter()
        .map(|record| record.path.as_str())
        .collect::<std::collections::HashSet<_>>();
    let retired = store
        .records()?
        .into_iter()
        .filter(|record| {
            committed.contains(record.path.as_str()) || is_macos_appledouble_path(&record.path)
        })
        .map(|record| record.path)
        .collect();
    store.clear_paths(&retired)?;
    Ok(store.dirty_count()? == 0)
}

fn change_kind(kind: OverlayKind) -> OverlayChangeKind {
    match kind {
        OverlayKind::Create => OverlayChangeKind::Create,
        OverlayKind::Modify => OverlayChangeKind::Modify,
        OverlayKind::Delete => OverlayChangeKind::Delete,
        OverlayKind::Rename => OverlayChangeKind::Rename,
        OverlayKind::Mkdir => OverlayChangeKind::Mkdir,
        OverlayKind::Symlink => OverlayChangeKind::Symlink,
    }
}

fn safe_join(root: &Path, rel: &str) -> Result<PathBuf> {
    let rel_path = Path::new(rel);
    let mut out = root.to_path_buf();
    for component in rel_path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CrabError::Forbidden {
                    path: format!("unsafe overlay path: {rel}"),
                });
            }
        }
    }
    Ok(out)
}

fn rev_parse(git_dir: &Path, rev: &str) -> Result<String> {
    command_stdout(
        Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["rev-parse", rev]),
        "git rev-parse",
    )
}

fn update_published_ref(
    git_dir: &Path,
    ref_name: &str,
    commit_oid: &str,
    expected_old_oid: Option<&str>,
    pushed: bool,
) -> Result<()> {
    let mut update_ref = Command::new("git");
    update_ref
        .arg("--git-dir")
        .arg(git_dir)
        .args(["update-ref", ref_name, commit_oid]);
    if let Some(old_oid) = expected_old_oid {
        update_ref.arg(old_oid);
    }

    match run_git(&mut update_ref, "git update-ref") {
        Ok(()) => Ok(()),
        Err(err) if pushed && expected_old_oid.is_some() => {
            debug!(
                ref_name,
                commit_oid,
                error = %err,
                "local ref moved after successful overlay push; aligning with pushed commit"
            );
            run_git(
                Command::new("git").arg("--git-dir").arg(git_dir).args([
                    "update-ref",
                    ref_name,
                    commit_oid,
                ]),
                "git update-ref",
            )
        }
        Err(err) => Err(err),
    }
}

fn ensure_git_commit_identity(worktree: &Path) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["var", "GIT_AUTHOR_IDENT"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(CrabError::Io)?;

    if output.status.success() {
        return Ok(());
    }

    Err(CrabError::Configuration {
        key: "set git config user.name and user.email before crab mount commit".to_owned(),
        origin: format!("git author identity ({})", command_diagnostics(&output)),
    })
}

fn run_git(command: &mut Command, label: &str) -> Result<()> {
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(CrabError::Io)?;
    if output.status.success() {
        return Ok(());
    }
    Err(CrabError::Internal(format!(
        "{label} failed: {}",
        command_diagnostics(&output)
    )))
}

fn command_stdout(command: &mut Command, label: &str) -> Result<String> {
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(CrabError::Io)?;
    if !output.status.success() {
        return Err(CrabError::Internal(format!(
            "{label} failed: {}",
            command_diagnostics(&output)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn command_child_status(child: std::process::Child, label: &str) -> Result<()> {
    let output = child.wait_with_output().map_err(CrabError::Io)?;
    if output.status.success() {
        return Ok(());
    }
    Err(CrabError::Internal(format!(
        "{label} failed: {}",
        command_diagnostics(&output)
    )))
}

fn command_child_stdout(child: std::process::Child, label: &str) -> Result<String> {
    let output = child.wait_with_output().map_err(CrabError::Io)?;
    if !output.status.success() {
        return Err(CrabError::Internal(format!(
            "{label} failed: {}",
            command_diagnostics(&output)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn command_diagnostics(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = format!("{}{}", stderr.trim(), stdout.trim());
    if combined.is_empty() {
        format!("exit status {}", output.status)
    } else {
        combined
    }
}

fn transaction_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("publish-{millis}")
}

fn write_transaction(cache_dir: &Path, transaction: &PublishTransaction) -> Result<()> {
    let dir = cache_dir.join("publish/transactions");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", transaction.id));
    let bytes = serde_json::to_vec_pretty(transaction)
        .map_err(|e| CrabError::Internal(format!("publish transaction json: {e}")))?;
    std::fs::write(path, bytes)?;
    Ok(())
}

struct PublishWorktree {
    git_dir: PathBuf,
    _root: tempfile::TempDir,
    path: PathBuf,
    registered: bool,
}

impl PublishWorktree {
    fn create(git_dir: &Path) -> Result<Self> {
        let root = tempfile::tempdir()?;
        Ok(Self {
            git_dir: git_dir.to_path_buf(),
            path: root.path().join("worktree"),
            _root: root,
            registered: false,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn mark_registered(&mut self) {
        self.registered = true;
    }
}

impl Drop for PublishWorktree {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        let _ = Command::new("git")
            .arg("--git-dir")
            .arg(&self.git_dir)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .stdin(std::process::Stdio::null())
            .output();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;
    use crate::engine::{BaseRenameEntry, OverlayWriter};
    use crab_types::pointer::Pointer;
    use crab_xet::hash::MerkleHash;

    fn temp_overlay() -> (tempfile::TempDir, OverlayPaths, OverlayStore) {
        let dir = tempfile::tempdir().unwrap();
        let paths = OverlayPaths::from_cache_dir(&dir.path().join("cache"));
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        (dir, paths, store)
    }

    #[test]
    fn inspect_overlay_reports_all_change_kinds_and_estimated_upload() {
        let (_dir, paths, store) = temp_overlay();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"new").unwrap();
        store.mkdir("dir", 0o040_755).unwrap();
        store.remove("gone.txt").unwrap();

        let diff = inspect_overlay(&paths).unwrap();
        assert_eq!(diff.changes.len(), 3);
        assert_eq!(diff.estimated_upload_bytes, 3);
        assert_eq!(diff.deletion_count, 1);
    }

    #[test]
    fn inspect_and_export_overlay_ignore_macos_appledouble_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"new").unwrap();
        store.create_file("._new.txt", 0o100_644).unwrap();
        store.write_file("._new.txt", 0, b"sidecar").unwrap();
        store.create_file("nested/._other.txt", 0o100_644).unwrap();
        store
            .write_file("nested/._other.txt", 0, b"sidecar")
            .unwrap();

        let diff = inspect_overlay(&paths).unwrap();
        assert_eq!(diff.changes.len(), 1);
        assert_eq!(diff.changes[0].path, "new.txt");
        assert_eq!(diff.estimated_upload_bytes, 3);

        let export_dir = dir.path().join("export");
        let exported = export_overlay(&paths, &export_dir).unwrap();
        assert_eq!(exported.changes.len(), 1);
        assert_eq!(
            std::fs::read_to_string(export_dir.join("new.txt")).unwrap(),
            "new"
        );
        assert!(!export_dir.join("._new.txt").exists());
        assert!(!export_dir.join("nested/._other.txt").exists());
    }

    #[test]
    fn offline_export_rejects_a_cache_owned_by_a_live_helper() {
        let (root, paths, _store) = temp_overlay();
        let _owner = crate::clone_cache::MountCacheLock::acquire(&paths.cache_dir).unwrap();
        let destination = root.path().join("review");
        let result = export_overlay(&paths, &destination);
        assert!(result.is_err());
        assert!(!destination.exists());
    }

    #[test]
    fn export_overlay_rejects_its_own_backing_directory() {
        let (_dir, paths, store) = temp_overlay();
        store.create_file("retained.txt", 0o100_644).unwrap();
        store
            .write_file("retained.txt", 0, b"unpublished bytes")
            .unwrap();

        let result = export_overlay(&paths, &paths.upper_dir);

        assert_eq!(
            std::fs::read(paths.upper_dir.join("retained.txt")).unwrap(),
            b"unpublished bytes"
        );
        assert!(
            result.is_err(),
            "export must reject its own source directory"
        );
    }

    #[test]
    fn export_destination_rejects_a_path_in_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let paths = OverlayPaths::from_cache_dir(&dir.path().join("cache"));
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("retained.txt", 0o100_644).unwrap();
        store
            .write_file("retained.txt", 0, b"unpublished bytes")
            .unwrap();
        let view = dir.path().join("view");
        std::fs::create_dir(&view).unwrap();
        let destination = view.join("export");

        let result = prepare_export_destination(&paths, &destination, Some(&view));

        assert!(
            !destination.exists(),
            "rejection must precede writes into the mounted view"
        );
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn export_overlay_rejects_symlink_aliases_without_mutating_sources() {
        let dir = tempfile::tempdir().unwrap();
        let paths = OverlayPaths::from_cache_dir(&dir.path().join("cache"));
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("retained.txt", 0o100_644).unwrap();
        store
            .write_file("retained.txt", 0, b"unpublished bytes")
            .unwrap();
        let alias = dir.path().join("cache-alias");
        std::os::unix::fs::symlink(&paths.cache_dir, &alias).unwrap();
        let existing = dir.path().join("existing");
        std::fs::create_dir(&existing).unwrap();
        std::os::unix::fs::symlink(
            paths.upper_dir.join("retained.txt"),
            existing.join("retained.txt"),
        )
        .unwrap();

        for destination in [alias.join("export"), existing] {
            assert!(export_overlay(&paths, &destination).is_err());
            assert_eq!(
                std::fs::read(paths.upper_dir.join("retained.txt")).unwrap(),
                b"unpublished bytes"
            );
        }
        assert!(!paths.cache_dir.join("export").exists());
    }

    #[test]
    fn export_overlay_copies_backing_files_and_deletion_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("nested/new.txt", 0o100_644).unwrap();
        store.write_file("nested/new.txt", 0, b"new").unwrap();
        store.remove("gone.txt").unwrap();

        let export_dir = dir.path().join("export");
        let diff = export_overlay(&paths, &export_dir).unwrap();

        assert_eq!(diff.changes.len(), 2);
        assert_eq!(
            std::fs::read_to_string(export_dir.join("nested/new.txt")).unwrap(),
            "new"
        );
        assert_eq!(
            std::fs::read_to_string(export_dir.join(DELETIONS_MANIFEST)).unwrap(),
            "gone.txt\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn export_overlay_preserves_symlink_entries() {
        let dir = tempfile::tempdir().unwrap();
        let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store
            .create_symlink("nested/link.txt", "../target.txt", 0o777)
            .unwrap();

        let export_dir = dir.path().join("export");
        let diff = export_overlay(&paths, &export_dir).unwrap();

        assert_eq!(diff.changes.len(), 1);
        assert_eq!(diff.changes[0].kind, OverlayChangeKind::Symlink);
        assert_eq!(
            std::fs::read_link(export_dir.join("nested/link.txt")).unwrap(),
            PathBuf::from("../target.txt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn export_overlay_preserves_executable_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let paths = OverlayPaths::from_cache_dir(dir.path().join("cache").as_path());
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("bin/tool", 0o100_755).unwrap();
        store.write_file("bin/tool", 0, b"#!/bin/sh\n").unwrap();

        let export_dir = dir.path().join("export");
        let diff = export_overlay(&paths, &export_dir).unwrap();

        assert_eq!(diff.changes.len(), 1);
        assert_eq!(
            std::fs::metadata(export_dir.join("bin/tool"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }

    #[test]
    fn reset_overlay_clears_entries_and_upper_dir() {
        let (_dir, paths, store) = temp_overlay();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"new").unwrap();

        let diff = reset_overlay(&paths).unwrap();

        assert_eq!(diff.changes.len(), 1);
        assert!(paths.db_path.exists());
        assert!(paths.upper_dir.exists());
        assert_eq!(store.dirty_count().unwrap(), 0);
        assert!(!paths.upper_dir.join("new.txt").exists());
    }

    #[test]
    fn reset_overlay_clears_an_open_store_view() {
        let (_dir, paths, live_store) = temp_overlay();
        live_store.create_file("new.txt", 0o100_644).unwrap();
        live_store.write_file("new.txt", 0, b"new").unwrap();
        live_store.remove("gone.txt").unwrap();

        let diff = reset_overlay(&paths).unwrap();

        assert_eq!(diff.changes.len(), 2);
        assert_eq!(live_store.dirty_count().unwrap(), 0);
        assert!(live_store.get("new.txt").is_none());
        assert!(live_store.get("gone.txt").is_none());
        assert!(!paths.upper_dir.join("new.txt").exists());
    }

    #[test]
    fn frozen_overlay_rejects_writes_until_guard_drops() {
        let (_dir, _paths, store) = temp_overlay();

        {
            let _freeze = store.freeze_writes().unwrap();
            let err = store.create_file("new.txt", 0o100_644).unwrap_err();
            assert!(matches!(err, CrabError::Forbidden { .. }));
        }

        store.create_file("new.txt", 0o100_644).unwrap();
    }

    #[test]
    fn apply_records_skips_precomputed_crab_overlay_files() {
        let (_dir, _paths, store) = temp_overlay();
        store.create_file("models/model.bin", 0o100_644).unwrap();
        store.write_file("models/model.bin", 0, b"large").unwrap();
        store.create_file("notes.txt", 0o100_644).unwrap();
        store.write_file("notes.txt", 0, b"small").unwrap();
        let records = store.records().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let skipped = std::collections::HashSet::from(["models/model.bin".to_owned()]);

        apply_records(&records, worktree.path(), &skipped, &[]).unwrap();

        assert!(!worktree.path().join("models/model.bin").exists());
        assert_eq!(
            std::fs::read_to_string(worktree.path().join("notes.txt")).unwrap(),
            "small"
        );
    }

    #[test]
    fn overlay_changes_git_policy_detects_root_and_nested_attrs() {
        let (_dir, _paths, store) = temp_overlay();
        store
            .create_file("models/.gitattributes", 0o100_644)
            .unwrap();
        store
            .write_file("models/.gitattributes", 0, b"*.bin filter=crab\n")
            .unwrap();

        assert!(overlay_changes_git_policy(&store.records().unwrap()));
    }

    #[test]
    fn commit_overlay_skips_create_then_delete_noop() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("scratch.bin", 0o100_644).unwrap();
        store
            .write_file("scratch.bin", 0, &patterned_bytes(64 * 1024))
            .unwrap();
        store.remove("scratch.bin").unwrap();

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(result.commit_oid.is_none());
        assert!(result.diff.changes.is_empty());
        assert!(!result.overlay_cleaned);
        assert_eq!(
            git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
            fixture.base_oid
        );
    }

    #[tokio::test]
    async fn offline_commit_preserves_captured_literal_in_the_new_snapshot() {
        let fixture = GitFixture::new();
        let content = bytes::Bytes::from_static(b"native sibling content");
        let native = crate::test_support::StoredPointer::new(fixture.root.path(), content).await;
        let literal = crab_types::pointer::Pointer {
            file_hash: native.pointer.file_hash,
            size: u64::MAX,
            shard_hint: None,
        }
        .serialize();
        let native = native.with_catalog_literals(&[literal.clone()]).await;
        let reader =
            crab_read::PointerReader::new(Some(native.context.hydrator.clone()), None, None);
        std::fs::write(fixture.worktree.join("report.bin"), &literal).unwrap();
        git_in(&fixture.worktree, ["add", "report.bin"]);
        git_in(&fixture.worktree, ["commit", "-m", "ordinary report"]);
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation_from_git(
                &fixture.bare_git_dir,
                &oid,
                "refs/heads/main",
                Some(&reader),
            )
            .unwrap();
        let before = snapshot.get_node(1, "report.bin").unwrap().unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("notes.txt", 0o100_644).unwrap();
        store
            .write_file("notes.txt", 0, b"new ordinary note")
            .unwrap();
        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".into(),
                message: "overlay with retained report".into(),
                push: false,
            },
            Some(&reader),
        )
        .unwrap();
        assert!(result.commit_oid.is_some());
        let after = snapshot.get_node(2, "report.bin").unwrap().unwrap();
        assert_eq!(after, before);
        assert_eq!(after.size, literal.len() as u64);
        assert!(after.pointer.is_none());
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(&fixture.bare_git_dir)
            .args(["show", "refs/heads/main:report.bin"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, literal);
        native.context.catalog.shutdown().await.unwrap();
    }

    #[test]
    fn commit_overlay_creates_commit_updates_snapshot_and_cleans_overlay() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        let commit_oid = result.commit_oid.as_deref().unwrap();
        assert_eq!(
            git_stdout(&fixture.bare_git_dir, ["show", "refs/heads/main:new.txt"]),
            "overlay content"
        );
        assert_eq!(
            SnapshotStore::open_or_create(&paths.cache_dir.join("snapshot.sqlite"))
                .unwrap()
                .head_oid()
                .unwrap()
                .as_deref(),
            Some(commit_oid)
        );
        assert!(result.overlay_cleaned);
        assert_eq!(
            OverlayStore::open(&paths.db_path, &paths.upper_dir)
                .unwrap()
                .dirty_count()
                .unwrap(),
            0
        );
        assert!(!paths.upper_dir.join("new.txt").exists());
        assert!(
            paths
                .cache_dir
                .join("publish/transactions")
                .join(format!("{}.json", result.transaction_id))
                .exists()
        );
    }

    #[test]
    fn commit_overlay_pushes_existing_local_commit_when_overlay_is_clean() {
        let fixture = GitFixture::new();
        let push_remote = fixture.root.path().join("push-remote.git");
        git_in(
            fixture.root.path(),
            [
                "clone",
                "--bare",
                fixture.worktree.to_str().unwrap(),
                push_remote.to_str().unwrap(),
            ],
        );
        git_stdout(
            &fixture.bare_git_dir,
            ["config", "remote.origin.url", push_remote.to_str().unwrap()],
        );
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();

        let committed = commit_overlay(
            &OverlayCommitOptions {
                cache_dir: cache_dir.clone(),
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();
        let commit_oid = committed.commit_oid.unwrap();
        assert_eq!(
            git_stdout(&push_remote, ["rev-parse", "refs/heads/main"]),
            fixture.base_oid
        );

        let pushed = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish existing commit".to_owned(),
                push: true,
            },
            None,
        )
        .unwrap();

        assert_eq!(pushed.commit_oid.as_deref(), Some(commit_oid.as_str()));
        assert!(pushed.pushed);
        assert_eq!(
            git_stdout(&push_remote, ["rev-parse", "refs/heads/main"]),
            commit_oid
        );
    }

    #[cfg(unix)]
    #[test]
    fn commit_overlay_does_not_checkout_unchanged_base_files() {
        let fixture = GitFixture::new();
        std::fs::write(
            fixture.worktree.join(".gitattributes"),
            "base.txt filter=checkout-probe\n",
        )
        .unwrap();
        git_in(&fixture.worktree, ["add", ".gitattributes"]);
        git_in(&fixture.worktree, ["commit", "-m", "add checkout probe"]);
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let base_oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);
        let marker = fixture.root.path().join("base-file-checked-out");
        let smudge = format!("sh -c 'touch {}; cat'", marker.display());
        git_stdout(
            &fixture.bare_git_dir,
            ["config", "filter.checkout-probe.smudge", &smudge],
        );

        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();

        commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(!marker.exists());
    }

    #[test]
    fn overlay_ignore_edits_retain_local_namespaces_and_keep_tracked_edits() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        for path in ["empty", "local", "pending"] {
            store.mkdir(path, 0o040_755).unwrap();
        }
        for (path, bytes) in [
            (
                ".gitignore",
                b"base.txt\nlocal/\npending/*\n!pending/keep.txt\n".as_slice(),
            ),
            ("base.txt", b"tracked edit".as_slice()),
            ("local/secret.bin", b"local bytes".as_slice()),
            ("pending/ignored.txt", b"ignored bytes".as_slice()),
            ("pending/keep.txt", b"committed bytes".as_slice()),
        ] {
            store.create_file(path, 0o100_644).unwrap();
            store.write_file(path, 0, bytes).unwrap();
        }
        let options = OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".into(),
            message: "policy edit".into(),
            push: false,
        };
        let first = commit_overlay(&options, None).unwrap();
        let before = rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap();
        let second = commit_overlay(&options, None).unwrap();
        let reopened = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        assert_eq!(
            (
                first.overlay_cleaned,
                second.commit_oid,
                reopened.dirty_paths().unwrap(),
                std::fs::read(paths.upper_dir.join("local/secret.bin")).unwrap(),
                std::fs::read(paths.upper_dir.join("pending/ignored.txt")).unwrap(),
                git_stdout_bytes(&fixture.bare_git_dir, ["show", "refs/heads/main:base.txt"]),
                rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap()
            ),
            (
                false,
                None,
                vec![
                    "empty".to_owned(),
                    "local".to_owned(),
                    "local/secret.bin".to_owned(),
                    "pending/ignored.txt".to_owned()
                ],
                b"local bytes".to_vec(),
                b"ignored bytes".to_vec(),
                b"tracked edit".to_vec(),
                before
            )
        );
    }

    #[test]
    fn ignored_only_commit_preserves_bytes_without_creating_a_commit() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        // Repository-local excludes also apply without any tracked .gitignore.
        std::fs::write(fixture.bare_git_dir.join("info/exclude"), "ignored.bin\n").unwrap();
        store.create_file("ignored.bin", 0o100_644).unwrap();
        store
            .write_file("ignored.bin", 0, b"private bytes")
            .unwrap();
        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".into(),
                message: "nothing selected".into(),
                push: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            (
                result.commit_oid,
                result.diff.changes.len(),
                result.overlay_cleaned,
                std::fs::read(paths.upper_dir.join("ignored.bin")).unwrap()
            ),
            (None, 0, false, b"private bytes".to_vec())
        );
    }

    #[test]
    fn failed_adoption_retry_retires_only_the_recorded_committed_scope() {
        struct RejectView {
            base: String,
            seen: Vec<String>,
        }
        impl CommitView for RejectView {
            fn head_oid(&self) -> Result<Option<String>> {
                Ok(Some(self.base.clone()))
            }
            fn install(
                &mut self,
                _: &OverlayCommitOptions,
                _: &str,
                records: &[OverlayRecord],
            ) -> Result<()> {
                self.seen = records.iter().map(|record| record.path.clone()).collect();
                Err(CrabError::Internal("injected adoption failure".into()))
            }
        }
        let fixture = GitFixture::new();
        std::fs::write(fixture.bare_git_dir.join("info/exclude"), "ignored.bin\n").unwrap();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        for path in ["ignored.bin", "included.txt"] {
            store.create_file(path, 0o100_644).unwrap();
            store.write_file(path, 0, b"retained bytes").unwrap();
        }
        let options = OverlayCommitOptions {
            cache_dir,
            git_dir: fixture.bare_git_dir.clone(),
            ref_name: "refs/heads/main".into(),
            message: "adoption scope".into(),
            push: false,
        };
        let mut view = RejectView {
            base: fixture.base_oid.clone(),
            seen: Vec::new(),
        };
        assert!(commit_overlay_with_view(&options, &mut view).is_err());
        let first = rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap();
        let mut recorded = read_publish_transactions(&options.cache_dir)
            .unwrap()
            .into_iter()
            .find(|transaction| transaction.commit_oid.as_deref() == Some(first.as_str()))
            .unwrap();
        let correct_scope = recorded.published_paths.clone();
        recorded.published_paths = Some(vec!["ignored.bin".into()]);
        write_transaction(&options.cache_dir, &recorded).unwrap();
        assert!(
            commit_overlay(&options, None).is_err()
                && paths.upper_dir.join("included.txt").exists()
                && paths.upper_dir.join("ignored.bin").exists()
        );
        recorded.published_paths = correct_scope;
        write_transaction(&options.cache_dir, &recorded).unwrap();
        let retry = commit_overlay(&options, None).unwrap();
        assert_eq!(
            (
                view.seen,
                retry.commit_oid,
                store.dirty_paths().unwrap(),
                std::fs::read(paths.upper_dir.join("ignored.bin")).unwrap()
            ),
            (
                vec!["included.txt".to_owned()],
                Some(first),
                vec!["ignored.bin".to_owned()],
                b"retained bytes".to_vec()
            )
        );
    }

    #[test]
    fn recorded_publication_without_scope_cannot_retire_backing_bytes() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("pending.txt", 0o100_644).unwrap();
        store
            .write_file("pending.txt", 0, b"must remain local")
            .unwrap();
        let id = write_recorded_publish_transaction(
            &cache_dir,
            &fixture.base_oid,
            &fixture.base_oid,
            false,
            &store.records().unwrap(),
        );
        let mut transaction = read_publish_transactions(&cache_dir).unwrap().remove(0);
        transaction.published_paths = None;
        write_transaction(&cache_dir, &transaction).unwrap();
        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir,
                ref_name: "refs/heads/main".into(),
                message: "unknown cleanup scope".into(),
                push: false,
            },
            None,
        );
        assert!(
            matches!(result, Err(CrabError::CorruptObject { path, .. }) if path == id)
                && std::fs::read(paths.upper_dir.join("pending.txt")).unwrap()
                    == b"must remain local"
        );
    }

    #[test]
    fn publication_retains_ignored_bytes_for_all_content_types() {
        for filter in [None, Some("crab"), Some("lfs")] {
            let fixture = GitFixture::new();
            std::fs::write(fixture.worktree.join(".gitignore"), "ignored.bin\n").unwrap();
            if let Some(filter) = filter {
                std::fs::write(
                    fixture.worktree.join(".gitattributes"),
                    format!("*.bin filter={filter} -text\n"),
                )
                .unwrap();
            }
            git_in(&fixture.worktree, ["add", "."]);
            git_in(&fixture.worktree, ["commit", "-m", "policy"]);
            git_in(
                &fixture.worktree,
                [
                    "push",
                    fixture.bare_git_dir.to_str().unwrap(),
                    "HEAD:refs/heads/main",
                ],
            );
            let cache_dir = fixture.root.path().join("cache");
            let paths = OverlayPaths::from_cache_dir(&cache_dir);
            let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
            for path in ["ignored.bin", "included.txt"] {
                store.create_file(path, 0o100_644).unwrap();
                store.write_file(path, 0, b"user bytes").unwrap();
            }
            let result = commit_overlay(
                &OverlayCommitOptions {
                    cache_dir,
                    git_dir: fixture.bare_git_dir.clone(),
                    ref_name: "refs/heads/main".into(),
                    message: "retain ignored content".into(),
                    push: false,
                },
                None,
            )
            .unwrap();
            let retained = store.records().unwrap();
            assert_eq!(
                (
                    git_tree_contains(&fixture.bare_git_dir, "refs/heads/main", "ignored.bin"),
                    retained.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
                    std::fs::read(paths.upper_dir.join("ignored.bin")).ok(),
                    result.overlay_cleaned
                ),
                (
                    false,
                    vec!["ignored.bin"],
                    Some(b"user bytes".to_vec()),
                    false
                ),
                "filter {filter:?}"
            );
        }
    }

    #[test]
    fn commit_overlay_respects_base_gitignore_without_full_checkout() {
        let fixture = GitFixture::new();
        std::fs::write(fixture.worktree.join(".gitignore"), "ignored.txt\n").unwrap();
        git_in(&fixture.worktree, ["add", ".gitignore"]);
        git_in(&fixture.worktree, ["commit", "-m", "add ignore policy"]);
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let base_oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("ignored.txt", 0o100_644).unwrap();
        store.write_file("ignored.txt", 0, b"ignored").unwrap();
        store.create_file("included.txt", 0o100_644).unwrap();
        store.write_file("included.txt", 0, b"included").unwrap();

        commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(!git_tree_contains(
            &fixture.bare_git_dir,
            "refs/heads/main",
            "ignored.txt"
        ));
        assert!(git_tree_contains(
            &fixture.bare_git_dir,
            "refs/heads/main",
            "included.txt"
        ));
    }

    #[test]
    fn commit_overlay_push_failure_keeps_local_ref_retryable() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();

        let missing_remote = fixture.root.path().join("missing-origin.git");
        git_stdout(
            &fixture.bare_git_dir,
            [
                "config",
                "remote.origin.url",
                missing_remote.to_str().unwrap(),
            ],
        );
        let err = commit_overlay(
            &OverlayCommitOptions {
                cache_dir: cache_dir.clone(),
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: true,
            },
            None,
        )
        .unwrap_err();

        assert!(err.to_string().contains("git push failed"));
        assert_eq!(
            git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
            fixture.base_oid
        );
        assert_eq!(inspect_overlay(&paths).unwrap().changes.len(), 1);

        let retry_remote = fixture.root.path().join("retry-origin.git");
        git_in(
            fixture.root.path(),
            [
                "clone",
                "--bare",
                fixture.worktree.to_str().unwrap(),
                retry_remote.to_str().unwrap(),
            ],
        );
        git_stdout(
            &fixture.bare_git_dir,
            [
                "config",
                "remote.origin.url",
                retry_remote.to_str().unwrap(),
            ],
        );

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay retry".to_owned(),
                push: true,
            },
            None,
        )
        .unwrap();

        let commit_oid = result.commit_oid.as_deref().unwrap();
        assert!(result.pushed);
        assert!(result.overlay_cleaned);
        assert_eq!(
            git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
            commit_oid
        );
        assert_eq!(
            git_stdout(&retry_remote, ["show", "refs/heads/main:new.txt"]),
            "overlay content"
        );
    }

    #[test]
    fn commit_overlay_records_precommit_failure_and_preserves_overlay() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();

        let error = commit_overlay(
            &OverlayCommitOptions {
                cache_dir: cache_dir.clone(),
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/missing".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap_err();

        let transactions = read_publish_transactions(&cache_dir).unwrap();
        assert_eq!(transactions.len(), 1);
        assert_eq!(transactions[0].status, "failed");
        assert_eq!(
            transactions[0].error.as_deref(),
            Some(error.to_string().as_str())
        );
        assert!(transactions[0].commit_oid.is_none());
        assert_eq!(inspect_overlay(&paths).unwrap().changes.len(), 1);
    }

    #[test]
    fn commit_overlay_recovers_recorded_pushed_transaction_and_cleans_overlay() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();
        let records = store.records().unwrap();

        std::fs::write(fixture.worktree.join("new.txt"), "overlay content").unwrap();
        git_in(&fixture.worktree, ["add", "new.txt"]);
        git_in(
            &fixture.worktree,
            ["commit", "-m", "already published overlay"],
        );
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let commit_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);
        let transaction_id = write_recorded_publish_transaction(
            &cache_dir,
            &fixture.base_oid,
            &commit_oid,
            true,
            &records,
        );

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir: cache_dir.clone(),
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay retry".to_owned(),
                push: true,
            },
            None,
        )
        .unwrap();

        assert_eq!(result.transaction_id, transaction_id);
        assert_eq!(result.commit_oid.as_deref(), Some(commit_oid.as_str()));
        assert!(result.pushed);
        assert!(result.overlay_cleaned);
        assert_eq!(
            OverlayStore::open(&paths.db_path, &paths.upper_dir)
                .unwrap()
                .dirty_count()
                .unwrap(),
            0
        );
        assert!(!paths.upper_dir.join("new.txt").exists());
        assert_eq!(
            SnapshotStore::open_or_create(&paths.cache_dir.join("snapshot.sqlite"))
                .unwrap()
                .head_oid()
                .unwrap()
                .as_deref(),
            Some(commit_oid.as_str())
        );
        let transaction_path = cache_dir
            .join("publish/transactions")
            .join(format!("{transaction_id}.json"));
        let transaction: PublishTransaction =
            serde_json::from_slice(&std::fs::read(transaction_path).unwrap()).unwrap();
        assert_eq!(transaction.status, "pushed_cleaned");
        assert!(transaction.error.is_none());
    }

    #[test]
    fn commit_overlay_rejects_recorded_publish_when_overlay_changed_before_retry() {
        for same_stats in [false, true] {
            let fixture = GitFixture::new();
            let cache_dir = fixture.root.path().join("cache");
            let paths = OverlayPaths::from_cache_dir(&cache_dir);
            let snapshot =
                SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
            snapshot
                .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
                .unwrap();
            let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
            store.create_file("new.txt", 0o100_644).unwrap();
            store.write_file("new.txt", 0, b"overlay content").unwrap();
            let records = store.records().unwrap();

            std::fs::write(fixture.worktree.join("new.txt"), "overlay content").unwrap();
            git_in(&fixture.worktree, ["add", "new.txt"]);
            git_in(
                &fixture.worktree,
                ["commit", "-m", "already published overlay"],
            );
            git_in(
                &fixture.worktree,
                [
                    "push",
                    fixture.bare_git_dir.to_str().unwrap(),
                    "HEAD:refs/heads/main",
                ],
            );
            let commit_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);
            write_recorded_publish_transaction(
                &cache_dir,
                &fixture.base_oid,
                &commit_oid,
                true,
                &records,
            );
            if same_stats {
                let backing = store.get_backing_path("new.txt").unwrap();
                let modified = std::fs::metadata(&backing).unwrap().modified().unwrap();
                std::fs::write(&backing, b"OVERLAY CONTENT").unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(backing)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
            } else {
                store.create_file("later.txt", 0o100_644).unwrap();
                store.write_file("later.txt", 0, b"later change").unwrap();
            }

            let err = commit_overlay(
                &OverlayCommitOptions {
                    cache_dir,
                    git_dir: fixture.bare_git_dir.clone(),
                    ref_name: "refs/heads/main".to_owned(),
                    message: "publish changed overlay retry".to_owned(),
                    push: true,
                },
                None,
            )
            .unwrap_err();

            assert!(err.to_string().contains("base ref moved"));
            assert_eq!(
                inspect_overlay(&paths).unwrap().changes.len(),
                if same_stats { 1 } else { 2 }
            );
            assert_eq!(
                SnapshotStore::open_or_create(&paths.cache_dir.join("snapshot.sqlite"))
                    .unwrap()
                    .head_oid()
                    .unwrap()
                    .as_deref(),
                Some(fixture.base_oid.as_str())
            );
        }
    }

    #[test]
    fn update_published_ref_aligns_after_successful_push_local_race() {
        let fixture = GitFixture::new();
        fixture.advance_main("local race");

        update_published_ref(
            &fixture.bare_git_dir,
            "refs/heads/main",
            &fixture.base_oid,
            Some(&fixture.base_oid),
            true,
        )
        .unwrap();

        assert_eq!(
            git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
            fixture.base_oid
        );
    }

    #[test]
    fn update_unpushed_ref_rejects_local_race() {
        let fixture = GitFixture::new();
        fixture.advance_main("local race");
        let moved_oid = git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]);

        let err = update_published_ref(
            &fixture.bare_git_dir,
            "refs/heads/main",
            &fixture.base_oid,
            Some(&fixture.base_oid),
            false,
        )
        .unwrap_err();

        assert!(err.to_string().contains("git update-ref failed"));
        assert_eq!(
            git_stdout(&fixture.bare_git_dir, ["rev-parse", "refs/heads/main"]),
            moved_oid
        );
    }

    #[test]
    fn commit_overlay_preserves_renamed_directory_children() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.mkdir("old", 0o040_755).unwrap();
        store.create_file("old/child.txt", 0o100_644).unwrap();
        store
            .write_file("old/child.txt", 0, b"child content")
            .unwrap();
        store.rename("old", "new").unwrap();

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish renamed directory".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(result.overlay_cleaned);
        assert_eq!(
            git_stdout(
                &fixture.bare_git_dir,
                ["show", "refs/heads/main:new/child.txt"]
            ),
            "child content"
        );
        assert!(!git_tree_contains(
            &fixture.bare_git_dir,
            "refs/heads/main",
            "old/child.txt"
        ));
    }

    #[test]
    fn commit_overlay_moves_base_directory_without_overlay_upload() {
        let fixture = GitFixture::new();
        std::fs::create_dir_all(fixture.worktree.join("models")).unwrap();
        let content = patterned_bytes(2 * 1024 * 1024);
        std::fs::write(fixture.worktree.join("models/model.bin"), &content).unwrap();
        git_in(&fixture.worktree, ["add", "models/model.bin"]);
        git_in(&fixture.worktree, ["commit", "-m", "add base model"]);
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let base_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);
        let model_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD:models/model.bin"]);

        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(
                &base_oid,
                "refs/heads/main",
                &[
                    crate::snapshot::BaseNode {
                        path: "models".to_owned(),
                        node_type: crate::snapshot::NodeType::Dir,
                        mode: 0o040_755,
                        object_oid: None,
                        pointer: None,
                        size: 0,
                    },
                    crate::snapshot::BaseNode {
                        path: "models/model.bin".to_owned(),
                        node_type: crate::snapshot::NodeType::File,
                        mode: 0o100_644,
                        object_oid: Some(model_oid.clone()),
                        pointer: None,
                        size: content.len() as u64,
                    },
                ],
            )
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store
            .rename_base_subtree(&[
                BaseRenameEntry {
                    old_path: "models".to_owned(),
                    new_path: "renamed-models".to_owned(),
                    node_type: crate::snapshot::NodeType::Dir,
                    mode: 0o040_755,
                    size: 0,
                    source_oid: None,
                },
                BaseRenameEntry {
                    old_path: "models/model.bin".to_owned(),
                    new_path: "renamed-models/model.bin".to_owned(),
                    node_type: crate::snapshot::NodeType::File,
                    mode: 0o100_644,
                    size: content.len() as u64,
                    source_oid: Some(model_oid),
                },
            ])
            .unwrap();

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish base directory rename".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(result.overlay_cleaned);
        assert_eq!(result.diff.estimated_upload_bytes, 0);
        assert_eq!(
            git_stdout_bytes(
                &fixture.bare_git_dir,
                ["show", "refs/heads/main:renamed-models/model.bin"]
            ),
            content
        );
        assert!(!git_tree_contains(
            &fixture.bare_git_dir,
            "refs/heads/main",
            "models/model.bin"
        ));
    }

    #[test]
    fn commit_overlay_stages_lfs_payload_without_a_filter_driver() {
        use sha2::{Digest, Sha256};
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        let content = patterned_bytes(64 * 1024);
        store.create_file(".gitattributes", 0o100_644).unwrap();
        store
            .write_file(".gitattributes", 0, b"*.bin filter=lfs diff=lfs -text\n")
            .unwrap();
        store.create_file("model.bin", 0o100_755).unwrap();
        store.write_file("model.bin", 0, &content).unwrap();
        commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".into(),
                message: "LFS overlay".into(),
                push: false,
            },
            None,
        )
        .unwrap();
        let blob = git_stdout_bytes(&fixture.bare_git_dir, ["show", "refs/heads/main:model.bin"]);
        let pointer = crab_git::LfsPointer::parse(&blob).unwrap();
        let storage = crab_lfs::local::storage_from_git(&fixture.bare_git_dir).unwrap();
        assert_eq!(
            (
                pointer.oid,
                pointer.size,
                std::fs::read(crab_lfs::local::object_path(&storage, &pointer.oid)).unwrap()
            ),
            (
                Sha256::digest(&content).into(),
                content.len() as u64,
                content
            )
        );
    }

    #[test]
    fn commit_overlay_uses_git_filter_precedence_for_mixed_payloads() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        let content = patterned_bytes(64 * 1024);
        for (path, bytes) in [
            (".gitattributes", b"*.bin filter=crab -text\n".as_slice()),
            (
                "nested/.gitattributes",
                b"*.bin filter=lfs -text\nplain.bin -filter\n".as_slice(),
            ),
            ("crab.bin", content.as_slice()),
            ("nested/lfs.bin", content.as_slice()),
            ("nested/plain.bin", content.as_slice()),
        ] {
            store.create_file(path, 0o100_644).unwrap();
            store.write_file(path, 0, bytes).unwrap();
        }
        commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".into(),
                message: "mixed content".into(),
                push: false,
            },
            None,
        )
        .unwrap();
        let blob = |path| git_stdout_bytes(&fixture.bare_git_dir, ["show", path]);
        assert!(
            Pointer::parse(&blob("refs/heads/main:crab.bin")).is_ok()
                && crab_git::LfsPointer::parse(&blob("refs/heads/main:nested/lfs.bin")).is_ok()
                && blob("refs/heads/main:nested/plain.bin") == content
        );
    }

    #[test]
    fn unsupported_lfs_extensions_preserve_overlay_and_ref() {
        let fixture = GitFixture::new();
        git_stdout(
            &fixture.bare_git_dir,
            ["config", "lfs.extension.zip.clean", "gzip"],
        );
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        for (path, bytes) in [
            (".gitattributes", b"*.bin filter=lfs -text\n".as_slice()),
            ("model.bin", b"retain these bytes".as_slice()),
        ] {
            store.create_file(path, 0o100_644).unwrap();
            store.write_file(path, 0, bytes).unwrap();
        }
        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".into(),
                message: "unsupported extension".into(),
                push: false,
            },
            None,
        );
        assert!(
            matches!(result, Err(CrabError::Configuration { .. }))
                && rev_parse(&fixture.bare_git_dir, "refs/heads/main").unwrap() == fixture.base_oid
                && store.records().unwrap().len() == 2
        );
    }

    #[test]
    fn commit_overlay_writes_crab_tracked_file_as_pointer_and_stages_chunks() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        let content = patterned_bytes(2 * 1024 * 1024);
        store
            .create_file("models/.gitattributes", 0o100_644)
            .unwrap();
        store
            .write_file(
                "models/.gitattributes",
                0,
                b"*.bin filter=crab diff=crab -text\n",
            )
            .unwrap();
        store.create_file("models/model.bin", 0o100_644).unwrap();
        store.write_file("models/model.bin", 0, &content).unwrap();
        store.set_mode("models/model.bin", 0o100_755).unwrap();

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(result.overlay_cleaned);
        let pointer_bytes = git_stdout_bytes(
            &fixture.bare_git_dir,
            ["show", "refs/heads/main:models/model.bin"],
        );
        assert_ne!(pointer_bytes, content);
        let pointer = Pointer::parse(&pointer_bytes).unwrap();
        assert_eq!(pointer.size, content.len() as u64);
        assert_eq!(pointer.file_hash, *blake3::hash(&content).as_bytes());
        assert_eq!(
            git_stdout(
                &fixture.bare_git_dir,
                ["ls-tree", "refs/heads/main", "models/model.bin"],
            )
            .split_whitespace()
            .next(),
            Some("100755")
        );

        let staging_root =
            crate::repository::staging_root_for_git_dir(&fixture.bare_git_dir).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (published_recipe, staged_chunks) = rt.block_on(async {
            let staging = crab_staging::StagingAreaReadOnly::open(staging_root)
                .await
                .unwrap();
            let file_hash = MerkleHash::from(pointer.file_hash);
            (
                staging.published_recipe_for_file(&file_hash).unwrap(),
                staging.chunks_for_file(&file_hash).unwrap(),
            )
        });
        assert!(published_recipe.is_some());
        assert!(!staged_chunks.is_empty());
    }

    #[test]
    fn commit_overlay_streams_stable_crab_file_from_overlay_backing() {
        let fixture = GitFixture::new();
        std::fs::create_dir_all(fixture.worktree.join("models")).unwrap();
        std::fs::write(
            fixture.worktree.join("models/.gitattributes"),
            "*.bin filter=crab diff=crab -text\n",
        )
        .unwrap();
        git_in(&fixture.worktree, ["add", "models/.gitattributes"]);
        git_in(&fixture.worktree, ["commit", "-m", "track models"]);
        git_in(
            &fixture.worktree,
            [
                "push",
                fixture.bare_git_dir.to_str().unwrap(),
                "HEAD:refs/heads/main",
            ],
        );
        let base_oid = git_in_stdout(&fixture.worktree, ["rev-parse", "HEAD"]);

        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        let content = patterned_bytes(2 * 1024 * 1024);
        store.create_file("models/model.bin", 0o100_755).unwrap();
        store.write_file("models/model.bin", 0, &content).unwrap();

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish stable attrs overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(result.overlay_cleaned);
        let pointer_bytes = git_stdout_bytes(
            &fixture.bare_git_dir,
            ["show", "refs/heads/main:models/model.bin"],
        );
        assert_ne!(pointer_bytes, content);
        let pointer = Pointer::parse(&pointer_bytes).unwrap();
        assert_eq!(pointer.size, content.len() as u64);
        assert_eq!(pointer.file_hash, *blake3::hash(&content).as_bytes());
        assert_eq!(
            git_stdout(
                &fixture.bare_git_dir,
                ["ls-tree", "refs/heads/main", "models/model.bin"],
            )
            .split_whitespace()
            .next(),
            Some("100755")
        );

        let staging_root =
            crate::repository::staging_root_for_git_dir(&fixture.bare_git_dir).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let staged_chunks = rt.block_on(async {
            let staging = crab_staging::StagingAreaReadOnly::open(staging_root)
                .await
                .unwrap();
            staging
                .chunks_for_file(&MerkleHash::from(pointer.file_hash))
                .unwrap()
        });
        assert!(!staged_chunks.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn commit_overlay_preserves_symlink_entry() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store
            .create_symlink("nested/link.txt", "../base.txt", 0o777)
            .unwrap();

        let result = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish symlink".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap();

        assert!(result.overlay_cleaned);
        assert_eq!(
            git_stdout(
                &fixture.bare_git_dir,
                ["ls-tree", "refs/heads/main", "nested/link.txt"],
            )
            .split_whitespace()
            .next(),
            Some("120000")
        );
        assert_eq!(
            git_stdout(
                &fixture.bare_git_dir,
                ["show", "refs/heads/main:nested/link.txt"]
            ),
            "../base.txt"
        );
    }

    #[test]
    fn commit_overlay_rejects_moved_base_ref_and_keeps_overlay() {
        let fixture = GitFixture::new();
        let cache_dir = fixture.root.path().join("cache");
        let paths = OverlayPaths::from_cache_dir(&cache_dir);
        let snapshot = SnapshotStore::open_or_create(&cache_dir.join("snapshot.sqlite")).unwrap();
        snapshot
            .publish_generation(&fixture.base_oid, "refs/heads/main", &[])
            .unwrap();
        let store = OverlayStore::open(&paths.db_path, &paths.upper_dir).unwrap();
        store.create_file("new.txt", 0o100_644).unwrap();
        store.write_file("new.txt", 0, b"overlay content").unwrap();
        fixture.advance_main("remote change");

        let err = commit_overlay(
            &OverlayCommitOptions {
                cache_dir,
                git_dir: fixture.bare_git_dir.clone(),
                ref_name: "refs/heads/main".to_owned(),
                message: "publish overlay".to_owned(),
                push: false,
            },
            None,
        )
        .unwrap_err();

        assert!(err.to_string().contains("base ref moved"));
        assert_eq!(inspect_overlay(&paths).unwrap().changes.len(), 1);
    }

    struct GitFixture {
        _git_env: crate::test_support::CleanGitEnvGuard,
        root: tempfile::TempDir,
        worktree: PathBuf,
        bare_git_dir: PathBuf,
        base_oid: String,
    }

    impl GitFixture {
        fn new() -> Self {
            let git_env = crate::test_support::CleanGitEnvGuard::new();
            let root = tempfile::tempdir().unwrap();
            let worktree = root.path().join("work");
            std::fs::create_dir(&worktree).unwrap();
            git_in(&worktree, ["init", "--initial-branch=main"]);
            git_in(&worktree, ["config", "user.name", "Crab Test"]);
            git_in(
                &worktree,
                ["config", "user.email", "crab-test@example.invalid"],
            );
            std::fs::write(worktree.join("base.txt"), "base").unwrap();
            git_in(&worktree, ["add", "base.txt"]);
            git_in(&worktree, ["commit", "-m", "initial"]);
            let base_oid = git_in_stdout(&worktree, ["rev-parse", "HEAD"]);
            let bare_git_dir = root.path().join("origin.git");
            git_in(
                root.path(),
                [
                    "clone",
                    "--bare",
                    worktree.to_str().unwrap(),
                    bare_git_dir.to_str().unwrap(),
                ],
            );
            git_stdout(&bare_git_dir, ["config", "user.name", "Crab Test"]);
            git_stdout(
                &bare_git_dir,
                ["config", "user.email", "crab-test@example.invalid"],
            );

            Self {
                _git_env: git_env,
                root,
                worktree,
                bare_git_dir,
                base_oid,
            }
        }

        fn advance_main(&self, content: &str) {
            std::fs::write(self.worktree.join("remote.txt"), content).unwrap();
            git_in(&self.worktree, ["add", "remote.txt"]);
            git_in(&self.worktree, ["commit", "-m", "remote change"]);
            git_in(
                &self.worktree,
                [
                    "push",
                    self.bare_git_dir.to_str().unwrap(),
                    "HEAD:refs/heads/main",
                ],
            );
        }
    }

    fn patterned_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|idx| (idx % 251) as u8).collect()
    }

    fn write_recorded_publish_transaction(
        cache_dir: &Path,
        base_oid: &str,
        commit_oid: &str,
        pushed: bool,
        records: &[OverlayRecord],
    ) -> String {
        let suffix = commit_oid.chars().take(12).collect::<String>();
        let id = format!("publish-recorded-{suffix}");
        let published_paths = records
            .iter()
            .map(|record| record.path.clone())
            .collect::<Vec<_>>();
        let transaction = PublishTransaction {
            id: id.clone(),
            status: if pushed {
                "pushed".to_owned()
            } else {
                "committed".to_owned()
            },
            ref_name: "refs/heads/main".to_owned(),
            base_oid: Some(base_oid.to_owned()),
            commit_oid: Some(commit_oid.to_owned()),
            pushed,
            error: Some("cleanup failed".to_owned()),
            overlay_fingerprint: overlay_records_fingerprint(records, &published_paths).unwrap(),
            published_paths: Some(published_paths),
        };
        write_transaction(cache_dir, &transaction).unwrap();
        id
    }

    fn git_in<const N: usize>(dir: &Path, args: [&str; N]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_in_stdout<const N: usize>(dir: &Path, args: [&str; N]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn git_stdout_bytes<const N: usize>(git_dir: &Path, args: [&str; N]) -> Vec<u8> {
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn git_stdout<const N: usize>(git_dir: &Path, args: [&str; N]) -> String {
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn git_tree_contains(git_dir: &Path, treeish: &str, path: &str) -> bool {
        Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["cat-file", "-e", &format!("{treeish}:{path}")])
            .output()
            .unwrap()
            .status
            .success()
    }
}
