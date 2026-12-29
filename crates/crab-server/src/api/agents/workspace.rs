//! Replacement bytes belong to an immutable decision or a private tool
//! receipt. Only a matching edit or import observation advances the manifest.
use super::{disclosure, tools::Tool, *};
use crate::{
    cells::agents::{Journal, Part, Record},
    repository::code_index,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crab_remote_git::{
    EntryKind, GitPath, OperationContext, RemoteGitSnapshot, TreeListingRequest,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    path: String,
    expected: String,
    // Use an explicit operation so omission can never be mistaken for deletion.
    delete: bool,
    text: String,
    #[serde(default, deserialize_with = "literal")]
    find: Option<String>,
    #[serde(skip)]
    imported_mode: Option<u32>,
}

// Only omission permits whole-file replacement. An explicit null is invalid.
fn literal<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum EditRefusal {
    InvalidReplacement,
    WorkspaceReadRequired,
    StaleFile,
    TextNotFound,
    AmbiguousText,
    ConflictingEdits,
    UnchangedFiles,
    ReviewLimit,
    InvalidOrOverlappingEdits,
}

impl Edit {
    fn replacement(
        &self,
        reads: &BTreeMap<String, String>,
        rest: &[&Self],
    ) -> std::result::Result<String, EditRefusal> {
        if self.find.is_none() {
            if !rest.is_empty() {
                return Err(EditRefusal::ConflictingEdits);
            }
            return Ok(self.text.clone());
        }
        let original = reads
            .get(&self.path)
            .ok_or(EditRefusal::WorkspaceReadRequired)?;
        if blake3::hash(original.as_bytes()).to_string() != self.expected {
            return Err(EditRefusal::StaleFile);
        }
        // Resolve every range against the verified read. A replacement
        // must never create or disambiguate another operation's match.
        let mut ranges = Vec::new();
        for edit in std::iter::once(self).chain(rest.iter().copied()) {
            let find = edit.find.as_deref().ok_or(EditRefusal::ConflictingEdits)?;
            if edit.expected != self.expected {
                return Err(EditRefusal::StaleFile);
            }
            if edit.delete || find.is_empty() || find == edit.text {
                return Err(EditRefusal::InvalidReplacement);
            }
            let start = original.find(find).ok_or(EditRefusal::TextNotFound)?;
            // Non-overlapping match iterators miss the second "aa" in "aaa".
            if original.rfind(find) != Some(start) {
                return Err(EditRefusal::AmbiguousText);
            }
            ranges.push((start, start + find.len(), &edit.text));
        }
        // Work backwards so byte offsets stay valid across length changes.
        ranges.sort_unstable_by_key(|range| range.0);
        let mut text = original.clone();
        let mut boundary = text.len();
        for (start, end, replacement) in ranges.into_iter().rev() {
            if end > boundary {
                return Err(EditRefusal::ConflictingEdits);
            }
            text.replace_range(start..end, replacement);
            boundary = start;
        }
        if text == *original {
            return Err(EditRefusal::InvalidReplacement);
        }
        Ok(text)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Import {
    path: String,
    expected: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Generated {
    mode: u32,
    text: String,
}

#[derive(Clone)]
struct Capture {
    digest: String,
    files: BTreeMap<String, Generated>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Base {
    pub oid: Option<String>,
    pub mode: u32,
    encoded_bytes: usize,
}

#[derive(Clone, Serialize)]
pub(super) struct File {
    pub base: Base,
    pub text: Option<String>,
}

impl File {
    fn version(&self) -> String {
        self.text.as_ref().map_or_else(
            || "absent".into(),
            |v| blake3::hash(v.as_bytes()).to_string(),
        )
    }
}

#[derive(Default, Clone, Serialize)]
pub(super) struct Workspace {
    pub revision: u32,
    pub files: BTreeMap<String, File>,
    pub proposal: Option<Proposal>,
    // Capturing a command result alone must never change a review digest.
    #[serde(skip)]
    capture: Option<Capture>,
    // Derived from the current revision's private observations. A read
    // never changes the manifest digest or adds another stored file copy.
    #[serde(skip)]
    reads: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "AgentProposal"))]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    pub revision: u32,
    pub message: String,
    pub title: String,
    pub body: String,
}

fn supported(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 512
        || path.chars().any(char::is_control)
        || path.contains(['\\', ':'])
        || !disclosure::file(path)
    {
        return false;
    }
    path.split('/').all(|part| {
        !part.is_empty()
            && part.len() <= 255
            && !part.ends_with(['.', ' '])
            && !matches!(
                part.to_ascii_lowercase().as_str(),
                ".github"
                    | ".crab"
                    | ".gitmodules"
                    | ".gitattributes"
                    | ".gitconfig"
                    | "codeowners"
                    | ".gitlab-ci.yml"
                    | ".circleci"
                    | ".husky"
            )
    })
}

// Leave room in the 24 KiB guest overlay for metadata and JSON escaping.
// Keep the guest's per-file check in sync.
const FILE_BYTES: usize = 20 * 1024;

fn ordinary(text: &str) -> bool {
    text.len() <= FILE_BYTES
        && !text.contains('\0')
        && disclosure::text(text)
        && matches!(
            crab_git::classify(text.as_bytes()),
            crab_git::PointerKind::NotAPointer
        )
}

pub(super) fn valid_outputs(paths: &[String]) -> bool {
    paths.len() <= 8
        && paths
            .iter()
            .enumerate()
            .all(|(i, path)| supported(path) && !paths[..i].contains(path))
}

impl Capture {
    fn checked(paths: &[String], data: &Value) -> Option<Self> {
        if paths.is_empty() || !valid_outputs(paths) {
            return None;
        }
        let files: BTreeMap<String, Generated> = serde_json::from_value(data.clone()).ok()?;
        if files.len() != paths.len()
            || paths.iter().any(|path| !files.contains_key(path))
            || files
                .values()
                .any(|f| !matches!(f.mode, 0o100644 | 0o100755) || !ordinary(&f.text))
            || files.values().map(|f| f.text.len()).sum::<usize>() > 8192
        {
            return None;
        }
        let encoded = serde_json::to_vec(data).ok()?;
        (encoded.len() <= 12288).then(|| Self {
            digest: blake3::hash(&encoded).to_string(),
            files,
        })
    }
}

pub(crate) fn capture(
    receipt: &mut Value,
    outputs: &Value,
    data: &Value,
    log: &Journal,
) -> serde_json::Result<()> {
    let paths: Vec<String> = serde_json::from_value(outputs.clone())?;
    if paths.is_empty() {
        return Ok(());
    }
    let Some(capture) = Capture::checked(&paths, data) else {
        receipt["omitted"] = json!("capture_refused");
        return Ok(());
    };
    receipt["capture"] = json!(capture.digest);
    receipt["outputs"] = outputs.clone();
    // Budget for the escaped public receipt, call ID, revision and metadata
    // before sealing any generated bytes into the bounded journal.
    let bytes = serde_json::to_vec(log)?.len()
        + serde_json::to_vec(data)?.len()
        + json!(receipt.to_string()).to_string().len()
        + 2048;
    if bytes > 63 * 1024 {
        if let Some(page) = receipt.as_object_mut() {
            page.remove("capture");
            page.remove("outputs");
        }
        receipt["omitted"] = json!("capture_limit");
        return Ok(());
    }
    receipt["captured_files"] = data.clone();
    Ok(())
}

type Read<T> = crab_remote_git::Result<T>;

pub(super) async fn base_file(
    snapshot: &RemoteGitSnapshot,
    op: &OperationContext,
    path: &str,
) -> Read<Option<File>> {
    if !supported(path) {
        return Ok(None);
    }
    let path = GitPath::new(path.as_bytes().to_vec())?;
    let Some(entry) = snapshot.entry(&path, op).await? else {
        return Ok(Some(File {
            base: Base {
                oid: None,
                mode: 0o100644,
                encoded_bytes: 4,
            },
            text: None,
        }));
    };
    if entry.kind != EntryKind::Blob {
        return Ok(None);
    }
    let Some(text) = code_index::text(entry.oid, op)
        .await?
        .filter(|text| ordinary(text))
    else {
        return Ok(None);
    };
    Ok(Some(File {
        base: Base {
            oid: Some(entry.oid.to_string()),
            mode: entry.mode.raw(),
            encoded_bytes: json!(text).to_string().len(),
        },
        text: Some(text),
    }))
}

// Workers hold the expanded journal. A continuation identifies an exact
// private observation, including when every name on the page was withheld.
fn listing_boundary(log: &Journal, seq: usize, directory: &str, revision: u32) -> Option<Vec<u8>> {
    let Record::Observation {
        result,
        listing_after: Some(after),
        ..
    } = log.records.get(seq.checked_sub(1)?)?
    else {
        return None;
    };
    let page: Value = serde_json::from_str(result).ok()?;
    if page["next"] != seq || page["directory"] != directory || page["revision"] != revision {
        return None;
    }
    STANDARD.decode(after).ok()
}

fn listing_page<'a>(
    paths: BTreeSet<&'a str>,
    mut upper: Option<&'a [u8]>,
    directory: &str,
    revision: u32,
    seq: usize,
) -> Value {
    let mut files: Vec<&str> = Vec::new();
    let mut remaining = 8192 - 2;
    for path in paths {
        let size = json!(path).to_string().len() + usize::from(!files.is_empty());
        if size > remaining || files.len() == 64 {
            upper = files.last().map(|p| p.as_bytes());
            break;
        }
        remaining -= size;
        files.push(path);
    }
    let mut page = json!({"revision":revision,"directory":directory,"files":files,"truncated":upper.is_some()});
    if let Some(path) = upper {
        // Bound the private part too, even for a path Git allows but
        // the workspace cannot represent.
        if path.len() > 4096 {
            return json!({"revision":revision,"omitted":"listing_limit"});
        }
        page["next"] = json!(seq);
        page["listing_after"] = json!(STANDARD.encode(path));
    }
    page
}

#[derive(Debug, PartialEq)]
pub(super) struct ReviewGroup {
    pub range: std::ops::Range<usize>,
    pub split: bool,
}

impl Workspace {
    pub fn load(log: &Journal) -> Result<Self> {
        let mut saved = Self::default();
        let records: Vec<_> = log.records.iter().filter(|r| r.in_context()).collect();
        for pair in records.windows(2) {
            if matches!(&pair[1], Record::Prompt { .. }) {
                saved.proposal = None;
            }
            let [
                Record::Decision {
                    part:
                        Part::ToolCall {
                            id,
                            name,
                            arguments,
                        },
                    ..
                },
                Record::Observation {
                    id: call,
                    result,
                    files,
                    ..
                },
            ] = pair
            else {
                continue;
            };
            if id != call {
                return Err(Error::Conflict);
            }
            let mut receipt: Value = serde_json::from_str(result)?;
            if name == "read_workspace" {
                if let Some(Value::String(text)) = receipt.get_mut("text").map(Value::take) {
                    let path = arguments["path"].as_str().ok_or(Error::Conflict)?;
                    if receipt["revision"] != saved.revision
                        || receipt["version"] != blake3::hash(text.as_bytes()).to_string()
                    {
                        return Err(Error::Conflict);
                    }
                    saved.reads.insert(path.into(), text);
                }
                continue;
            }
            if name == "run_command" {
                saved.capture = None;
                if files.is_some() || receipt.get("capture").is_some() {
                    let Some(Tool::RunCommand {
                        revision, outputs, ..
                    }) = gateway::tool(name, arguments)
                    else {
                        return Err(Error::Conflict);
                    };
                    let data = files.as_ref().ok_or(Error::Conflict)?;
                    let capture = Capture::checked(&outputs, data).ok_or(Error::Conflict)?;
                    if revision != saved.revision
                        || receipt["command_revision"] != revision
                        || receipt["exit"] != 0
                        || receipt["timeout"] != false
                        || receipt["capture"] != capture.digest
                        || receipt["outputs"] != json!(outputs)
                    {
                        return Err(Error::Conflict);
                    }
                    saved.capture = Some(capture);
                }
                continue;
            }
            if receipt["accepted"] != true {
                continue;
            }
            match gateway::tool(name, arguments).and_then(|tool| saved.resolve(tool)) {
                Some(Tool::EditFiles { revision, edits }) if revision == saved.revision => {
                    let bases: BTreeMap<String, Base> =
                        serde_json::from_value(receipt["bases"].clone())?;
                    saved = saved.apply(&edits, &bases).map_err(|_| Error::Conflict)?;
                }
                Some(Tool::ProposeChanges(proposal)) if proposal.revision == saved.revision => {
                    saved.proposal = Some(proposal)
                }
                _ => return Err(Error::Conflict),
            }
            if receipt["digest"] != saved.digest()? || receipt["file_count"] != saved.files.len() {
                return Err(Error::Conflict);
            }
        }
        Ok(saved)
    }

    fn digest(&self) -> Result<String> {
        Ok(blake3::hash(&serde_json::to_vec(self)?).to_string())
    }

    // Live imports and replay must bind the same paths and modes to the
    // last command at this revision. The model supplies no replacement bytes.
    pub fn resolve(&self, tool: Tool) -> Option<Tool> {
        let Tool::ImportFiles {
            revision,
            capture,
            files,
        } = tool
        else {
            return Some(tool);
        };
        let saved = self.capture.as_ref().filter(|c| c.digest == capture)?;
        if files.is_empty() || files.len() > 8 {
            return None;
        }
        let edits = files
            .into_iter()
            .map(|file| {
                let generated = saved.files.get(&file.path)?;
                Some(Edit {
                    path: file.path,
                    expected: file.expected,
                    text: generated.text.clone(),
                    find: None,
                    delete: false,
                    imported_mode: Some(generated.mode),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Tool::EditFiles { revision, edits })
    }

    // Consume the draft so a refused batch cannot leak partial mutations
    // to a later tool or a reconstructed review.
    fn apply(
        mut self,
        edits: &[Edit],
        bases: &BTreeMap<String, Base>,
    ) -> std::result::Result<Self, EditRefusal> {
        if edits.is_empty() || edits.len() > 8 || edits.iter().any(|e| !bases.contains_key(&e.path))
        {
            return Err(EditRefusal::InvalidOrOverlappingEdits);
        }
        let mut changed = false;
        for (path, base) in bases {
            let group: Vec<_> = edits.iter().filter(|e| &e.path == path).collect();
            let [edit, rest @ ..] = group.as_slice() else {
                return Err(EditRefusal::InvalidOrOverlappingEdits);
            };
            let text = edit.replacement(&self.reads, rest)?;
            if !supported(&edit.path)
                || edit.imported_mode.is_some_and(|mode| mode != base.mode)
                || base.encoded_bytes > 64 * 1024
                || !ordinary(&text)
                || (edit.delete && !text.is_empty())
            {
                return Err(EditRefusal::InvalidOrOverlappingEdits);
            }
            // Normalize against the pinned blob on both execution and replay.
            // A revert must free its review budget without another Git read.
            let text = (!edit.delete).then_some(text);
            let restored = match (&base.oid, &text) {
                (Some(oid), Some(bytes)) => {
                    let blob = crab_git::pointer_intent::blob_id(bytes.as_bytes())
                        .map_err(|_| EditRefusal::InvalidReplacement)?;
                    blob.to_string() == *oid
                }
                (None, None) => true,
                _ => false,
            };
            if restored {
                changed |= self.files.remove(path).is_some();
            } else if self.files.get(path).is_none_or(|file| file.text != text) {
                self.files.insert(
                    path.clone(),
                    File {
                        base: base.clone(),
                        text,
                    },
                );
                changed = true;
            }
        }
        if !changed {
            return Err(EditRefusal::UnchangedFiles);
        }
        if self.files.len() > 24
            || self.files.keys().any(|path| {
                path.match_indices('/')
                    .any(|(i, _)| self.files.contains_key(&path[..i]))
            })
        {
            return Err(EditRefusal::InvalidOrOverlappingEdits);
        }
        // The guest still receives the entire overlay in one command.
        if serde_json::to_vec(&self.files).map_or(true, |v| v.len() > 24 * 1024)
            || self.review_pages().is_none()
        {
            return Err(EditRefusal::ReviewLimit);
        }
        self.revision += 1;
        self.reads.clear();
        self.proposal = None;
        self.capture = None;
        Ok(self)
    }

    // Reserve 8 KiB for proposal and publication metadata. Plan from the
    // acknowledged sizes so a replacement page never needs to read Git.
    pub(super) fn review_pages(&self) -> Option<Vec<ReviewGroup>> {
        const PAGE: usize = 24 * 1024;
        let mut pages = Vec::new();
        let mut start = 0;
        let mut used = 0;
        let mut total = 0;
        for (index, (path, file)) in self.files.iter().enumerate() {
            // Count escaped values plus the JSON keys and delimiters of AgentFile.
            let values = (path, &file.base.oid, file.base.mode);
            let header = serde_json::to_vec(&values).ok()?.len() + 65;
            let before = file.base.encoded_bytes;
            let after = serde_json::to_vec(&file.text).ok()?.len();
            let bytes = header + before + after;
            total += bytes;
            if total > 2 * PAGE {
                return None;
            }
            if used > 0 && used + bytes > PAGE {
                pages.push(ReviewGroup {
                    range: start..index,
                    split: false,
                });
                start = index;
                used = 0;
            }
            if bytes > PAGE {
                // A split always has two real texts. Never turn a missing
                // side into an apparent addition or deletion.
                if file.base.oid.is_none()
                    || file.text.is_none()
                    || header + before.max(after) + 5 > PAGE
                {
                    return None;
                }
                pages.push(ReviewGroup {
                    range: index..index + 1,
                    split: true,
                });
                start = index + 1;
            } else {
                used += bytes;
            }
        }
        if used > 0 || pages.is_empty() {
            pages.push(ReviewGroup {
                range: start..self.files.len(),
                split: false,
            });
        }
        Some(pages)
    }

    pub async fn run(
        mut self,
        snapshot: &RemoteGitSnapshot,
        op: &OperationContext,
        tool: &Tool,
        log: &Journal,
    ) -> Read<Value> {
        let revision = self.revision;
        let refused = |reason: &str| json!({"revision":revision,"omitted":reason});
        let mut bases = BTreeMap::new();
        match tool {
            Tool::ListFiles { directory, cursor } => {
                if !directory.is_empty() && !supported(directory) {
                    return Ok(refused("unsupported_path"));
                }
                let after = match cursor {
                    None => None,
                    Some(seq) => {
                        let Some(path) = listing_boundary(log, *seq, directory, revision) else {
                            return Ok(refused("stale_listing"));
                        };
                        Some(path)
                    }
                };
                let prefix = if directory.is_empty() {
                    String::new()
                } else {
                    format!("{directory}/")
                };
                let request = TreeListingRequest::new(
                    prefix.as_bytes().to_vec(),
                    after.clone().map(Into::into),
                    None,
                    64,
                )?;
                let listing = snapshot.list_tree_blobs(&request, op).await?;
                // An overlay addition beyond the last Git item belongs to a
                // later page. Emitting it now would skip intervening blobs.
                let upper = listing
                    .items
                    .last()
                    .filter(|_| listing.has_more)
                    .map(|item| item.path());
                let mut paths = BTreeSet::new();
                for item in &listing.items {
                    if let Ok(path) = std::str::from_utf8(item.path())
                        && supported(path)
                    {
                        paths.insert(path);
                    }
                }
                for (path, file) in &self.files {
                    if !path.starts_with(&prefix)
                        || after.as_deref().is_some_and(|lo| path.as_bytes() <= lo)
                        || upper.is_some_and(|hi| path.as_bytes() > hi)
                    {
                        continue;
                    }
                    if file.text.is_some() {
                        paths.insert(path);
                    } else {
                        paths.remove(path.as_str());
                    }
                }
                return Ok(listing_page(
                    paths,
                    upper,
                    directory,
                    revision,
                    log.revision() + 1,
                ));
            }
            Tool::ReadWorkspace { path } => {
                let file = match self.files.remove(path) {
                    Some(file) => file,
                    None => match base_file(snapshot, op, path).await? {
                        Some(file) => file,
                        None => return Ok(refused("unsupported_file")),
                    },
                };
                return Ok(json!({"revision":revision,"version":file.version(),"text":file.text}));
            }
            Tool::EditFiles {
                revision: expected,
                edits,
            } => {
                if revision != *expected {
                    return Ok(refused("stale_revision"));
                }
                if edits.is_empty() || edits.len() > 8 {
                    return Ok(refused("invalid_or_overlapping_edits"));
                }
                for edit in edits {
                    // Multiple passages share one Git lookup and one base
                    // receipt. apply checks each expected version on replay too.
                    if bases.contains_key(&edit.path) {
                        continue;
                    }
                    let file = match self.files.get(&edit.path) {
                        Some(file) => file.clone(),
                        None => match base_file(snapshot, op, &edit.path).await? {
                            Some(file) => file,
                            None => return Ok(refused("unsupported_file")),
                        },
                    };
                    if file.version() != edit.expected || (edit.delete && file.text.is_none()) {
                        return Ok(refused("stale_file"));
                    }
                    if edit
                        .imported_mode
                        .is_some_and(|mode| mode != file.base.mode)
                    {
                        return Ok(refused("unsupported_mode_change"));
                    }
                    bases.insert(edit.path.clone(), file.base);
                }
                self = match self.apply(edits, &bases) {
                    Ok(updated) => updated,
                    Err(reason) => return Ok(json!({"revision":revision,"omitted":reason})),
                };
            }
            Tool::ProposeChanges(proposal) => {
                if proposal.revision != revision || self.files.is_empty() {
                    return Ok(refused("stale_or_empty_proposal"));
                }
                if proposal.title.trim().is_empty()
                    || proposal.title.chars().any(char::is_control)
                    || proposal.title.len() > 128
                    || crate::api::contents::validate_message(&proposal.message).is_err()
                    || proposal.message.trim() != proposal.message
                    || proposal.body.contains('\0')
                    || json!(proposal).to_string().len() > 4096
                    || proposal.body.len() > 2048
                    || [&proposal.message, &proposal.title, &proposal.body]
                        .iter()
                        .any(|s| !disclosure::text(s))
                {
                    return Ok(refused("invalid_proposal"));
                }
                self.proposal = Some(proposal.clone());
            }
            _ => return Ok(refused("unsupported_tool")),
        }
        let Ok(digest) = self.digest() else {
            return Ok(refused("invalid_manifest"));
        };
        let imported = matches!(tool, Tool::EditFiles { edits, .. } if edits.iter().any(|e| e.imported_mode.is_some()));
        let mut page = json!({"accepted":true,"revision":self.revision,"digest":digest,
            "file_count":self.files.len(),"bases":bases});
        if imported {
            page["imported"] = json!(bases.keys().collect::<Vec<_>>());
        }
        Ok(page)
    }
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
