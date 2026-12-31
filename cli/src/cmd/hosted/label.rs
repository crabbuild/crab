use super::{
    Error, Result,
    collaboration::{Limit, Repository, field},
};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum Label {
    /// List repository label definitions.
    List(Limit),
    /// Create a label with a six-digit RGB color.
    Create {
        name: String,
        #[arg(short = 'c', long)]
        color: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
    },
    /// Change a label's name, color or description.
    Edit {
        name: String,
        #[arg(short = 'n', long = "name")]
        name_new: Option<String>,
        #[arg(short = 'c', long)]
        color: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
    },
    /// Delete a label definition.
    Delete {
        name: String,
        #[arg(long)]
        yes: bool,
    },
    /// Copy labels from another repository on this host. Refuse collisions by default.
    Clone {
        source: String,
        #[arg(short, long)]
        force: bool,
    },
}

impl Label {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::List(_) => "server.label.list",
            Self::Create { .. } => "server.label.create",
            Self::Edit { .. } => "server.label.edit",
            Self::Delete { .. } => "server.label.delete",
            Self::Clone { .. } => "server.label.clone",
        }
    }

    pub(super) async fn run(self, repo: &Repository<'_>) -> Result<Value> {
        match self {
            Self::List(size) => labels(repo, size.limit, size.after.as_deref()).await,
            Self::Create {
                name,
                color,
                description,
            } => write(repo, None, Some(name), color, description).await,
            Self::Edit {
                name,
                name_new,
                color,
                description,
            } => {
                if name_new.is_none() && color.is_none() && description.is_none() {
                    return Err(Error::Input("Specify --name, --color or --description"));
                }
                write(repo, Some(&name), name_new, color, description).await
            }
            Self::Delete { name, yes } => {
                if !yes {
                    return Err(Error::Input("Confirm label deletion with --yes"));
                }
                let path = label_path(&repo.full, &name)?;
                repo.before_write().await?;
                repo.client.api(Method::DELETE, &path, None).await?;
                Ok(json!({"name":name,"result":"deleted"}))
            }
            Self::Clone { source, force } => clone_labels(repo, &source, force).await,
        }
    }
}

async fn labels(repo: &Repository<'_>, limit: u32, after: Option<&str>) -> Result<Value> {
    repo.pages(
        "",
        "labels(first:$first,after:$after)",
        "id name color description",
        json!({"after":after}),
        limit,
    )
    .await
}

fn label_path(full: &str, name: &str) -> Result<String> {
    if matches!(name, "" | "." | "..") || name.chars().any(char::is_control) {
        return Err(Error::Input("Invalid label name"));
    }
    Ok(format!(
        "/api/v3/repos/{full}/labels/{}",
        urlencoding::encode(name)
    ))
}

async fn write(
    repo: &Repository<'_>,
    original: Option<&str>,
    name: Option<String>,
    color: Option<String>,
    description: Option<String>,
) -> Result<Value> {
    if let Some(color) = &color {
        let hex = color.strip_prefix('#').unwrap_or(color);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Input("Expected a six-digit RGB label color"));
        }
    }
    let expected = name
        .as_deref()
        .or(original)
        .ok_or(Error::Input("Missing label name"))?;
    label_path(&repo.full, expected)?;
    let (method, path) = match original {
        Some(old) => (Method::PATCH, label_path(&repo.full, old)?),
        None => (Method::POST, format!("/api/v3/repos/{}/labels", repo.full)),
    };
    let body = json!({"name":name,"color":color,"description":description});
    repo.before_write().await?;
    let data: Value = serde_json::from_slice(
        &repo
            .client
            .api(method, &path, Some(serde_json::to_vec(&body)?))
            .await?,
    )?;
    if data["name"] != expected {
        return Err(Error::Invalid("Server returned a different label"));
    }
    Ok(data)
}

async fn clone_labels(repo: &Repository<'_>, source: &str, force: bool) -> Result<Value> {
    let (_, full) =
        crab_cli_hosted_target::target(source, Some(repo.client.host)).map_err(Error::Input)?;
    if full.eq_ignore_ascii_case(&repo.full) {
        return Err(Error::Input("Choose a different source repository"));
    }
    let source = Repository {
        full,
        client: super::Client::new(repo.client.host, &repo.login.token)?,
        login: repo.login,
    };
    let (from, to) = tokio::try_join!(labels(&source, 100, None), labels(repo, 1000, None))?;
    let items = from["items"]
        .as_array()
        .ok_or(Error::Invalid("Invalid source labels"))?;
    let destination = to["items"]
        .as_array()
        .ok_or(Error::Invalid("Invalid destination labels"))?;
    if from["hasMore"] != false || to["hasMore"] != false {
        return Err(Error::Input(
            "Label clone is limited to 100 source and 1000 destination labels",
        ));
    }
    let mut plan = Vec::new();
    let mut results = Vec::new();
    for item in items {
        let name = field(item, "name")?;
        let prior = destination.iter().find(|v| {
            v["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        });
        // New repositories share seed labels. Avoid rewriting identical
        // definitions or requiring --force just to copy an unrelated label.
        if prior.is_some_and(|v| {
            v["name"] == item["name"]
                && v["color"] == item["color"]
                && v["description"] == item["description"]
        }) {
            results.push(json!({"name":name,"result":"unchanged"}));
            continue;
        }
        let existing = prior.map(|v| field(v, "name")).transpose()?;
        if existing.is_some() && !force {
            return Err(Error::Input(
                "Destination already has a matching label. Use --force to replace matching definitions.",
            ));
        }
        plan.push((
            name,
            existing,
            field(item, "color")?,
            item["description"].as_str().unwrap_or_default(),
        ));
    }
    let mut completed = Vec::new();
    for (name, old, color, description) in plan {
        if let Err(source) = write(
            repo,
            old,
            Some(name.to_owned()),
            Some(color.to_owned()),
            Some(description.to_owned()),
        )
        .await
        {
            return Err(Error::LabelBatch {
                completed,
                failed: name.to_owned(),
                source: Box::new(source),
            });
        }
        results.push(json!({"name":name,"result":"copied"}));
        completed.push(name.to_owned());
    }
    Ok(json!({"items":results,"hasMore":false}))
}
