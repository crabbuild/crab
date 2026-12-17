use super::{
    Error, Result,
    collaboration::{DETAILS, Kind, List, Repository, SUMMARY, Search, field},
};
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};

#[derive(ValueEnum, Clone, Copy)]
pub enum Reason {
    Completed,
    NotPlanned,
}

#[derive(Subcommand)]
pub enum Issue {
    /// Open an issue, resolving labels and assignees in this repository.
    Create {
        #[arg(long, short = 't')]
        title: String,
        #[arg(long, short = 'b', default_value = "")]
        body: String,
        #[arg(long = "label", short = 'l', value_delimiter = ',')]
        labels: Vec<String>,
        #[arg(long = "assignee", short = 'a', value_delimiter = ',')]
        assignees: Vec<String>,
    },
    /// List issues, excluding pull requests.
    List(List),
    /// Show open issues you authored or are assigned in this repository.
    Status,
    /// Inspect one issue.
    View { number: u32 },
    /// Update issue text or membership of labels and assignees.
    Edit {
        number: u32,
        #[arg(long, short = 't')]
        title: Option<String>,
        #[arg(long, short = 'b')]
        body: Option<String>,
        #[arg(long = "add-label", value_delimiter = ',')]
        add_labels: Vec<String>,
        #[arg(long = "remove-label", value_delimiter = ',')]
        remove_labels: Vec<String>,
        #[arg(long = "add-assignee", value_delimiter = ',')]
        add_assignees: Vec<String>,
        #[arg(long = "remove-assignee", value_delimiter = ',')]
        remove_assignees: Vec<String>,
    },
    /// Add an issue comment.
    Comment {
        number: u32,
        #[arg(short = 'b', long)]
        body: String,
    },
    /// Close an issue.
    Close {
        number: u32,
        #[arg(short = 'r', long, default_value = "completed")]
        reason: Reason,
    },
    /// Reopen an issue.
    Reopen { number: u32 },
}

impl Issue {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::List(_) => "server.issue.list",
            Self::Status => "server.issue.status",
            Self::Create { .. } => "server.issue.create",
            Self::Edit { .. } => "server.issue.edit",
            Self::View { .. } => "server.issue.view",
            Self::Comment { .. } => "server.issue.comment",
            Self::Close { .. } => "server.issue.close",
            Self::Reopen { .. } => "server.issue.reopen",
        }
    }

    pub(super) async fn run(self, repo: &Repository<'_>) -> Result<Value> {
        let number = match &self {
            Self::Status => return Search::issue_status(repo).await,
            Self::List(list) => return list.run(repo, Kind::Issue).await,
            Self::Create {
                title,
                body,
                labels,
                assignees,
            } => {
                let data = repo.read("", "id", json!({})).await?;
                let mut input =
                    json!({"repositoryId":field(&data,"id")?,"title":title,"body":body});
                metadata(repo, &mut input, &Value::Null, labels, &[], assignees, &[]).await?;
                return change(repo, "createIssue", input).await;
            }
            Self::View { number }
            | Self::Edit { number, .. }
            | Self::Comment { number, .. }
            | Self::Close { number, .. }
            | Self::Reopen { number } => *number,
        };
        let issue = repo.item(Kind::Issue, number).await?;
        let id = field(&issue, "id")?;
        match self {
            Self::Comment { body, .. } => repo.comment(id, &body).await,
            Self::Close { reason, .. } => {
                let reason = match reason {
                    Reason::Completed => "COMPLETED",
                    Reason::NotPlanned => "NOT_PLANNED",
                };
                change(
                    repo,
                    "closeIssue",
                    json!({"issueId":id,"stateReason":reason}),
                )
                .await
            }
            Self::Reopen { .. } => change(repo, "reopenIssue", json!({"issueId":id})).await,
            Self::Edit {
                title,
                body,
                add_labels,
                remove_labels,
                add_assignees,
                remove_assignees,
                ..
            } => {
                let mut input = json!({"id":id});
                if let Some(value) = title {
                    input["title"] = json!(value);
                }
                if let Some(value) = body {
                    input["body"] = json!(value);
                }
                metadata(
                    repo,
                    &mut input,
                    &issue,
                    &add_labels,
                    &remove_labels,
                    &add_assignees,
                    &remove_assignees,
                )
                .await?;
                if input == json!({"id":id}) {
                    return Err(Error::Input("Specify an issue change"));
                }
                change(repo, "updateIssue", input).await
            }
            _ => Ok(issue),
        }
    }
}

async fn change(repo: &Repository<'_>, operation: &str, input: Value) -> Result<Value> {
    let selection = format!("issue {{ {SUMMARY} {DETAILS} stateReason }}");
    let mut data = repo.mutate(operation, input, &selection).await?;
    let issue = data["issue"].take();
    field(&issue, "id")?;
    Ok(issue)
}

async fn metadata(
    repo: &Repository<'_>,
    input: &mut Value,
    current: &Value,
    labels: &[String],
    remove_labels: &[String],
    assignees: &[String],
    remove_assignees: &[String],
) -> Result<()> {
    for (key, source, property, out, add, remove) in [
        (
            "labels",
            "labels(first:$first,after:$after)",
            "name",
            "labelIds",
            labels,
            remove_labels,
        ),
        (
            "assignees",
            "assignableUsers(first:$first,after:$after)",
            "login",
            "assigneeIds",
            assignees,
            remove_assignees,
        ),
    ] {
        if add.is_empty() && remove.is_empty() {
            continue;
        }
        let mut selected = std::collections::BTreeMap::new();
        if !current.is_null() {
            let connection = &current[key];
            if connection["pageInfo"]["hasNextPage"] != false {
                return Err(Error::Invalid(
                    "Cannot edit an incomplete metadata selection",
                ));
            }
            for item in connection["nodes"]
                .as_array()
                .ok_or(Error::Invalid("Missing issue metadata"))?
            {
                selected.insert(
                    field(item, property)?.to_lowercase(),
                    field(item, "id")?.to_owned(),
                );
            }
        }
        for name in remove {
            if selected.remove(&name.to_lowercase()).is_none() {
                return Err(Error::Input("Label or assignee is not on the issue"));
            }
        }
        if !add.is_empty() {
            let candidates = repo
                .pages("", source, &format!("id {property}"), json!({}), 1000)
                .await?;
            let nodes = candidates["items"]
                .as_array()
                .ok_or(Error::Invalid("Missing repository metadata"))?;
            for name in add {
                if remove.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                    return Err(Error::Input("Cannot both add and remove the same value"));
                }
                let item = nodes
                    .iter()
                    .find(|v| {
                        v[property]
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case(name))
                    })
                    .ok_or(Error::Input("Unknown label or assignee in this repository"))?;
                selected.insert(name.to_lowercase(), field(item, "id")?.to_owned());
            }
        }
        input[out] = json!(selected.into_values().collect::<Vec<_>>());
    }
    Ok(())
}
