use super::{Error, FileRange, Result, Source, Writer, disclosure, views::AgentIssue};
use crate::{api::code_search::Literal, repository::code_index};
use crab_remote_git::{EntryKind, GitPath, OperationKind, Revision};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

const PAGE: usize = 32 * 1024;

#[derive(Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Tool {
    #[serde(skip)]
    Verify,
    #[serde(skip)]
    Comparison {
        base: String,
    },
    RunCommand {
        revision: u32,
        command: String,
        #[serde(default)]
        outputs: Vec<String>,
    },
    ImportFiles {
        revision: u32,
        capture: String,
        files: Vec<super::workspace::Import>,
    },
    ListFiles {
        directory: String,
        cursor: Option<usize>,
    },
    ReadWorkspace {
        path: String,
        start: Option<usize>,
        offset: Option<usize>,
    },
    EditFiles {
        revision: u32,
        edits: Vec<super::workspace::Edit>,
    },
    ProposeChanges(super::workspace::Proposal),
    SearchCode {
        query: String,
        #[serde(default)]
        directory: String,
    },
    ReadFile(FileRange),
    ReadIssue {
        number: u64,
    },
}

pub(super) fn segment(path: &str) -> String {
    url::form_urlencoded::byte_serialize(path.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

fn citation(base: &str, path: &str, start: usize, end: usize, text: &str) -> Value {
    let encoded = path.split('/').map(segment).collect::<Vec<_>>().join("/");
    json!({"path":path,"start":start,"end":end,"text":text,
        "url":format!("{base}/{encoded}#L{start}-L{end}")})
}

pub(super) fn excerpt(text: &str, start: usize, end: usize) -> (String, usize, bool) {
    let mut out = String::new();
    let mut last = start - 1;
    for (index, line) in text.lines().enumerate().skip(start - 1) {
        if index >= end {
            return (out, last, true);
        }
        if last >= start {
            out.push('\n');
        }
        let available = 4096 - out.len();
        let take = line.floor_char_boundary(available.min(line.len()));
        out.push_str(&line[..take]);
        last = index + 1;
        if take < line.len() || out.len() >= 4096 {
            return (out, last, true);
        }
    }
    (out, last, start > 1)
}

impl Writer<'_> {
    // Preview and tool disclosure must use identical bytes. Screen the
    // entire issue before slicing so a partial credential cannot escape.
    pub(super) async fn issue_excerpt(
        &self,
        number: u64,
        version: u64,
    ) -> Result<Option<AgentIssue>> {
        let issue = self.issue(number).await?;
        if issue.version != version {
            return Err(Error::Conflict);
        }
        if !disclosure::text(&issue.title) || !disclosure::text(&issue.body) {
            return Ok(None);
        }
        let (body, _, truncated) = excerpt(&issue.body, 1, 100);
        Ok(Some(AgentIssue {
            number,
            version,
            title: issue.title,
            body,
            truncated,
        }))
    }
}

pub(super) async fn read(
    writer: &Writer<'_>,
    source: &Source,
    tool: Tool,
    log: Option<&crate::cells::agents::Journal>,
) -> Result<Value> {
    let workspace = if matches!(
        &tool,
        Tool::ListFiles { .. }
            | Tool::ReadWorkspace { .. }
            | Tool::EditFiles { .. }
            | Tool::ImportFiles { .. }
            | Tool::ProposeChanges(_)
    ) {
        let log = log
            .filter(|_| source.capture.is_some())
            .ok_or(Error::NotFound)?;
        Some((super::workspace::Workspace::load(log)?, log))
    } else {
        None
    };
    let tool = if let Some((saved, _)) = &workspace {
        let Some(resolved) = saved.resolve(tool) else {
            return Ok(json!({"revision":saved.revision,"omitted":"capture_unavailable"}));
        };
        resolved
    } else {
        tool
    };
    let server = writer.server;
    let repo = &writer.repo;
    let root = format!(
        "/{}/{}",
        segment(&repo.config.owner),
        segment(&repo.config.name)
    );
    let head = &source.head;
    let base = format!("{root}/blob/{head}");
    let revision = Revision::from_oid_hex(head).map_err(crate::Error::from)?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let git = repo
        .open_current(server, Default::default(), &cancel)
        .await?;
    let mut limits = server.options.operation_limits();
    limits.max_duration = limits.max_duration.min(Duration::from_secs(10));
    limits.max_storage_requests = limits.max_storage_requests.min(128);
    limits.max_logical_objects = limits.max_logical_objects.min(1024);
    limits.max_history_commits = limits.max_history_commits.min(512);
    limits.max_inflated_bytes = limits.max_inflated_bytes.min(16 << 20);
    limits.max_fetched_bytes = limits.max_fetched_bytes.min(16 << 20);
    limits.max_response_bytes = limits.max_response_bytes.min(8 << 20);
    let search = match &tool {
        Tool::SearchCode { query, directory } => {
            Some(Literal::new(query, directory, disclosure::text)?)
        }
        _ => None,
    };
    let path = match &tool {
        Tool::ReadFile(file) => {
            if !file.valid() {
                return Err(Error::Invalid("Invalid file path or line range"));
            }
            Some(
                GitPath::new(file.path.as_bytes().to_vec())
                    .map_err(|_| Error::Invalid("Invalid file path"))?,
            )
        }
        _ => None,
    };
    if let Some(key) = source.capture
        && (key.repository != repo.id
            || repo
                .ref_oid(&crate::git::agent_root(key.session))
                .await?
                .as_ref()
                != Some(head))
    {
        return Ok(json!({"omitted":"source_unavailable"}));
    }
    let kind = if matches!(tool, Tool::Comparison { .. }) {
        OperationKind::Compare
    } else {
        OperationKind::Content
    };
    let op = git
        .operation_with_limits(kind, &cancel, limits)
        .await
        .map_err(crate::Error::from)?;
    // Only a server-bound Develop source can use a private root. An Ask
    // revision must remain reachable through ordinary visible refs.
    let result = async {
        let snapshot = match (source.capture, &revision) {
            (Some(_), Revision::Commit(oid)) => git.snapshot_retained(*oid, &op).await?,
            _ => git.snapshot(&revision, &op).await?,
        };
        if let Tool::Comparison { base } = &tool {
            let tip = git.snapshot(&Revision::from_oid_hex(base)?, &op).await?;
            let ancestor =
                crate::api::query::merge_base_snapshot(&git, &tip, &snapshot, &op).await?;
            let delta = snapshot.compare(&ancestor, &op).await?;
            let mut changes = Vec::new();
            // Count the brackets and only the commas between entries.
            let mut remaining = 8192 - 2;
            let total = delta.changes.len();
            for change in delta.changes {
                let Ok(path) = std::str::from_utf8(change.path.as_bytes()) else {
                    continue;
                };
                if path.len() > 1024
                    || path.chars().any(char::is_control)
                    || !disclosure::file(path)
                {
                    continue;
                }
                let item = json!({"path":path,"kind":format!("{:?}",change.kind)});
                let size = item.to_string().len() + usize::from(!changes.is_empty());
                if size > remaining || changes.len() == 64 {
                    break;
                }
                remaining -= size;
                changes.push(item);
            }
            return Ok(
                json!({"base":base,"merge_base":ancestor.commit_oid().to_string(),
                "truncated":changes.len() != total,"changes":changes}),
            );
        }
        if let Some((workspace, log)) = workspace {
            return workspace.run(&snapshot, &op, &tool, log).await;
        }
        if let Some(search) = search {
            let found = search.scan(repo, &snapshot, &op).await?;
            let mut items = Vec::new();
            let mut truncated = found.truncated;
            let mut skipped = found.skipped;
            let mut remaining = PAGE - 1024;
            for (name, line, text) in found.lines {
                if !disclosure::file(&name) {
                    skipped += 1;
                    continue;
                }
                let item = citation(&base, &name, line, line, &text);
                let size = item.to_string().len() + 1;
                if size > remaining {
                    truncated = true;
                    break;
                }
                remaining -= size;
                items.push(item);
            }
            return Ok(json!({"items":items,"skipped":skipped,"truncated":truncated}));
        }
        if let (
            Some(path),
            Tool::ReadFile(FileRange {
                path: name,
                start,
                end,
            }),
        ) = (path, &tool)
        {
            let Some(entry) = snapshot
                .entry(&path, &op)
                .await?
                .filter(|e| e.kind == EntryKind::Blob)
            else {
                return Ok(json!({"omitted":"missing_or_non_file"}));
            };
            let Some(text) = code_index::text(entry.oid, &op).await? else {
                return Ok(json!({"omitted":"binary_pointer_or_oversized"}));
            };
            if !disclosure::file(name) || !disclosure::text(&text) {
                return Ok(json!({"omitted":"sensitive_file"}));
            }
            let (text, last, truncated) = excerpt(&text, *start, *end);
            if last < *start {
                return Ok(json!({"omitted":"range_outside_file"}));
            }
            return Ok(
                json!({"item":citation(&base,name,*start,last,&text),"truncated":truncated}),
            );
        }
        Ok(Value::Null)
    }
    .await;
    let mut page = match op.finish(result).await {
        Ok(page) => page,
        Err(
            crab_remote_git::Error::Revision { .. } | crab_remote_git::Error::SnapshotUnavailable,
        ) => return Ok(json!({"omitted":"source_unavailable"})),
        Err(crab_remote_git::Error::LimitExceeded { .. }) => {
            return Ok(json!({"omitted":"read_limit"}));
        }
        Err(
            crab_remote_git::Error::PathNotFound
            | crab_remote_git::Error::PathComponentNotTree { .. },
        ) => return Ok(json!({"omitted":"missing_path"})),
        Err(error) => return Err(crate::Error::from(error).into()),
    };
    if let Tool::ReadIssue { number } = tool {
        let Some((selected, version)) = source.issue.filter(|(id, _)| *id == number) else {
            return Err(Error::NotFound);
        };
        let Some(issue) = writer.issue_excerpt(selected, version).await? else {
            return Ok(json!({"omitted":"sensitive_issue"}));
        };
        page = serde_json::to_value(issue)?;
        page["url"] = json!(format!("{root}/issues/{selected}"));
    }
    page["commit"] = json!(head);
    page["commit_url"] = json!(format!("{root}/commit/{head}"));
    if serde_json::to_vec(&page)?.len() > PAGE {
        return Ok(json!({"omitted":"page_limit"}));
    }
    Ok(page)
}
