use super::repo_admin::Admin;
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::IsTerminal,
    path::{Path, PathBuf},
};

use super::{
    Accounts, Client, Error, Options, Result, ServerLogin, authority, git, select, snapshot,
};

#[derive(Subcommand)]
pub enum Repo {
    #[command(flatten)]
    Browse(super::browse::Browse),
    #[command(flatten)]
    Admin(Admin),
    /// List or view native .gitignore templates.
    Gitignore {
        #[command(subcommand)]
        action: Template,
    },
    /// List or view native license templates.
    License {
        #[command(subcommand)]
        action: Template,
    },
    /// Create a personal or organization repository.
    Create {
        #[arg(value_name = "[OWNER/]NAME")]
        name: String,
        #[arg(long, conflicts_with = "public")]
        private: bool,
        #[arg(long)]
        public: bool,
        #[arg(long, short = 'd')]
        description: Option<String>,
        #[command(flatten)]
        initial: Initial,
        /// Clone after creation.
        #[arg(long)]
        clone: bool,
        /// Add the new repository as a remote in this existing worktree.
        #[arg(long, value_name="DIR", conflicts_with_all=["clone", "add_readme", "gitignore", "license"])]
        source: Option<PathBuf>,
        /// Remote name to add in --source (default origin).
        #[arg(long, requires = "source")]
        remote: Option<String>,
        /// Publish the current committed branch after creation.
        #[arg(long, requires = "source")]
        push: bool,
    },
    /// List repositories owned by an account or organization.
    List {
        owner: Option<String>,
        #[arg(long,short='L',default_value_t=30,value_parser=clap::value_parser!(u32).range(1..=10000))]
        limit: u32,
    },
    /// Inspect a repository or the unique signed-in HTTPS remote.
    View {
        #[arg(value_name = "[HOST/]OWNER/NAME")]
        name: Option<String>,
        #[arg(long, short = 'R')]
        repo: Option<String>,
    },
    /// Clone a repository over HTTPS using Git.
    Clone {
        #[arg(value_name = "[HOST/]OWNER/NAME")]
        name: String,
        directory: Option<PathBuf>,
    },
}

#[derive(Args)]
pub struct Initial {
    /// Include an initial README.md.
    #[arg(long)]
    add_readme: bool,
    /// Use a name from crab repo gitignore list.
    #[arg(long, short = 'g')]
    gitignore: Option<String>,
    /// Use an identifier from crab repo license list.
    #[arg(long, short = 'l')]
    license: Option<String>,
}

#[derive(Subcommand)]
pub enum Template {
    /// List names in the server catalog.
    List,
    /// Print the template with example substitutions.
    View { name: String },
}

fn template_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

impl Template {
    async fn run(
        &self,
        kind: &str,
        schema: &'static str,
        options: &Options,
        accounts: &Accounts,
    ) -> crate::core::error::Result<()> {
        let (host, login) = select(accounts, options.hostname.as_deref())?;
        let client = Client::new(host, &login.token)?;
        let path = format!("/api/v3/crab/templates/{kind}");
        match self {
            Self::List => {
                let items: Vec<String> = client.get(&path).await?;
                if !items.iter().all(|item| template_name(item)) {
                    return Err(Error::Invalid("Invalid template name").into());
                }
                options.print(schema, json!({"items":items,"hasMore":false}), || {
                    println!("{}", items.join("\n"));
                })
            }
            Self::View { name } => {
                if !template_name(name) {
                    return Err(Error::Input("Invalid template name").into());
                }
                let result: Value = client.get(&format!("{path}/{name}")).await?;
                let body = result["body"]
                    .as_str()
                    .filter(|body| {
                        result["name"] == *name
                            && !body
                                .chars()
                                .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
                    })
                    .ok_or(Error::Invalid("Invalid template response"))?;
                options.print(schema, &result, || print!("{body}"))
            }
        }
    }
}

pub(super) fn component(value: &str) -> bool {
    (1..=100).contains(&value.len())
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub(super) fn target(value: &str, hostname: Option<&str>) -> Result<(Option<String>, String)> {
    let invalid = Error::Input("Expected [HOST/]OWNER/NAME");
    let mut parts = value.rsplit('/');
    let name = parts
        .next()
        .filter(|s| component(s))
        .ok_or(Error::Input("Invalid repository name"))?;
    let owner = parts.next().filter(|s| component(s)).ok_or(invalid)?;
    let host = parts
        .next()
        .map(authority)
        .transpose()
        .map_err(Error::Input)?;
    if parts.next().is_some() || host.as_deref().zip(hostname).is_some_and(|(a, b)| a != b) {
        return Err(Error::Input("Invalid target or conflicting hostnames"));
    }
    Ok((
        host.or_else(|| hostname.map(str::to_owned)),
        format!("{owner}/{name}"),
    ))
}

pub(super) fn remote(value: &str) -> Option<(String, String)> {
    let (host, path) = value.strip_prefix("https://")?.split_once('/')?;
    let host = authority(host).ok()?;
    let path = path.strip_prefix("git/").unwrap_or(path);
    let path = path.strip_suffix(".git")?;
    let (owner, name) = path.split_once('/')?;
    (component(owner) && component(name)).then(|| (host, path.to_owned()))
}

pub(super) async fn infer(accounts: &Accounts, hostname: Option<&str>) -> Result<(String, String)> {
    let mut choices = BTreeSet::new();
    for url in git::remotes().await? {
        if let Some((host, name)) = remote(&url)
            && accounts.contains_key(&host)
            && hostname.is_none_or(|h| h == host)
        {
            choices.insert((host, name));
        }
    }
    if choices.len() > 1 {
        return Err(Error::Input(
            "Multiple Crab Server remotes. Specify HOST/OWNER/NAME.",
        ));
    }
    choices.pop_first().ok_or(Error::Input(
        "No signed-in HTTPS remote. Specify OWNER/NAME.",
    ))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub(super) struct Repository {
    #[serde(rename(deserialize = "full_name"))]
    name_with_owner: String,
    #[serde(rename(deserialize = "html_url"))]
    url: String,
    clone_url: String,
    visibility: String,
    description: Option<String>,
    default_branch: Option<String>,
    permissions: Option<Value>,
    #[serde(rename(deserialize = "archived"))]
    is_archived: Option<bool>,
    #[serde(rename(deserialize = "fork"))]
    is_fork: Option<bool>,
    homepage: Option<String>,
    is_template: Option<bool>,
    topics: Option<Vec<String>>,
}

pub(super) async fn lookup(client: &Client<'_>, full: &str) -> Result<Repository> {
    let repo: Repository = client.get(&format!("/api/v3/repos/{full}")).await?;
    repo.validate(client.host, full)?;
    Ok(repo)
}

pub(super) async fn require_push(client: &Client<'_>, full: &str) -> Result<()> {
    let repo = lookup(client, full).await?;
    if repo.is_archived == Some(true) || !repo.permissions.is_some_and(|p| p["push"] == true) {
        return Err(Error::Access(
            "Repository is archived or the account lacks write access",
        ));
    }
    Ok(())
}

impl Repository {
    fn validate(&self, host: &str, name: &str) -> Result<()> {
        let full = &self.name_with_owner;
        if !full.eq_ignore_ascii_case(name)
            || self.url != format!("https://{host}/{full}")
            || self.clone_url != format!("{}.git", self.url)
            || !matches!(self.visibility.as_str(), "private" | "public")
        {
            return Err(Error::Invalid(
                "Server returned an unexpected repository or URL",
            ));
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Detail<'a> {
    host: &'a str,
    #[serde(flatten)]
    repository: &'a Repository,
    #[serde(skip_serializing_if = "Option::is_none")]
    directory: Option<&'a Path>,
}

pub(super) async fn resolve(
    accounts: &Accounts,
    hostname: Option<&str>,
    name: Option<&str>,
    repo: Option<&str>,
) -> Result<(String, String)> {
    let (host, full) = if let Some(value) = name.or(repo) {
        let (host, full) = target(value, hostname)?;
        if let (Some(_), Some(other)) = (name, repo) {
            let (second, other) = target(other, host.as_deref())?;
            if other != full {
                return Err(Error::Input("Conflicting repository arguments"));
            }
            (second, full)
        } else {
            (host, full)
        }
    } else {
        let (host, full) = infer(accounts, hostname).await?;
        (Some(host), full)
    };
    Ok((select(accounts, host.as_deref())?.0.to_owned(), full))
}

impl Repo {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Admin(action) => action.schema(),
            Self::Browse(action) => action.schema(),
            Self::Gitignore {
                action: Template::List,
            } => "server.repo.gitignore.list",
            Self::Gitignore { .. } => "server.repo.gitignore.view",
            Self::License {
                action: Template::List,
            } => "server.repo.license.list",
            Self::License { .. } => "server.repo.license.view",
            Self::Create { .. } => "server.repo.create",
            Self::List { .. } => "server.repo.list",
            Self::View { .. } => "server.repo.view",
            Self::Clone { .. } => "server.repo.clone",
        }
    }

    pub(super) async fn run(
        self,
        options: &Options,
        accounts: &Accounts,
    ) -> crate::core::error::Result<()> {
        let schema = self.schema();
        let hostname = options.hostname.as_deref();
        let (host, name, directory) = match &self {
            Self::Admin(action) => return action.run(options, accounts).await,
            Self::Browse(action) => return action.run(options, accounts).await,
            Self::Gitignore { action } => {
                return action.run("gitignore", schema, options, accounts).await;
            }
            Self::License { action } => {
                return action.run("license", schema, options, accounts).await;
            }
            Self::List { owner, limit } => {
                let (host, login) = select(accounts, hostname)?;
                let client = Client::new(host, &login.token)?;
                let items = list(
                    &client,
                    owner.as_deref().unwrap_or(&login.login),
                    *limit as usize,
                )
                .await?;
                return options.print(schema, &items, || {
                    for row in &items.items {
                        println!(
                            "{}\t{}\t{}",
                            row.name_with_owner,
                            row.visibility,
                            row.description.as_deref().unwrap_or("")
                        );
                    }
                });
            }
            Self::Create { name, clone, .. } => {
                let (host, login) = select(accounts, hostname)?;
                let full = if name.contains('/') {
                    name.clone()
                } else {
                    format!("{}/{name}", login.login)
                };
                let (_, full) = target(&full, Some(host))?;
                if name.matches('/').count() > 1 {
                    return Err(Error::Input("Expected [OWNER/]NAME").into());
                }
                let path =
                    clone.then(|| PathBuf::from(full.rsplit('/').next().unwrap_or_default()));
                (host.to_owned(), full, path)
            }
            Self::View { name, repo } => {
                let (host, full) =
                    resolve(accounts, hostname, name.as_deref(), repo.as_deref()).await?;
                (host, full, None)
            }
            Self::Clone { name, directory } => {
                let (host, full) = target(name, hostname)?;
                let path = directory
                    .clone()
                    .unwrap_or_else(|| PathBuf::from(full.rsplit('/').next().unwrap_or_default()));
                (
                    select(accounts, host.as_deref())?.0.to_owned(),
                    full,
                    Some(path),
                )
            }
        };
        let (_, login) = select(accounts, Some(&host))?;
        let client = Client::new(&host, &login.token)?;
        let created = matches!(self, Self::Create { .. });
        let repo = if let Self::Create {
            private,
            public,
            description,
            initial,
            source,
            remote,
            push,
            ..
        } = self
        {
            let source = match source {
                Some(path) => Some(
                    super::source::Source::prepare(
                        path,
                        remote,
                        push,
                        &format!("https://{host}/{name}.git"),
                    )
                    .await?,
                ),
                None => None,
            };
            let visibility = visibility(private, public, options.json)?;
            let repo = create(
                &client,
                login,
                &name,
                visibility,
                description.as_deref(),
                initial,
            )
            .await?;
            if let Some(source) = source {
                source
                    .attach(&host, login.generation, &repo.clone_url)
                    .await
                    .map_err(|source| Error::Publication {
                        url: repo.url.clone(),
                        source: Box::new(source),
                    })?;
            }
            repo
        } else {
            lookup(&client, &name).await?
        };
        if let Some(path) = directory.as_deref() {
            let result =
                git::clone_repo(&host, login.generation, &repo.clone_url, path, options.json).await;
            if let Err(error) = result {
                if created {
                    return Err(Error::Partial {
                        url: repo.url,
                        target: format!("{host}/{name}"),
                        source: Box::new(error),
                    }
                    .into());
                }
                return Err(error.into());
            }
        }
        options.print(
            schema,
            Detail {
                host: &host,
                repository: &repo,
                directory: directory.as_deref(),
            },
            || {
                if !created && directory.is_none() {
                    println!("{}  {}", repo.name_with_owner, repo.visibility);
                    if let Some(description) = &repo.description {
                        println!("{description}");
                    }
                    println!(
                        "Default branch: {}",
                        repo.default_branch.as_deref().unwrap_or("(empty)")
                    );
                    println!("Clone: {}", repo.clone_url);
                }
                println!("{}", repo.url);
            },
        )
    }
}

fn visibility(private: bool, public: bool, json: bool) -> Result<&'static str> {
    if private {
        return Ok("private");
    }
    if public {
        return Ok("public");
    }
    if !json && std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
        eprint!("Visibility [private/public] (private): ");
        let mut choice = String::new();
        if std::io::stdin().read_line(&mut choice)? > 0 {
            match choice.trim() {
                "private" | "" => return Ok("private"),
                "public" => return Ok("public"),
                _ => {}
            }
        }
    }
    Err(Error::Input(
        "Specify --private or --public for repository creation",
    ))
}

async fn create(
    client: &Client<'_>,
    login: &ServerLogin,
    full: &str,
    visibility: &str,
    description: Option<&str>,
    initial: Initial,
) -> Result<Repository> {
    let (owner, name) = full
        .split_once('/')
        .ok_or(Error::Input("Expected OWNER/NAME"))?;
    if description.is_some_and(|s| s.chars().count() > 350 || s.chars().any(char::is_control)) {
        return Err(Error::Input(
            "Use a single-line description of at most 350 characters",
        ));
    }
    if [initial.gitignore.as_deref(), initial.license.as_deref()]
        .into_iter()
        .flatten()
        .any(|name| !template_name(name))
    {
        return Err(Error::Input(
            "Expected a template name from the server catalog",
        ));
    }
    let viewer = client.verify(login).await?;
    if !viewer.scopes.iter().any(|scope| scope == "repo") {
        return Err(Error::Access("Repository creation requires the repo scope"));
    }
    let path = if owner.eq_ignore_ascii_case(&login.login) {
        "/api/v3/user/repos".to_owned()
    } else {
        let account: Value = client.get(&format!("/api/v3/orgs/{owner}")).await?;
        if account["type"] != "Organization"
            || !account["login"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(owner))
        {
            return Err(Error::Input("Choose your own namespace or an organization"));
        }
        format!("/api/v3/orgs/{owner}/repos")
    };
    if snapshot()?.get(client.host).map(|l| l.generation) != Some(login.generation) {
        return Err(Error::Access("Login changed before creation"));
    }
    let body = json!({"name":name,"description":description,"visibility":visibility,
        "auto_init":initial.add_readme,"gitignore_template":initial.gitignore,"license_template":initial.license});
    let result: Result<Repository> = client.post(&path, &body).await;
    match result.and_then(|repo| {
        repo.validate(client.host, full)?;
        if repo.visibility != visibility {
            return Err(Error::Invalid("Unexpected repository visibility"));
        }
        Ok(repo)
    }) {
        Ok(repo) => Ok(repo),
        Err(err @ (Error::Access(_) | Error::Rejected(400..=499, _))) => Err(err),
        Err(source) => {
            // Creation has no client receipt. A matching name may belong to
            // a concurrent request, so even a successful read cannot authorize cloning.
            let observation = match client
                .get::<Repository>(&format!("/api/v3/repos/{full}"))
                .await
            {
                Ok(repo) if repo.validate(client.host, full).is_ok() => {
                    "A repository is visible at this name."
                }
                _ => "The repository could not be verified.",
            };
            Err(Error::Unknown {
                url: format!("https://{}/{full}", client.host),
                observation,
                source: Box::new(source),
            })
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    name_with_owner: String,
    url: String,
    description: Option<String>,
    visibility: String,
    is_archived: bool,
    is_fork: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Listing {
    items: Vec<Row>,
    has_more: bool,
}

#[derive(Deserialize)]
struct Page {
    nodes: Vec<Row>,
    #[serde(rename = "pageInfo")]
    info: PageInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

async fn list(client: &Client<'_>, owner: &str, limit: usize) -> Result<Listing> {
    if !component(owner) {
        return Err(Error::Input("Invalid repository owner"));
    }
    let query = r"query($owner:String!, $first:Int!, $after:String) {
      repositoryOwner(login:$owner) { repositories(first:$first,after:$after) {
        nodes { nameWithOwner url description visibility isArchived isFork }
        pageInfo { hasNextPage endCursor }
      } }
    }";
    let mut items = Vec::new();
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    loop {
        let first = (limit - items.len()).min(100);
        let mut response: Value = client
            .post(
                "/api/graphql",
                &json!({"query":query,"variables":{"owner":owner,"first":first,"after":cursor}}),
            )
            .await?;
        if response.get("errors").is_some() {
            return Err(Error::Rejected(
                200,
                "Repository query failed. Check the owner and access permissions.",
            ));
        }
        if response["data"]["repositoryOwner"].is_null() {
            return Err(Error::Rejected(404, "Unknown repository owner."));
        }
        let mut page: Page =
            serde_json::from_value(response["data"]["repositoryOwner"]["repositories"].take())?;
        if page.nodes.len() > first {
            return Err(Error::Invalid("Too many results from server"));
        }
        for row in &mut page.nodes {
            if !row
                .name_with_owner
                .split_once('/')
                .is_some_and(|(o, n)| o.eq_ignore_ascii_case(owner) && component(n))
                || row.url != format!("https://{}/{}", client.host, row.name_with_owner)
            {
                return Err(Error::Invalid("Unexpected repository in listing"));
            }
            row.visibility.make_ascii_lowercase();
        }
        items.extend(page.nodes);
        let has_more = page.info.has_next_page;
        if !has_more {
            return Ok(Listing { items, has_more });
        }
        cursor = page
            .info
            .end_cursor
            .filter(|c| !c.is_empty() && seen.insert(c.clone()));
        if cursor.is_none() || seen.len() > limit {
            return Err(Error::Invalid("Repository pagination did not advance"));
        }
        if items.len() == limit {
            return Ok(Listing { items, has_more });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_template_keys_cannot_add_path_segments() {
        for name in ["C++", "Apache-2.0", "Rust"] {
            assert!(template_name(name));
        }
        for name in ["", "..", "a/b", "%2f", "abc?x=1", "a#b"] {
            assert!(!template_name(name));
        }
    }

    #[test]
    fn only_crab_https_layouts_identify_repositories() {
        for path in ["me/demo.git", "git/me/demo.git"] {
            assert_eq!(
                remote(&format!("https://Host.test:8443/{path}")),
                Some(("host.test:8443".into(), "me/demo".into()))
            );
        }
        for url in [
            "crab://bucket/me/demo.git",
            "file:///me/demo.git",
            "https://me@host.test/me/demo.git",
            "https://host.test/me/demo.git?foo",
            "https://host.test/../demo.git",
            "https://host.test/a/b/c.git",
        ] {
            assert_eq!(remote(url), None, "{url}");
        }
    }

    #[test]
    fn conflicting_hosts_and_unsafe_names_fail_before_dispatch() {
        for name in [
            "x.test/me/demo",
            "owner/..",
            "owner/%2F",
            "a/b/c/d",
            "../r",
            "owner/",
            "name",
        ] {
            assert!(target(name, Some("host.test")).is_err(), "{name}");
        }
        assert_eq!(
            target("host.test:443/me/demo", Some("host.test")).unwrap(),
            (Some("host.test".into()), "me/demo".into())
        );
    }

    #[test]
    fn clone_is_bound_to_the_exact_selected_repository() {
        let mut repo: Repository = serde_json::from_value(json!({
            "full_name":"me/demo","html_url":"https://host.test/me/demo",
            "clone_url":"https://host.test/me/demo.git","visibility":"private"
        }))
        .unwrap();
        assert!(repo.validate("host.test", "me/demo").is_ok());
        for url in [
            "https://host.test:8443/me/demo.git",
            "https://other.test/me/demo.git",
            "https://host.test/me/other.git",
            "http://host.test/me/demo.git",
        ] {
            repo.clone_url = url.into();
            assert!(repo.validate("host.test", "me/demo").is_err(), "{url}");
        }
    }
}
