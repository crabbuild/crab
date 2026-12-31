//! Public projections. A journal can contain raw provider arguments and private tool text.
use crate::cells::agents::{Failure, Journal, Part, Record, Source, Usage};
use serde::Serialize;
use uuid::Uuid;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentLimits {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub spend_microusd: u64,
    pub organization_spend_microusd: Option<u64>,
    pub organization_actor_spend_microusd: Option<u64>,
    pub tool_calls: u8,
    pub prompt_bytes: usize,
    pub page_bytes: usize,
    pub queued_seconds: u32,
    pub session_minutes: u16,
    pub command_seconds: Option<u16>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentProfileView {
    pub id: String,
    pub model: String,
    pub destination: String,
    pub retention: String,
    pub tools: Vec<String>,
    pub model_execution: bool,
    pub limits: AgentLimits,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentProfileSelection {
    pub revision: Option<Uuid>,
    pub catalog: String,
    pub profiles: Vec<AgentProfileView>,
    pub selected: Vec<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentCapabilities {
    pub profiles: Vec<AgentProfileView>,
    pub source_preview: bool,
    pub model_execution: bool,
    pub disabled_reason: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentIssue {
    pub number: u64,
    pub version: u64,
    pub title: String,
    pub body: String,
    pub truncated: bool,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentSource {
    develop: bool,
    branch: String,
    commit: String,
    issue: Option<u64>,
    issue_version: Option<u64>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentSessionView {
    pub session_id: Uuid,
    profile: String,
    model_execution: bool,
    title: String,
    status: String,
    revision: usize,
    last_seq: usize,
    resumable: bool,
    usage: Usage,
    tool_calls: u8,
    remaining_turns: usize,
    source: AgentSource,
    pub updated_ms: i64,
    expires_ms: i64,
}

impl AgentSessionView {
    pub(super) fn new(id: Uuid, permit: super::Permit<'_>, source: Source, log: &Journal) -> Self {
        let title = log
            .archive
            .title
            .clone()
            .unwrap_or_else(|| match log.records.first() {
                Some(Record::Prompt { prompt, .. }) => prompt.trim().chars().take(100).collect(),
                _ => String::new(),
            });
        Self {
            session_id: id,
            profile: permit.profile.id.clone(),
            model_execution: true,
            title,
            status: log.status().into(),
            revision: log.revision(),
            last_seq: log.revision(),
            resumable: log.resumable(),
            usage: log.usage(),
            tool_calls: permit.tool_calls,
            remaining_turns: log.remaining_turns(),
            source: AgentSource {
                develop: source.capture.is_some(),
                branch: source.branch,
                commit: source.head,
                issue: source.issue.map(|i| i.0),
                issue_version: source.issue.map(|i| i.1),
            },
            updated_ms: log.updated_ms,
            expires_ms: log.deadline,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentCitation {
    label: String,
    url: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum AgentEvent {
    User {
        seq: usize,
        request_id: Uuid,
        text: String,
    },
    Reserved {
        seq: usize,
        maximum: Usage,
    },
    Assistant {
        seq: usize,
        text: String,
        usage: Usage,
    },
    AnswerContext {
        seq: usize,
        text: String,
    },
    FileContext {
        seq: usize,
        source: AgentCitation,
        text: String,
        truncated: bool,
    },
    ToolCall {
        seq: usize,
        tool: String,
        usage: Usage,
    },
    CommandCall {
        seq: usize,
        revision: u32,
        command: String,
        usage: Usage,
    },
    CommandResult {
        seq: usize,
        revision: u32,
        exit: Option<i32>,
        output: Option<String>,
        timeout: bool,
        truncated: bool,
        omitted: Option<String>,
        outputs: Vec<String>,
    },
    Workspace {
        seq: usize,
        revision: u32,
        file_count: usize,
        edited: Vec<String>,
        imported: Vec<String>,
    },
    WorkspaceRead {
        seq: usize,
        revision: u32,
        path: String,
        version: String,
        text: Option<String>,
        offset: Option<usize>,
        next: Option<usize>,
    },
    FileList {
        seq: usize,
        revision: u32,
        directory: String,
        files: Vec<String>,
        truncated: bool,
    },
    ToolResult {
        seq: usize,
        sources: Vec<AgentCitation>,
        omitted: Option<String>,
        truncated: bool,
    },
    Waiting {
        seq: usize,
        question: String,
        choices: Vec<String>,
    },
    Answered {
        seq: usize,
        request_id: Uuid,
        text: String,
    },
    Resumed {
        seq: usize,
        request_id: Uuid,
    },
    Completed {
        seq: usize,
    },
    Interrupted {
        seq: usize,
        reason: Failure,
    },
}

impl AgentEvent {
    pub(super) fn project(seq: usize, record: &Record) -> serde_json::Result<Self> {
        Ok(match record {
            Record::Prompt { request_id, prompt } => Self::User {
                seq,
                request_id: *request_id,
                text: prompt.clone(),
            },
            Record::Reserved { maximum, .. } => Self::Reserved {
                seq,
                maximum: *maximum,
            },
            Record::Decision {
                part: Part::Text { text },
                usage,
                ..
            } => Self::Assistant {
                seq,
                text: text.clone(),
                usage: *usage,
            },
            Record::Decision {
                part: Part::ToolCall {
                    name, arguments, ..
                },
                usage,
                ..
            } if name == "run_command" => Self::CommandCall {
                seq,
                revision: serde_json::from_value(arguments["revision"].clone())?,
                command: arguments["command"]
                    .as_str()
                    .filter(|v| super::valid_command(v))
                    .unwrap_or("Command withheld")
                    .into(),
                usage: *usage,
            },
            Record::Decision {
                part: Part::ToolCall { name, .. },
                usage,
                ..
            } => Self::ToolCall {
                seq,
                tool: name.clone(),
                usage: *usage,
            },
            Record::Attachment { result } | Record::Observation { result, .. } => {
                let page: serde_json::Value = serde_json::from_str(result)?;
                if let Some(text) = page["ask_answer"].as_str() {
                    return Ok(Self::AnswerContext {
                        seq,
                        text: text.into(),
                    });
                }
                if let Some(revision) = page.get("command_revision") {
                    return Ok(Self::CommandResult {
                        seq,
                        revision: serde_json::from_value(revision.clone())?,
                        exit: serde_json::from_value(page["exit"].clone())?,
                        output: page["output"].as_str().map(str::to_owned),
                        timeout: page["timeout"] == true,
                        truncated: page["truncated"] == true,
                        omitted: page["omitted"].as_str().map(str::to_owned),
                        outputs: page
                            .get("outputs")
                            .cloned()
                            .map(serde_json::from_value)
                            .transpose()?
                            .unwrap_or_default(),
                    });
                }
                // Only project the observation sent to Pi. A private snapshot
                // can contain bytes outside every excerpt the agent read.
                if matches!(record, Record::Observation { .. })
                    && let Some(path) = page["workspace_path"].as_str()
                {
                    return Ok(Self::WorkspaceRead {
                        seq,
                        revision: serde_json::from_value(page["revision"].clone())?,
                        path: path.into(),
                        version: serde_json::from_value(page["version"].clone())?,
                        text: serde_json::from_value(page["text"].clone())?,
                        offset: serde_json::from_value(page["offset"].clone())?,
                        next: serde_json::from_value(page["next"].clone())?,
                    });
                }
                if let Some(directory) = page["directory"].as_str()
                    && page["files"].is_array()
                {
                    return Ok(Self::FileList {
                        seq,
                        revision: serde_json::from_value(page["revision"].clone())?,
                        directory: directory.to_owned(),
                        files: serde_json::from_value(page["files"].clone())?,
                        truncated: page["truncated"] == true,
                    });
                }
                if page["accepted"] == true
                    && let Some(bases) = page["bases"].as_object()
                    && !bases.is_empty()
                {
                    let paths = bases.keys().cloned().collect();
                    let (edited, imported) = if page["imported"].is_array() {
                        (Vec::new(), paths)
                    } else {
                        (paths, Vec::new())
                    };
                    return Ok(Self::Workspace {
                        seq,
                        revision: serde_json::from_value(page["revision"].clone())?,
                        file_count: serde_json::from_value(page["file_count"].clone())?,
                        edited,
                        imported,
                    });
                }
                let citation = |item: &serde_json::Value| {
                    let url = item["url"].as_str()?.to_owned();
                    let label = if let Some(label) = item["label"].as_str() {
                        label.to_owned()
                    } else if let Some(path) = item["path"].as_str() {
                        format!("{path}:{}–{}", item["start"], item["end"])
                    } else {
                        format!("Issue #{}", item["number"])
                    };
                    Some(AgentCitation { label, url })
                };
                // read_file and an explicit attachment share the same page shape.
                // Only replay text the author selected, never ordinary tool reads.
                if matches!(record, Record::Attachment { .. })
                    && let Some(item) = page.get("item")
                    && let Some(source) = citation(item)
                {
                    return Ok(Self::FileContext {
                        seq,
                        source,
                        text: serde_json::from_value(item["text"].clone())?,
                        truncated: page["truncated"] == true,
                    });
                }
                let sources = page["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(page.get("item"))
                    .chain(std::iter::once(&page))
                    .filter_map(citation)
                    .take(6)
                    .collect();
                Self::ToolResult {
                    seq,
                    sources,
                    omitted: page["omitted"].as_str().map(str::to_owned),
                    truncated: page["truncated"] == true
                        || page["items"].as_array().is_some_and(|v| v.len() > 6),
                }
            }
            Record::Waiting(q) => Self::Waiting {
                seq,
                question: q.question.clone(),
                choices: q.choices.clone(),
            },
            Record::Resumed {
                request_id,
                answer: Some((_, text)),
            } => Self::Answered {
                seq,
                request_id: *request_id,
                text: text.clone(),
            },
            Record::Resumed {
                request_id,
                answer: None,
            } => Self::Resumed {
                seq,
                request_id: *request_id,
            },
            Record::Done => Self::Completed { seq },
            Record::Interrupted(reason) => Self::Interrupted {
                seq,
                reason: *reason,
            },
        })
    }
}
