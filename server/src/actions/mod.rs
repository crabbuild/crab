pub(crate) mod changes;
pub(crate) mod imports;
pub(crate) mod plan;

use crab_remote_git::{
    ContentClassification, EntryKind, Error, GitPath, OperationContext, PageRequest,
    RemoteGitSnapshot, Result,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// Capture display data while the verified commit is in the reader's operation
// cache. History must never reopen a pack or expose an author's email.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RevisionInfo {
    pub title: String,
    author: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    job_lines: Vec<usize>,
}

impl RevisionInfo {
    pub(crate) fn with_jobs(mut self, plan: &plan::Plan) -> Self {
        self.job_lines = plan.jobs.iter().map(|job| job.definition_line).collect();
        self
    }

    pub(crate) fn from_commit(commit: &crab_remote_git::Commit) -> Self {
        let first_line = |bytes: &[u8], limit| {
            String::from_utf8_lossy(bytes)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(limit)
                .collect()
        };
        Self {
            title: first_line(&commit.message, 160),
            author: first_line(&commit.author.name, 80),
            job_lines: Vec::new(),
        }
    }
}

// Keep presentation data outside the signed execution plan.
#[derive(Serialize, Deserialize)]
pub(crate) struct Planned {
    pub plan: plan::Plan,
    pub revision: Option<RevisionInfo>,
    pub full_name: String,
}

pub(crate) const MAX_FILES: usize = 32;
const MAX_ACTIONS: usize = 64;
const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024;

pub(crate) fn workflow_filename(filename: &str) -> bool {
    filename.len() <= 255
        && !filename.contains(['/', '\\', '\0'])
        && matches!(filename.rsplit_once('.'), Some((_, "yml" | "yaml")))
}

#[derive(Serialize)]
struct Workflow {
    path: String,
    oid: String,
    #[serde(skip)]
    source: Option<String>,
    diagnostic: Option<&'static str>,
}

#[derive(Default, Serialize)]
pub(crate) struct Discovery {
    workflows: Vec<Workflow>,
    diagnostic: Option<&'static str>,
    /// The definitions of local actions that `load_actions` read, by path.
    #[serde(skip)]
    actions: BTreeMap<String, String>,
    /// The actions that these files take from repositories of this server.
    /// `load_actions` adds their names and `imports::load` what they mean.
    #[serde(skip)]
    imports: BTreeMap<String, plan::Imported>,
}

impl Discovery {
    pub(crate) fn contains(&self, path: &str) -> bool {
        self.diagnostic.is_none()
            && self
                .workflows
                .iter()
                .any(|w| w.path == path && w.source.is_some())
    }

    pub(crate) fn paths(&self) -> BTreeSet<String> {
        self.workflows.iter().map(|w| w.path.clone()).collect()
    }

    /// The text of a workflow or a local action.
    fn source(&self, path: &str) -> Option<&String> {
        let workflow = self.workflows.iter().find(|w| w.path == path);
        workflow.map_or_else(|| self.actions.get(path), |w| w.source.as_ref())
    }

    /// Reads the local actions that these workflows use, also through each
    /// other. Planning names those that are missing or cannot be read. Call
    /// `imports::load` next, because any of them can use a shared action.
    pub(crate) async fn load_actions(
        &mut self,
        paths: impl IntoIterator<Item = &String>,
        snapshot: &RemoteGitSnapshot,
        operation: &OperationContext,
    ) -> Result<()> {
        let sources = paths.into_iter().filter_map(|path| self.source(path));
        let mut shared = BTreeSet::new();
        let mut local = |source: &str| {
            let (local, other) = plan::uses(source);
            shared.extend(other);
            local
        };
        let mut pending: Vec<_> = sources.flat_map(|source| local(source)).collect();
        let mut seen = BTreeSet::new();
        while let Some(used) = pending.pop() {
            if seen.len() == MAX_ACTIONS || !seen.insert(used.clone()) {
                continue;
            }
            if let Some(workflow) = self.source(&used) {
                pending.extend(local(workflow));
                continue;
            }
            for path in plan::action_files(&used) {
                if let Some(source) = small_text(&path, snapshot, operation).await? {
                    pending.extend(local(&source));
                    self.actions.insert(path, source);
                    break;
                }
            }
        }
        let unknown = |uses| (uses, Err("unavailable action repository"));
        self.imports = shared.into_iter().map(unknown).collect();
        Ok(())
    }

    fn refused(reason: &'static str) -> Self {
        // A partial listing must never look like a workflow was deleted.
        Self {
            diagnostic: Some(reason),
            ..Self::default()
        }
    }
}

// A file that holds text and has the size of a definition.
async fn small_text(
    path: &str,
    snapshot: &RemoteGitSnapshot,
    operation: &OperationContext,
) -> Result<Option<String>> {
    let path = GitPath::new(path.as_bytes().to_vec())?;
    let entry = match snapshot.entry(&path, operation).await {
        Err(Error::PathComponentNotTree { .. }) => None,
        other => other?,
    };
    let Some(entry) = entry.filter(|entry| entry.kind == EntryKind::Blob) else {
        return Ok(None);
    };
    if operation.read_object_metadata(entry.oid).await?.size > MAX_FILE_BYTES {
        return Ok(None);
    }
    Ok(text(snapshot.read_blob(&path, operation).await?))
}

fn text(blob: crab_remote_git::Blob) -> Option<String> {
    let ordinary = blob.metadata.classification == ContentClassification::OrdinaryGit
        && !blob.bytes.contains(&0);
    ordinary
        .then(|| std::str::from_utf8(&blob.bytes).ok().map(str::to_owned))
        .flatten()
}

/// Lets the validation of an update report whether it keeps every workflow file.
pub(crate) fn directory(reference: &str) -> crab_git::receive_plan::WatchedDirectory {
    crab_git::receive_plan::WatchedDirectory {
        reference: reference.to_owned(),
        path: &[b".github", b"workflows"],
    }
}

// A publication needs names only. One directory page bounds the extra
// work regardless of repository size. Never read workflow bodies here.
pub(crate) async fn published_paths(
    snapshot: &RemoteGitSnapshot,
    operation: &OperationContext,
) -> Result<Option<BTreeSet<String>>> {
    let directory = GitPath::new(b".github/workflows".to_vec())?;
    let mut paths = BTreeSet::new();
    let page = match snapshot
        .list_directory(&directory, &PageRequest::new(128, None)?, operation)
        .await
    {
        Err(Error::PathNotFound | Error::PathComponentNotTree { .. }) => return Ok(Some(paths)),
        other => other?,
    };
    if page.next.is_some() {
        return Ok(None);
    }
    for entry in page.items {
        let path = entry.path.as_bytes();
        if path.ends_with(b".yml") || path.ends_with(b".yaml") {
            let Ok(path) = std::str::from_utf8(path) else {
                return Ok(None);
            };
            if path.len() > 1024 || paths.len() == MAX_FILES {
                return Ok(None);
            }
            paths.insert(path.to_owned());
        }
    }
    Ok(Some(paths))
}

pub(crate) async fn discover(
    snapshot: &RemoteGitSnapshot,
    operation: &OperationContext,
) -> Result<Discovery> {
    let directory = GitPath::new(b".github/workflows".to_vec())?;
    let mut cursor = None;
    let mut entries = Vec::new();
    let mut total = 0u64;
    loop {
        let page = PageRequest::new(128, cursor)?;
        let result = snapshot.list_directory(&directory, &page, operation).await;
        let page = match result {
            Err(Error::PathNotFound | Error::PathComponentNotTree { .. }) => break,
            other => other?,
        };
        for entry in page.items {
            let path = entry.path.as_bytes();
            if !path.ends_with(b".yml") && !path.ends_with(b".yaml") {
                continue;
            }
            if entries.len() == MAX_FILES {
                return Ok(Discovery::refused("too_many_workflows"));
            }
            let Ok(path) = std::str::from_utf8(path) else {
                return Ok(Discovery::refused("invalid_workflow_path"));
            };
            let diagnostic = if entry.kind == EntryKind::Blob {
                let size = operation.read_object_metadata(entry.oid).await?.size;
                total = total.saturating_add(size);
                if total > MAX_TOTAL_BYTES {
                    return Ok(Discovery::refused("workflow_tree_too_large"));
                }
                (size > MAX_FILE_BYTES).then_some("workflow_too_large")
            } else {
                Some("not_regular_file")
            };
            entries.push((
                entry.path.clone(),
                Workflow {
                    path: path.to_owned(),
                    oid: entry.oid.to_string(),
                    diagnostic,
                    source: None,
                },
            ));
        }
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }

    // Check the entire tree budget before reading bodies. Never materialize
    // external pointer content or follow links while inspecting definitions.
    let mut workflows = Vec::with_capacity(entries.len());
    for (path, mut workflow) in entries {
        if workflow.diagnostic.is_none() {
            workflow.source = text(snapshot.read_blob(&path, operation).await?);
            if workflow.source.is_none() {
                workflow.diagnostic = Some("not_git_text");
            }
        }
        workflows.push(workflow);
    }
    Ok(Discovery {
        workflows,
        ..Discovery::default()
    })
}
