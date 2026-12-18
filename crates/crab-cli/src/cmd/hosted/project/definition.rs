use super::{Error, Result, Scope};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Args)]
pub struct Board {
    project: Uuid,
    /// Project version shown by project view.
    #[arg(long)]
    version: u64,
}

#[derive(Subcommand)]
pub enum Change {
    /// Change project settings while preserving saved views and fields.
    Edit {
        #[command(flatten)]
        board: Board,
        #[arg(short,long,required_unless_present_any=["description","readme"])]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        readme: Option<String>,
    },
    /// Copy a repository project definition without its items.
    Copy {
        #[command(flatten)]
        board: Board,
        #[arg(short, long)]
        title: String,
    },
    /// Archive a project. Use --undo to reopen it.
    Close {
        #[command(flatten)]
        board: Board,
        #[arg(long)]
        undo: bool,
    },
    /// Make a repository project a reusable template, or remove that designation.
    MarkTemplate {
        #[command(flatten)]
        board: Board,
        #[arg(long)]
        undo: bool,
    },
    /// Add a custom field to the board.
    FieldCreate {
        #[command(flatten)]
        board: Board,
        #[arg(long)]
        name: String,
        #[arg(long,value_parser=["text","date","number","single-select"])]
        data_type: String,
        #[arg(
            long,
            value_delimiter = ',',
            required_if_eq("data_type", "single-select")
        )]
        single_select_options: Vec<String>,
    },
    /// Remove an unused custom field.
    FieldDelete {
        #[command(flatten)]
        board: Board,
        #[arg(long)]
        id: Uuid,
    },
    /// Link a repository UUID to an organization project.
    Link {
        #[command(flatten)]
        board: Board,
        #[arg(long)]
        repository: Uuid,
    },
    /// Remove a repository link from an organization project.
    Unlink {
        #[command(flatten)]
        board: Board,
        #[arg(long)]
        repository: Uuid,
    },
}

impl Change {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Edit { .. } => "server.project.edit",
            Self::Copy { .. } => "server.project.copy",
            Self::Close { .. } => "server.project.close",
            Self::MarkTemplate { .. } => "server.project.mark-template",
            Self::FieldCreate { .. } => "server.project.field-create",
            Self::FieldDelete { .. } => "server.project.field-delete",
            Self::Link { .. } => "server.project.link",
            Self::Unlink { .. } => "server.project.unlink",
        }
    }

    pub(super) async fn run(self, scope: &Scope<'_>) -> Result<Value> {
        let &Board { project, version } = match &self {
            Self::Edit { board, .. }
            | Self::Copy { board, .. }
            | Self::Close { board, .. }
            | Self::MarkTemplate { board, .. }
            | Self::FieldCreate { board, .. }
            | Self::FieldDelete { board, .. }
            | Self::Link { board, .. }
            | Self::Unlink { board, .. } => board,
        };
        let view = scope.view(project).await?;
        let current = &view["project"];
        if current["version"] != version {
            return Err(Error::Rejected(
                409,
                "Project changed. Inspect the current board version.",
            ));
        }
        let mut definition = current["definition"].clone();
        let mut archived = current["archived"]
            .as_bool()
            .ok_or(Error::Invalid("Missing archive state"))?;
        let mut field_id = None;
        let linked = matches!(self, Self::Link { .. });
        match self {
            Self::Copy { .. } | Self::MarkTemplate { .. } if scope.organization => {
                return Err(Error::Input(
                    "Copy and reusable templates require a repository",
                ));
            }
            Self::Copy { title, .. } => {
                let command = json!({"kind":"copy","source":project,"id":Uuid::now_v7(),"name":title,"version":version});
                return scope.submit(&view, command).await;
            }
            Self::Link { repository, .. } | Self::Unlink { repository, .. } => {
                if !scope.organization {
                    return Err(Error::Input("Repository links require --org"));
                }
                let command = json!({"kind":"repository","project":project,"version":version,"repository":repository,"linked":linked});
                return scope.submit(&view, command).await;
            }
            Self::Edit {
                title,
                description,
                readme,
                ..
            } => {
                for (key, value) in [
                    ("name", title),
                    ("description", description),
                    ("readme", readme),
                ] {
                    if let Some(text) = value {
                        definition[key] = Value::String(text);
                    }
                }
            }
            Self::Close { undo, .. } => archived = !undo,
            Self::MarkTemplate { undo, .. } => definition["is_template"] = json!(!undo),
            Self::FieldCreate {
                name,
                data_type,
                single_select_options,
                ..
            } => {
                let kind = if data_type == "single-select" {
                    json!({"kind":"select","options":single_select_options})
                } else {
                    if !single_select_options.is_empty() {
                        return Err(Error::Input("Options require --data-type single-select"));
                    }
                    json!({"kind":data_type})
                };
                let id = Uuid::now_v7();
                fields(&mut definition)?.push(json!({"name":name,"id":id,"definition":kind}));
                field_id = Some(id);
            }
            Self::FieldDelete { id, .. } => {
                let fields = fields(&mut definition)?;
                let position = fields
                    .iter()
                    .position(|field| field["id"] == id.to_string())
                    .ok_or(Error::Input("Field not found in this project"))?;
                fields.remove(position);
                field_id = Some(id);
            }
        }
        let command = json!({"kind":"edit","project":project,"version":version,"definition":definition,"archived":archived});
        let mut reply = scope.submit(&view, command).await?;
        if let Some(id) = field_id {
            reply["field"] = json!(id);
        }
        Ok(reply)
    }
}

fn fields(definition: &mut Value) -> Result<&mut Vec<Value>> {
    definition["fields"]
        .as_array_mut()
        .ok_or(Error::Invalid("Missing project fields"))
}
