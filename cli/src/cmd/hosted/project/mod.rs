//! Repository and organization boards. Commands carry the revision the caller actually reviewed.
mod definition;
mod item;

use super::{
    Client, Error, Result, ServerLogin,
    collaboration::{Target, safe},
    discovery::finish_page,
    select, snapshot,
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Subcommand)]
pub enum Project {
    /// List open projects, or archived projects with --closed.
    List {
        #[arg(long)]
        closed: bool,
        /// Only reusable repository templates.
        #[arg(long)]
        templates: bool,
        #[command(flatten)]
        page: Page,
    },
    /// Inspect a project, including its current version and field definitions.
    View { project: Uuid },
    /// List built-in repository templates.
    TemplateList,
    /// Create a board from a built-in template.
    Create {
        #[arg(short, long)]
        title: String,
        #[arg(long, default_value = "board")]
        template: String,
    },
    /// List the fields and IDs of a project.
    FieldList { project: Uuid },
    /// List one revision-bound page of items, including each item's version.
    ItemList {
        project: Uuid,
        #[arg(long, conflicts_with = "cursor")]
        id: Option<Uuid>,
        #[command(flatten)]
        page: Page,
    },
    #[command(flatten)]
    Change(definition::Change),
    #[command(flatten)]
    Item(item::Action),
}

#[derive(Args, Default)]
pub struct Page {
    /// Next UUID returned by the preceding page.
    #[arg(long)]
    cursor: Option<Uuid>,
    /// Required with a cursor for items and organization project listings.
    #[arg(long, requires = "cursor")]
    revision: Option<u64>,
}

impl Page {
    fn path(&self, path: &str, key: Option<&str>) -> Result<String> {
        let Some(after) = self.cursor else {
            return Ok(path.to_owned());
        };
        match (key, self.revision) {
            (None, None) => Ok(format!("{path}?after={after}")),
            (Some(key), Some(revision)) => Ok(format!("{path}?after={after}&{key}={revision}")),
            _ => Err(Error::Input(
                "Use --revision with a cursor only for items or organization listings",
            )),
        }
    }

    fn finish(&self, mut page: Value, limit: usize) -> Result<Value> {
        let prior = self.cursor.map(|id| id.to_string());
        finish_page(&mut page, prior.as_deref(), limit)?;
        if let Some(next) = page["next"].as_str()
            && Uuid::parse_str(next).is_err()
        {
            return Err(Error::Invalid("Invalid project page cursor"));
        }
        if let Some(revision) = self.revision
            && page["revision"] != revision
        {
            return Err(Error::Rejected(
                409,
                "Project collection changed. Restart the listing.",
            ));
        }
        Ok(page)
    }
}

struct Scope<'a> {
    client: Client<'a>,
    login: &'a ServerLogin,
    root: String,
    organization: bool,
}

impl Scope<'_> {
    async fn view(&self, project: Uuid) -> Result<Value> {
        let data: Value = self.client.get(&format!("{}/{project}", self.root)).await?;
        if data["project"]["id"] != project.to_string()
            || !data["project"]["version"].is_u64()
            || !data["project"]["definition"].is_object()
        {
            return Err(Error::Invalid(
                "Project response does not match the requested board",
            ));
        }
        Ok(data)
    }

    async fn submit(&self, preview: &Value, command: Value) -> Result<Value> {
        let repository = &preview["repository_id"];
        if !self.organization
            && !repository
                .as_str()
                .is_some_and(|id| Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
        {
            return Err(Error::Invalid("Missing project repository identity"));
        }
        let project = command.get("project").unwrap_or(&command["id"]);
        let request = Uuid::now_v7();
        let body = json!({"repository_id":repository,"request_id":request,"command":command});
        self.client.verify_write(self.login).await?;
        let reply: Result<Value> = self
            .client
            .post(&format!("{}/commands", self.root), &body)
            .await;
        match reply {
            Ok(mut receipt)
                if receipt["outcome"] == "applied"
                    && &receipt["project"] == project
                    && receipt["version"].is_u64() =>
            {
                receipt["request_id"] = json!(request);
                Ok(receipt)
            }
            Err(error @ (Error::Access(_) | Error::Rejected(400..=499, _))) => Err(error),
            // Unknown outcomes must never be replayed against a newly read version.
            other => Err(Error::Unknown {
                url: format!("https://{}{}", self.client.host, self.root),
                observation: "Check the board and its history.",
                source: Box::new(
                    other
                        .err()
                        .unwrap_or(Error::Invalid("Unconfirmed planning change")),
                ),
            }),
        }
    }
}

impl Project {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::List { .. } => "server.project.list",
            Self::View { .. } => "server.project.view",
            Self::TemplateList => "server.project.template-list",
            Self::Create { .. } => "server.project.create",
            Self::FieldList { .. } => "server.project.field-list",
            Self::ItemList { .. } => "server.project.item-list",
            Self::Change(action) => action.schema(),
            Self::Item(action) => action.schema(),
        }
    }

    pub(super) async fn run(
        self,
        target: &Target,
        org: Option<Uuid>,
        schema: &'static str,
    ) -> crate::core::error::Result<()> {
        let accounts = snapshot()?;
        let scope = if let Some(id) = org {
            let (host, login) = select(&accounts, target.options.hostname.as_deref())?;
            Scope {
                client: Client::new(host, &login.token)?,
                login,
                root: format!("/api/v3/crab/orgs/{id}/projects"),
                organization: true,
            }
        } else {
            let repo = target.resolve(&accounts).await?;
            Scope {
                client: repo.client,
                login: repo.login,
                root: format!("/api/v3/crab/repos/{}/projects", repo.full),
                organization: false,
            }
        };
        let data = self.execute(&scope).await?;
        target.options.print(schema, &data, || render(&data))
    }

    async fn execute(self, scope: &Scope<'_>) -> Result<Value> {
        let root = &scope.root;
        match self {
            Self::List {
                closed,
                templates,
                page,
            } => {
                if templates && scope.organization {
                    return Err(Error::Input("Reusable templates require a repository"));
                }
                let mut path = page.path(root, scope.organization.then_some("revision"))?;
                let separator = if page.cursor.is_some() { '&' } else { '?' };
                path.push(separator);
                path.push_str(if closed {
                    "archived=true"
                } else {
                    "archived=false"
                });
                if templates {
                    path.push_str("&templates=true");
                }
                let data: Value = scope.client.get(&path).await?;
                if scope.organization && !data["revision"].is_u64() {
                    return Err(Error::Invalid("Missing organization collection revision"));
                }
                page.finish(data, if scope.organization { 30 } else { 20 })
            }
            Self::View { project } => scope.view(project).await,
            Self::TemplateList => {
                if scope.organization {
                    return Err(Error::Input("The template catalog requires a repository"));
                }
                scope.client.get(&format!("{root}/templates")).await
            }
            Self::Create { title, template } => {
                let preview = if scope.organization {
                    Value::Null
                } else {
                    scope.client.get(&format!("{root}/templates")).await?
                };
                let command =
                    json!({"kind":"create","id":Uuid::now_v7(),"name":title,"template":template});
                scope.submit(&preview, command).await
            }
            Self::FieldList { project } => {
                let view = scope.view(project).await?;
                let board = &view["project"];
                Ok(json!({"items":board["definition"]["fields"],"version":board["version"]}))
            }
            Self::ItemList { project, id, page } => {
                let mut data = item::read(scope, project, id, &page).await?;
                page.finish(data["page"].take(), 50)
            }
            Self::Change(change) => change.run(scope).await,
            Self::Item(action) => action.run(scope).await,
        }
    }
}

fn render(data: &Value) {
    if let Some(items) = data["items"].as_array() {
        for row in items {
            let item = row.get("item").unwrap_or(row);
            let title = [
                &item["definition"]["name"],
                &item["name"],
                &item["title"],
                &row["work"]["title"],
            ]
            .into_iter()
            .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
            .unwrap_or("");
            let version = row["version"]
                .as_u64()
                .map_or(String::new(), |n| format!("v{n}"));
            println!(
                "{}  {version}  {}  {}",
                safe(item["id"].as_str().unwrap_or("")),
                safe(title),
                safe(item["status"].as_str().unwrap_or(""))
            );
        }
        if let Some(next) = data["next"].as_str() {
            let revision = data["revision"]
                .as_u64()
                .map_or(String::new(), |v| format!(" --revision {v}"));
            eprintln!("Continue with --cursor {}{revision}", safe(next));
        }
    } else {
        println!("{data:#}");
    }
}
