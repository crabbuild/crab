use super::{Error, Page, Result, Scope};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Args)]
pub struct Existing {
    project: Uuid,
    #[arg(long)]
    id: Uuid,
    /// Item version from item-list, independent of project and page revisions.
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..))]
    version: u64,
}

#[derive(Args)]
pub struct Planning {
    #[arg(long)]
    status: Option<String>,
    #[arg(long,value_parser=clap::value_parser!(u8).range(0..=4))]
    priority: Option<u8>,
}

#[derive(Subcommand)]
pub enum Action {
    /// Create a draft item without an issue or pull request.
    #[command(name = "item-create")]
    Create {
        project: Uuid,
        #[arg(short, long)]
        title: String,
        #[arg(short, long, default_value = "")]
        body: String,
        #[command(flatten)]
        planning: Planning,
    },
    /// Add an issue or pull request. Organization projects require a linked repository UUID.
    #[command(name = "item-add")]
    Add {
        project: Uuid,
        #[arg(long,required_unless_present="pr", conflicts_with="pr",value_parser=clap::value_parser!(u64).range(1..))]
        issue: Option<u64>,
        #[arg(long,value_parser=clap::value_parser!(u64).range(1..))]
        pr: Option<u64>,
        #[arg(long)]
        repository: Option<Uuid>,
        #[command(flatten)]
        planning: Planning,
    },
    /// Edit a draft or planning values at a specific item version.
    #[command(name = "item-edit")]
    Edit {
        #[command(flatten)]
        existing: Existing,
        #[arg(short, long)]
        title: Option<String>,
        #[arg(short, long)]
        body: Option<String>,
        #[command(flatten)]
        planning: Planning,
        #[arg(long)]
        field_id: Option<Uuid>,
        #[arg(long, requires = "field_id", conflicts_with = "clear")]
        value: Option<String>,
        #[arg(long, requires = "field_id")]
        clear: bool,
    },
    /// Remove an item from its project without deleting the linked work.
    #[command(name = "item-delete")]
    Delete {
        #[command(flatten)]
        existing: Existing,
    },
}

pub(super) async fn read(
    scope: &Scope<'_>,
    project: Uuid,
    id: Option<Uuid>,
    page: &Page,
) -> Result<Value> {
    let path = format!("{}/{project}/items", scope.root);
    let key = if scope.organization {
        "version"
    } else {
        "revision"
    };
    let path = if let Some(id) = id {
        format!("{path}?item={id}")
    } else {
        page.path(&path, Some(key))?
    };
    let data: Value = scope.client.get(&path).await?;
    let result = &data["page"];
    if result["project"]["id"] != project.to_string()
        || !result["revision"].is_u64()
        || !result["items"].is_array()
    {
        return Err(Error::Invalid("Invalid project item page"));
    }
    Ok(data)
}

impl Action {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Create { .. } => "server.project.item-create",
            Self::Add { .. } => "server.project.item-add",
            Self::Edit { .. } => "server.project.item-edit",
            Self::Delete { .. } => "server.project.item-delete",
        }
    }

    pub(super) async fn run(self, scope: &Scope<'_>) -> Result<Value> {
        let (project, id, version) = match &self {
            Self::Create { project, .. } | Self::Add { project, .. } => {
                (*project, Uuid::now_v7(), 0)
            }
            Self::Edit { existing, .. } | Self::Delete { existing } => {
                (existing.project, existing.id, existing.version)
            }
        };
        // The exact row read also binds the repository UUID. A second lookup
        // could mix a replacement repository with the original item's version.
        let view = if version == 0 {
            scope.view(project).await?
        } else {
            read(scope, project, Some(id), &Page::default()).await?
        };
        let mut repository = Value::Null;
        let mut item = if version == 0 {
            let status = view["project"]["definition"]["statuses"][0]
                .as_str()
                .ok_or(Error::Invalid("Missing project workflow"))?;
            json!({"id":id,"subject":null,"title":"","body":"","status":status,"priority":0,"start":null,"end":null,"values":{}})
        } else {
            let row = &view["page"]["items"][0];
            if row["item"]["id"] != id.to_string() || row["version"] != version {
                return Err(Error::Rejected(
                    409,
                    "Project item changed. Read its current version.",
                ));
            }
            // A restricted placeholder is intentionally incomplete. Never submit it as a draft.
            if row["restricted"] == true {
                return Err(Error::Access("The linked item is restricted"));
            }
            repository = row["source_repository"].clone();
            row["item"].clone()
        };
        let mut command = json!({"kind":"item","project":project,"version":version});
        let planning = match self {
            Self::Create {
                title,
                body,
                planning,
                ..
            } => {
                item["title"] = json!(title);
                item["body"] = json!(body);
                Some(planning)
            }
            Self::Add {
                issue,
                pr,
                repository: source,
                planning,
                ..
            } => {
                if scope.organization != source.is_some() {
                    return Err(Error::Input("Supply --repository UUID only with --org"));
                }
                repository = json!(source);
                let (kind, number) = match (issue, pr) {
                    (Some(n), None) => ("issue", n),
                    (None, Some(n)) => ("pull", n),
                    _ => return Err(Error::Input("Choose one issue or pull request")),
                };
                item["subject"] = json!({"kind":kind,"number":number});
                Some(planning)
            }
            Self::Edit {
                title,
                body,
                planning,
                field_id,
                value,
                clear,
                ..
            } => {
                if title.is_none()
                    && body.is_none()
                    && planning.status.is_none()
                    && planning.priority.is_none()
                    && field_id.is_none()
                {
                    return Err(Error::Input("Choose an item change"));
                }
                if !item["subject"].is_null() && (title.is_some() || body.is_some()) {
                    return Err(Error::Input("Edit linked work at its source"));
                }
                if let Some(title) = title {
                    item["title"] = json!(title);
                }
                if let Some(body) = body {
                    item["body"] = json!(body);
                }
                if let Some(field) = field_id {
                    let values = item["values"]
                        .as_object_mut()
                        .ok_or(Error::Invalid("Missing item fields"))?;
                    if clear {
                        values.remove(&field.to_string());
                    } else {
                        let text =
                            value.ok_or(Error::Input("Use --value or --clear with --field-id"))?;
                        values.insert(field.to_string(), Value::String(text));
                    }
                }
                Some(planning)
            }
            Self::Delete { .. } => None,
        };
        if let Some(planning) = planning {
            if let Some(status) = planning.status {
                item["status"] = json!(status);
            }
            if let Some(priority) = planning.priority {
                item["priority"] = json!(priority);
            }
            command["item"] = item;
            if scope.organization {
                command["repository"] = repository;
            }
        } else {
            command["kind"] = json!("remove");
            command["item"] = json!(id);
        }
        let mut reply = scope.submit(&view, command).await?;
        reply["item"] = json!(id);
        Ok(reply)
    }
}
