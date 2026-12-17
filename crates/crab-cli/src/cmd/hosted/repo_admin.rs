//! Guarded mutations of hosted repositories.
use super::{
    Accounts, Client, Error, Options, Result,
    collaboration::{Repository, field},
    repo::{component, resolve},
    select,
};
use clap::{Args, Subcommand};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::IsTerminal, time::Duration};
use uuid::Uuid;

#[derive(Args)]
pub struct Target {
    #[arg(value_name = "[HOST/]OWNER/NAME")]
    name: Option<String>,
    #[arg(short = 'R', long)]
    repo: Option<String>,
}

#[derive(Args)]
pub struct Lifecycle {
    #[command(flatten)]
    target: Target,
    /// Confirm this operation without a terminal prompt.
    #[arg(long, short = 'y')]
    yes: bool,
    /// Fail if the version has changed.
    #[arg(long)]
    expected_version: Option<u64>,
}

#[derive(Args)]
pub struct Edit {
    #[command(flatten)]
    target: Target,
    #[arg(short = 'd', long)]
    description: Option<String>,
    #[arg(long)]
    homepage: Option<String>,
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    template: Option<bool>,
    #[arg(long, value_delimiter = ',')]
    add_topic: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    remove_topic: Vec<String>,
    #[arg(long)]
    expected_version: Option<u64>,
}

#[derive(Subcommand)]
pub enum Admin {
    /// Change the description, attributes or topics in one versioned write.
    Edit(Edit),
    /// Rename the selected repository without changing its identity.
    Rename {
        new_name: String,
        #[arg(short = 'R', long)]
        repo: Option<String>,
        #[arg(short = 'y', long)]
        yes: bool,
        #[arg(long)]
        expected_version: Option<u64>,
    },
    /// Make a repository read-only.
    Archive(Lifecycle),
    /// Restore write access to an archived repository.
    Unarchive(Lifecycle),
    /// Preview deletion of an organization repository, or submit a confirmed preview.
    Delete {
        #[arg(value_name = "[HOST/]OWNER/NAME")]
        name: String,
        /// Use the exact confirmation printed by the preview.
        #[arg(long, conflicts_with = "preview")]
        confirm: Option<String>,
        #[arg(long)]
        preview: bool,
        /// Also remove the private forks shown in the preview.
        #[arg(long, requires = "confirm")]
        include_private_forks: bool,
    },
    /// Fork into your namespace or an organization.
    Fork {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        fork_name: Option<String>,
        #[arg(long)]
        org: Option<String>,
        #[arg(long)]
        default_branch_only: bool,
        #[arg(long)]
        preview: bool,
    },
    /// Fast-forward a fork from its actual upstream.
    Sync {
        #[command(flatten)]
        target: Target,
        #[arg(short = 'b', long)]
        branch: Option<String>,
        #[arg(long)]
        preview: bool,
    },
}

#[derive(Deserialize)]
struct Response {
    repository_id: Uuid,
    name: String,
    data: Value,
}

impl Edit {
    fn operation(&self) -> Result<&'static str> {
        let attributes = self.homepage.is_some() || self.template.is_some();
        let topics = !self.add_topic.is_empty() || !self.remove_topic.is_empty();
        match (self.description.is_some(), attributes, topics) {
            (true, false, false) => Ok("description"),
            (false, true, false) => Ok("attributes"),
            (false, false, true) => Ok("topics"),
            _ => Err(Error::Input(
                "Edit one versioned group at a time: description, homepage/template or topics",
            )),
        }
    }

    fn apply(&self, mut current: Value) -> Result<Value> {
        if let Some(description) = &self.description {
            current["description"] = json!(description);
        }
        if let Some(homepage) = &self.homepage {
            current["homepage"] = json!(homepage);
        }
        if let Some(template) = self.template {
            current["is_template"] = json!(template);
        }
        if !self.add_topic.is_empty() || !self.remove_topic.is_empty() {
            let mut names: BTreeSet<String> = serde_json::from_value(current["names"].take())?;
            for topic in &self.remove_topic {
                if self.add_topic.contains(topic) {
                    return Err(Error::Input("Cannot add and remove the same topic"));
                }
                names.remove(topic);
            }
            names.extend(self.add_topic.iter().cloned());
            current["names"] = json!(names);
        }
        Ok(current)
    }
}

fn confirm(yes: bool, machine: bool, action: &str, full: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !machine && std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
        eprint!("{action} {full}? [y/N] ");
        let mut reply = String::new();
        std::io::stdin().read_line(&mut reply)?;
        if matches!(reply.trim(), "y" | "Y" | "yes") {
            return Ok(());
        }
    }
    Err(Error::Input(
        "Operation not confirmed. Use --yes to confirm.",
    ))
}

fn number(value: &Value, key: &str) -> Result<u64> {
    value[key]
        .as_u64()
        .ok_or(Error::Invalid("Missing repository version or fork count"))
}

fn deletion_key(id: Uuid, status: &Value) -> Result<String> {
    Ok(format!(
        "{id}:{}:{}",
        number(status, "version")?,
        number(status, "catalog_version")?
    ))
}

fn sync_input(preview: &Value, branch: &str) -> Result<Value> {
    if preview["branch"] != branch {
        return Err(Error::Invalid("Unexpected sync branch"));
    }
    match field(preview, "state")? {
        "behind" | "fork_missing" => {}
        "ahead" | "diverged" => {
            return Err(Error::Rejected(
                409,
                "The fork cannot be fast-forwarded. Reconcile its history first.",
            ));
        }
        "upstream_missing" => return Err(Error::Rejected(404, "Branch missing upstream.")),
        _ => return Err(Error::Invalid("Invalid synchronization preview")),
    }
    Ok(
        json!({"request_id":Uuid::now_v7(),"upstream_repository_id":field(preview,"upstream_repository_id")?,
        "branch":branch,"fork_oid":preview["fork_oid"],"upstream_oid":field(preview,"upstream_oid")?}),
    )
}

impl Admin {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Edit(_) => "server.repo.edit",
            Self::Rename { .. } => "server.repo.rename",
            Self::Archive(_) => "server.repo.archive",
            Self::Unarchive(_) => "server.repo.unarchive",
            Self::Delete { .. } => "server.repo.delete",
            Self::Fork { .. } => "server.repo.fork",
            Self::Sync { .. } => "server.repo.sync",
        }
    }

    pub(super) async fn run(
        &self,
        options: &Options,
        accounts: &Accounts,
    ) -> crate::core::error::Result<()> {
        let (name, selector) = match self {
            Self::Rename { repo, .. } => (None, repo.as_deref()),
            Self::Delete { name, .. } => (Some(name.as_str()), None),
            Self::Archive(Lifecycle { target, .. })
            | Self::Unarchive(Lifecycle { target, .. })
            | Self::Edit(Edit { target, .. })
            | Self::Fork { target, .. }
            | Self::Sync { target, .. } => (target.name.as_deref(), target.repo.as_deref()),
        };
        let (host, full) = resolve(accounts, options.hostname.as_deref(), name, selector).await?;
        let (host, login) = select(accounts, Some(&host))?;
        let repo = Repository {
            client: Client::new(host, &login.token)?,
            login,
            full,
        };
        let (op, expected) = match self {
            Self::Rename {
                expected_version, ..
            } => ("name", *expected_version),
            Self::Archive(action) | Self::Unarchive(action) => ("archive", action.expected_version),
            Self::Edit(edit) => (edit.operation()?, edit.expected_version),
            Self::Delete { .. } => ("deletion", None),
            Self::Fork { .. } => ("fork", None),
            Self::Sync { .. } => ("sync", None),
        };
        let path = format!("/api/v3/crab/repos/{}/{op}", repo.full);
        let (current, branch) = self.preview(&repo, &path).await?;
        let id = current.repository_id;
        let data = current.data;
        if let Some(version) = expected
            && number(&data, "version")? != version
        {
            return Err(Error::Rejected(
                409,
                "Repository version changed. Review before retrying.",
            )
            .into());
        }
        let schema = self.schema();
        let input = match self {
            Self::Edit(edit) => {
                number(&data, "version")?;
                edit.apply(data)?
            }
            Self::Rename { new_name, yes, .. } => {
                if !component(new_name) {
                    return Err(Error::Input("Invalid new repository name").into());
                }
                confirm(*yes, options.json, "Rename", &repo.full)?;
                json!({"request_id":Uuid::now_v7(),"version":number(&data,"version")?,"name":new_name})
            }
            Self::Archive(action) | Self::Unarchive(action) => {
                let archive = matches!(self, Self::Archive(_));
                confirm(
                    action.yes,
                    options.json,
                    if archive { "Archive" } else { "Unarchive" },
                    &repo.full,
                )?;
                json!({"repository":repo.full,"archived":archive,"expected_version":number(&data,"version")?})
            }
            Self::Delete {
                confirm,
                include_private_forks,
                ..
            } => {
                let key = deletion_key(id, &data)?;
                let forks = number(&data, "forks")?;
                let public = number(&data, "public_forks")?;
                let allowed = data["can_delete"] == true;
                let Some(confirmation) = confirm else {
                    let result = json!({
                        "repositoryId":id,"nameWithOwner":repo.full,"version":data["version"],
                        "canDelete":allowed,"privateForks":forks,"publicForks":public,"confirmation":key,
                    });
                    return options.print(schema, result, || {
                        println!("{} ({id})  eligible: {allowed}", repo.full);
                        println!("Private forks to remove: {forks}  Public forks to detach: {public}");
                        if allowed {
                            let cascade = if forks > 0 { " --include-private-forks" } else { "" };
                            println!("To delete, run crab repo delete {host}/{} --confirm {key}{cascade}", repo.full);
                        }
                    });
                };
                if !allowed {
                    return Err(Error::Access("Repository deletion is restricted").into());
                }
                if *confirmation != key {
                    return Err(Error::Rejected(
                        409,
                        "Deletion preview changed. Review the target and forks again.",
                    )
                    .into());
                }
                if forks > 0 && !include_private_forks {
                    return Err(Error::Input(
                        "Confirm private fork deletion with --include-private-forks",
                    )
                    .into());
                }
                json!({
                    "confirmation": repo.full,
                    "version": data["version"],
                    "catalog_version": data["catalog_version"],
                    "request_id": Uuid::now_v7(),
                    "include_private_forks": include_private_forks,
                })
            }
            Self::Fork {
                fork_name,
                org,
                default_branch_only,
                preview,
                ..
            } => {
                let (_, source_name) = repo
                    .full
                    .split_once('/')
                    .ok_or(Error::Invalid("Missing owner"))?;
                let name = fork_name.as_deref().unwrap_or(source_name);
                let owner = org.as_deref().unwrap_or(&login.login);
                if !component(name) || !component(owner) {
                    return Err(Error::Input("Invalid fork destination").into());
                }
                let branch = field(&data, "branch")?;
                let oid = field(&data, "upstream_oid")?;
                if !branch.starts_with("refs/heads/")
                    || branch.chars().any(char::is_control)
                    || oid.len() != 40
                    || !oid.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(Error::Invalid("Unexpected upstream default branch").into());
                }
                if *preview {
                    let result = json!({"branch":branch, "upstreamOid":oid,"sourceRepositoryId":id,"source":repo.full,
                        "destination":format!("{owner}/{name}"),"visibility":data["visibility"]});
                    return options.print(schema, result, || {
                        println!("{} {branch} {oid} -> {owner}/{name}", repo.full);
                    });
                }
                json!({"name": name, "request_id": Uuid::now_v7(), "organization": org,
                    "fork_head":{"branch":branch,"oid":oid},"default_branch_only":default_branch_only})
            }
            Self::Sync { preview, .. } => {
                let state = field(&data, "state")?;
                if *preview || state == "up_to_date" {
                    if data["branch"] != branch || !component(state) {
                        return Err(Error::Invalid("Invalid sync preview").into());
                    }
                    let preview = json!({
                        "repositoryId":id,"nameWithOwner":repo.full,"state":state,"branch":branch,
                        "forkOid":data["fork_oid"],"upstreamOid":data["upstream_oid"],
                        "upstreamRepositoryId":data["upstream_repository_id"]
                    });
                    return options.print(schema, preview, || {
                        println!("{} {branch} {state}", repo.full);
                    });
                }
                sync_input(&data, &branch)?
            }
        };
        self.publish(options, &repo, &path, id, &input).await
    }

    async fn preview(&self, repo: &Repository<'_>, path: &str) -> Result<(Response, String)> {
        let (url, branch) = if let Self::Sync { branch, .. } = self {
            let short = if let Some(name) = branch {
                name.clone()
            } else {
                let info: Value = repo
                    .client
                    .get(&format!("/api/v3/repos/{}", repo.full))
                    .await?;
                info["default_branch"]
                    .as_str()
                    .ok_or(Error::Input("No default branch. Specify --branch."))?
                    .to_owned()
            };
            let branch = format!("refs/heads/{short}");
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("branch", &branch)
                .finish();
            (format!("{path}?{query}"), branch)
        } else {
            (path.to_owned(), String::new())
        };
        let current: Response = repo.client.get(&url).await?;
        if current.name != repo.full || current.repository_id.is_nil() || !current.data.is_object()
        {
            return Err(Error::Invalid("Invalid repository preview"));
        }
        Ok((current, branch))
    }

    async fn publish(
        &self,
        options: &Options,
        repo: &Repository<'_>,
        path: &str,
        id: Uuid,
        input: &Value,
    ) -> crate::core::error::Result<()> {
        repo.before_write().await?;
        let outcome: Result<Response> = repo
            .client
            .post(path, &json!({"repository_id":id,"input":input}))
            .await;
        let data = match outcome {
            Ok(reply)
                if reply.repository_id == id
                    && reply.name == repo.full
                    && reply.data.is_object() =>
            {
                reply.data
            }
            Err(error @ (Error::Access(_) | Error::Rejected(400..=499, _))) => {
                return Err(error.into());
            }
            other => {
                // A lost response can follow a committed change. Never resubmit
                // it with a fresh version or switch to another protocol.
                let source = other
                    .err()
                    .unwrap_or(Error::Invalid("Unconfirmed repository write"));
                return Err(Error::Unknown {
                    url: format!("https://{}/{}", repo.client.host, repo.full),
                    observation: "Check the repository and any pending imports in Crab Server.",
                    source: Box::new(source),
                }
                .into());
            }
        };
        let mut full = repo.full.clone();
        match self {
            Self::Fork { org, .. } => {
                let owner = org.as_deref().unwrap_or(&repo.login.login);
                full = format!("{owner}/{}", field(input, "name")?);
                let job = await_fork(&repo.client, id, data, input, &full).await?;
                return options.print(
                    self.schema(),
                    json!({
                        "sourceRepositoryId":id,"nameWithOwner":full,"result":job
                    }),
                    || println!("https://{}/{full}", repo.client.host),
                );
            }
            Self::Rename { new_name, .. } => {
                full = format!(
                    "{}/{new_name}",
                    repo.full
                        .split_once('/')
                        .ok_or(Error::Invalid("Missing owner"))?
                        .0
                );
                if data["id"] != json!(id) || data["name"] != *new_name {
                    return Err(Error::Invalid("Unconfirmed rename").into());
                }
            }
            Self::Sync { .. }
                if data["commit"] != input["upstream_oid"] || data["branch"] != input["branch"] =>
            {
                return Err(Error::Invalid("Unconfirmed synchronization").into());
            }
            Self::Archive(_) | Self::Unarchive(_) if data["archived"] != input["archived"] => {
                return Err(Error::Invalid("Unconfirmed archive state").into());
            }
            Self::Delete { .. }
                if data["organization"]
                    .as_str()
                    .and_then(|v| Uuid::parse_str(v).ok())
                    .is_none() =>
            {
                return Err(Error::Invalid("Unconfirmed deletion").into());
            }
            _ => {}
        }
        options.print(
            self.schema(),
            json!({"repositoryId":id,"nameWithOwner":full,"result":data}),
            || {
                if matches!(self, Self::Delete { .. }) {
                    println!("Deleted {full}");
                } else {
                    println!("https://{}/{full}", repo.client.host);
                }
            },
        )
    }
}

async fn await_fork(
    client: &Client<'_>,
    source: Uuid,
    mut job: Value,
    input: &Value,
    full: &str,
) -> Result<Value> {
    let id: Uuid = serde_json::from_value(input["request_id"].clone())?;
    let path = format!("/api/v3/crab/forks/{id}?source={source}");
    let path = if input["organization"].is_null() {
        path
    } else {
        let organization: Uuid = serde_json::from_value(job["organization"].clone())?;
        format!("{path}&organization={organization}")
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        if job["id"] != input["request_id"]
            || format!("{}/{}", field(&job, "owner")?, field(&job, "name")?) != full
        {
            return Err(Error::Invalid("Unexpected fork job or destination"));
        }
        match field(&job, "state")? {
            "succeeded" => return Ok(job),
            "queued" | "running" => {}
            _ => {
                return Err(Error::Rejected(
                    422,
                    "Fork did not complete. Inspect imports in Crab Server.",
                ));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::Rejected(
                202,
                "Fork still pending. Inspect imports in Crab Server.",
            ));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        job = client.get(&path).await?;
    }
}
