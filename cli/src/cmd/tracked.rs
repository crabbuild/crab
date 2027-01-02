//! Read-only worktree inspection shared by status, ls-files and why.

use std::collections::HashMap;
use std::path::Path;

use crab_types::pointer::{MAX_POINTER_SIZE, Pointer};

use crate::core::error::Result;
use crate::engine::pointer;

pub(super) struct File {
    pub disk_size: u64,
    pub pointer: Option<Pointer>,
    pub committed_size: Option<u64>,
}

impl File {
    pub fn modified(&self) -> bool {
        self.committed_size
            .is_some_and(|size| size != self.disk_size)
    }
}

// Only reporting commands can treat missing HEAD or unreadable objects as
// unknown. Destructive operations must independently verify content.
fn pointer_size(id: gix::Id<'_>) -> Option<u64> {
    let header = id.header().ok()?;
    if header.kind() != gix_object::Kind::Blob || header.size() > MAX_POINTER_SIZE as u64 {
        return None;
    }
    Pointer::parse(&id.object().ok()?.data).ok().map(|p| p.size)
}

fn inspect(path: &Path, committed: impl FnOnce() -> Option<u64>) -> Result<File> {
    let disk_size = path.metadata()?.len();
    let pointer = pointer::read_if_small(path, disk_size)?;
    let committed_size = if pointer.is_none() { committed() } else { None };
    Ok(File {
        disk_size,
        pointer,
        committed_size,
    })
}

pub(super) fn inspect_file(root: &Path, rel: &Path) -> Result<File> {
    inspect(&root.join(rel), || {
        let repo = gix::open(root).ok()?;
        let tree = repo.head_tree().ok()?;
        let entry = tree.lookup_entry_by_path(rel).ok()??;
        if !entry.mode().is_blob() {
            return None;
        }
        pointer_size(entry.id())
    })
}

pub(super) fn walk(
    root: &Path,
    compare_head: bool,
    mut visit: impl FnMut(&Path, File),
) -> Result<()> {
    #[cfg(feature = "gix-pathmatch")]
    let classifier = crate::core::attrs::TrackedClassifier::open(root, "crab")?;
    #[cfg(not(feature = "gix-pathmatch"))]
    let patterns = parse_crab_patterns(root)?;
    #[cfg(not(feature = "gix-pathmatch"))]
    if patterns.is_empty() {
        return Ok(());
    }

    let tracked = |rel: &Path| {
        #[cfg(feature = "gix-pathmatch")]
        {
            classifier.is_tracked(&rel.to_string_lossy())
        }
        #[cfg(not(feature = "gix-pathmatch"))]
        {
            matches_any_pattern(rel, &patterns)
        }
    };
    // Pin one HEAD for the scan. A lazy checkout needs no object reads.
    let repo = std::cell::OnceCell::new();
    let head = std::cell::OnceCell::new();
    let snapshot = || {
        head.get_or_init(|| {
            if !compare_head {
                return None;
            }
            repo.get_or_init(|| gix::open(root).ok())
                .as_ref()?
                .head_tree()
                .ok()
        })
        .as_ref()
    };
    walk_dir(root, Path::new(""), &tracked, &snapshot, &mut visit)
}

fn walk_dir<'a, 'repo>(
    root: &Path,
    dir: &Path,
    tracked: &impl Fn(&Path) -> bool,
    snapshot: &impl Fn() -> Option<&'a gix::Tree<'repo>>,
    visit: &mut impl FnMut(&Path, File),
) -> Result<()>
where
    'repo: 'a,
{
    let entries = match std::fs::read_dir(root.join(dir)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    // gix walks a tree sequentially for each lookup. Index only directories
    // containing hydrated matches and release their entries when leaving.
    let mut blobs = None;
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let rel = dir.join(&name);
        if kind.is_dir() {
            if !name.as_encoded_bytes().starts_with(b".") {
                walk_dir(root, &rel, tracked, snapshot, visit)?;
            }
        } else if kind.is_file() && tracked(&rel) {
            let file = inspect(&entry.path(), || {
                let files = blobs
                    .get_or_insert_with(|| snapshot().and_then(|head| directory_blobs(head, dir)));
                pointer_size(*files.as_ref()?.get(name.as_encoded_bytes())?)
            })?;
            visit(&rel, file);
        }
    }
    Ok(())
}

fn directory_blobs<'repo>(
    head: &gix::Tree<'repo>,
    dir: &Path,
) -> Option<HashMap<Vec<u8>, gix::Id<'repo>>> {
    let subtree;
    let tree = if dir.as_os_str().is_empty() {
        head
    } else {
        let entry = head.lookup_entry_by_path(dir).ok()??;
        if !entry.mode().is_tree() {
            return None;
        }
        subtree = entry.object().ok()?.try_into_tree().ok()?;
        &subtree
    };
    let mut blobs = HashMap::new();
    for entry in tree.iter() {
        let entry = entry.ok()?;
        if entry.mode().is_blob() {
            blobs.insert(entry.filename().to_vec(), entry.id());
        }
    }
    Some(blobs)
}

#[cfg(not(feature = "gix-pathmatch"))]
pub(super) fn parse_crab_patterns(root: &Path) -> Result<Vec<String>> {
    let content = match std::fs::read_to_string(root.join(".gitattributes")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(content
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pattern = fields.next()?;
            (!pattern.starts_with('#') && fields.any(|attr| attr == "filter=crab"))
                .then(|| pattern.to_owned())
        })
        .collect())
}

#[cfg(not(feature = "gix-pathmatch"))]
pub(super) fn matches_any_pattern(rel: &Path, patterns: &[String]) -> bool {
    let path = rel.to_string_lossy();
    patterns
        .iter()
        .any(|pattern| matches_pattern(pattern, &path))
}

pub(super) fn matches_pattern(pattern: &str, path: &str) -> bool {
    if let Some(dir) = pattern.strip_suffix("/**") {
        return path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'));
    }
    let pattern = pattern.strip_prefix("**/").unwrap_or(pattern);
    pattern == "**"
        || pattern == path
        || pattern
            .strip_prefix('*')
            .is_some_and(|suffix| path.ends_with(suffix))
}

// Keep terminal rows single-line without changing JSON or raw name-only output.
pub(super) fn display_path(path: &str) -> std::borrow::Cow<'_, str> {
    if path.contains(char::is_control) {
        format!("{path:?}").into()
    } else {
        path.into()
    }
}
