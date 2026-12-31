use super::{
    Error, Result,
    collaboration::{DETAILS, Kind, List, Repository, SUMMARY, field, issue_status},
    discussion::{LockOptions, set_lock},
};
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(ValueEnum, Clone, Copy)]
pub enum Reason {
    Completed,
    NotPlanned,
}

#[derive(Subcommand)]
pub enum Issue {
    /// Create a linked branch from a server branch, or list existing links.
    Develop {
        number: u32,
        #[arg(short = 'n', long, conflicts_with = "list")]
        name: Option<String>,
        #[arg(short = 'b', long, conflicts_with = "list")]
        base: Option<String>,
        #[arg(short = 'l', long)]
        list: bool,
    },
    /// Restrict replies to moderators.
    Lock {
        number: u32,
        #[command(flatten)]
        options: LockOptions,
    },
    /// Reopen the conversation to participants.
    Unlock { number: u32 },
    /// Pin this issue without replacing other pins.
    Pin { number: u32 },
    /// Remove an issue from the pinned list.
    Unpin { number: u32 },
    /// Preview a transfer, confirm with --yes or omit the destination to follow a move.
    Transfer {
        number: u32,
        #[arg(value_name = "OWNER/REPO")]
        destination: Option<String>,
        #[arg(
            short = 'y',
            long,
            requires = "destination",
            conflicts_with = "preview"
        )]
        yes: bool,
        #[arg(long, requires = "destination")]
        preview: bool,
    },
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
            Self::Develop { .. } => "server.issue.develop",
            Self::Lock { .. } => "server.issue.lock",
            Self::Unlock { .. } => "server.issue.unlock",
            Self::Pin { .. } => "server.issue.pin",
            Self::Unpin { .. } => "server.issue.unpin",
            Self::Transfer { .. } => "server.issue.transfer",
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
            Self::Lock { number, options } => {
                return set_lock(repo, "issues", *number, Some(options)).await;
            }
            Self::Unlock { number } => return set_lock(repo, "issues", *number, None).await,
            Self::Develop {
                number,
                name,
                base,
                list,
            } => return develop(repo, *number, name.as_deref(), base.as_deref(), *list).await,
            Self::Pin { number } | Self::Unpin { number } => {
                return pin(repo, *number, matches!(self, Self::Pin { .. })).await;
            }
            Self::Transfer {
                number,
                destination,
                yes,
                ..
            } => return transfer(repo, *number, destination.as_deref(), *yes).await,
            Self::Status => return issue_status(repo).await,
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
        let fields = if matches!(self, Self::View { .. } | Self::Edit { .. }) {
            format!("{SUMMARY} {DETAILS}")
        } else {
            "id number".to_owned()
        };
        let issue = repo.item(Kind::Issue, number, &fields).await?;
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

async fn develop(
    repo: &Repository<'_>,
    number: u32,
    name: Option<&str>,
    base: Option<&str>,
    list: bool,
) -> Result<Value> {
    let preview = repo
        .preview("issues", number, "develop", base.map(|s| ("branch", s)))
        .await?;
    if list {
        let links = &preview.data["branches"];
        let mut items = links["items"]
            .as_array()
            .ok_or(Error::Invalid("Missing development branches"))?
            .clone();
        for item in &mut items {
            item["name"] = json!(field(item, "reference")?);
            item["state"] = json!(if item["exists"] == true {
                "linked"
            } else {
                "missing"
            });
        }
        return Ok(json!({"items":items,"pending":links["pending"]}));
    }
    let default_name = format!("issue-{number}");
    let name = name.unwrap_or(&default_name);
    let source = field(&preview.data["source"], "oid")?;
    let input = json!({
        "name": name, "source_oid":source, "repository":preview.id, "request_id":Uuid::now_v7()
    });
    let result = preview.submit(repo, input).await?;
    if result["commit"] != source || result["branch"] != format!("refs/heads/{name}") {
        return Err(Error::Invalid("Unconfirmed development branch"));
    }
    Ok(json!({"number":number,"name":name,"headOid":source,"branch":result["branch"]}))
}

async fn pin(repo: &Repository<'_>, number: u32, active: bool) -> Result<Value> {
    let preview = repo.preview("issues", number, "pins", None).await?;
    let mut numbers = preview.data["items"]
        .as_array()
        .ok_or(Error::Invalid("Missing issue pins"))?
        .iter()
        .map(|row| {
            row["number"]
                .as_u64()
                .ok_or(Error::Invalid("Missing pin number"))
        })
        .collect::<Result<Vec<_>>>()?;
    let id = u64::from(number);
    if numbers.contains(&id) == active {
        return Err(Error::Input(if active {
            "Issue is already pinned"
        } else {
            "Issue is not pinned"
        }));
    }
    if active {
        numbers.push(id);
    } else {
        numbers.retain(|&n| n != id);
    }
    let result = preview
        .submit(
            repo,
            json!({"version":preview.version()?,"request_id":Uuid::now_v7(),"numbers":numbers}),
        )
        .await?;
    if !result["version"].is_u64() {
        return Err(Error::Invalid("Unconfirmed pin change"));
    }
    Ok(
        json!({"number":number, "state":if active {"pinned"}else{"unpinned"},"pins":numbers,"version":result["version"]}),
    )
}

async fn transfer(
    repo: &Repository<'_>,
    number: u32,
    destination: Option<&str>,
    yes: bool,
) -> Result<Value> {
    let Some(full) = destination else {
        let preview = repo.preview("issues", number, "transfer", None).await?;
        let Some(moved) = preview.data.get("transfer") else {
            return Ok(json!({"number":number,"state":"not_transferred","name":repo.full}));
        };
        let state = field(moved, "state")?;
        let name = if state == "ready" {
            let target = &moved["repository"];
            Some(format!(
                "{}/{}#{}",
                field(target, "owner")?,
                field(target, "name")?,
                moved["number"]
            ))
        } else {
            None
        };
        return Ok(json!({"number":number,"state":state,"name":name,"transfer":moved}));
    };
    let (_, canonical) =
        crab_cli_hosted_target::target(full, Some(repo.client.host)).map_err(Error::Input)?;
    let (owner, name) = canonical
        .split_once('/')
        .ok_or(Error::Input("Use OWNER/REPO"))?;
    if !repo.full.starts_with(&format!("{owner}/")) || repo.full == canonical {
        return Err(Error::Input(
            "Choose another repository under the same owner",
        ));
    }
    let preview = repo
        .preview("issues", number, "transfer", Some(("destination", name)))
        .await?;
    let target = &preview.data["destination"];
    if target["owner"] != owner || target["name"] != name {
        return Err(Error::Input(
            "No eligible destination. Omit the destination to inspect a previous transfer.",
        ));
    }
    let id: Uuid = serde_json::from_value(target["id"].clone())?;
    let version = preview.version()?;
    let state = if yes {
        let result = preview
            .submit(
                repo,
                json!({"request_id":Uuid::now_v7(),"version":version,"destination":id}),
            )
            .await?;
        if result["accepted"] != true {
            return Err(Error::Invalid("Unconfirmed issue transfer"));
        }
        "accepted"
    } else {
        "preview"
    };
    Ok(
        json!({"number":number,"state":state,"name":canonical,"destinationId":id,"repositoryId":preview.id,"version":version}),
    )
}
