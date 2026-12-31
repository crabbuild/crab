//! One server cursor page at a time, including sparse code search pages.
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{
    Accounts, Client, Error, Options, Result,
    collaboration::{Kind, Limit, Target, field, safe, scoped_search},
    pr::validate_oid,
    select, snapshot,
};

pub(super) fn url(path: &str, params: &[(&str, &str)]) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    format!("{path}?{query}")
}

fn workspace<'a>(accounts: &'a Accounts, options: &'a Options) -> Result<Client<'a>> {
    let (host, login) = select(accounts, options.hostname.as_deref())?;
    Client::new(host, &login.token)
}

pub(super) fn finish_page(page: &mut Value, prior: Option<&str>, limit: usize) -> Result<()> {
    let more = match page.get("next") {
        Some(Value::Null) => false,
        Some(Value::String(next))
            if !next.is_empty()
                && next.len() <= 16384
                && next.bytes().all(|b| b.is_ascii_graphic())
                && Some(next.as_str()) != prior =>
        {
            true
        }
        _ => return Err(Error::Invalid("Missing, invalid or repeated page cursor")),
    };
    if items(page)?.len() > limit {
        return Err(Error::Invalid("Invalid discovery page"));
    }
    page["hasMore"] = json!(more);
    Ok(())
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(String::new, |s| safe(s).replace('\n', " "))
}

pub(super) fn render_page(data: &Value) {
    if let Some(commit) = data["commit"].as_str() {
        println!("Commit {}", safe(commit));
    }
    for item in data["items"].as_array().into_iter().flatten() {
        if item["number"].is_u64() {
            let repo = &item["repository"];
            println!(
                "{}/{}#{}  {}  {}",
                text(&repo["owner"]),
                text(&repo["name"]),
                item["number"],
                text(&item["state"]),
                text(&item["title"])
            );
        } else if item["lines"].is_array() {
            println!(
                "{}  {}  {}",
                text(&item["repository"]),
                text(&item["commit"]),
                text(&item["path"])
            );
            for line in item["lines"].as_array().into_iter().flatten() {
                println!(
                    "  {}  {}{}{}",
                    line["line"],
                    text(&line["before"]),
                    text(&line["matched"]),
                    text(&line["after"])
                );
            }
        } else if item["path"].is_string() {
            println!(
                "{}  {}  {}",
                text(&item["kind"]),
                text(&item["oid"]),
                text(&item["path"])
            );
        } else {
            println!(
                "{}/{}  {}",
                text(&item["owner"]),
                text(&item["name"]),
                text(&item["description"])
            );
        }
    }
    if data["skipped"].as_u64().is_some_and(|n| n > 0) {
        eprintln!("Skipped {} files", data["skipped"]);
    }
    if let Some(next) = data["next"].as_str() {
        eprintln!("Continue with --cursor {next}");
    }
}

#[derive(Args)]
pub struct DiscussionQuery {
    #[command(flatten)]
    size: Limit,
    /// Search across accessible repositories instead of the inferred remote.
    #[arg(long, conflicts_with_all = ["repo","after"])]
    workspace: bool,
    /// Restrict workspace results to this owner.
    #[arg(long, requires = "workspace")]
    owner: Option<String>,
    #[arg(long, allow_hyphen_values = true, requires = "workspace")]
    cursor: Option<String>,
    #[arg(required = true)]
    terms: Vec<String>,
}

#[derive(Args)]
pub struct Page {
    /// Number of results in this page.
    #[arg(short='L', long, default_value_t=30, value_parser=clap::value_parser!(u8).range(1..=50))]
    limit: u8,
    /// Continue a previous page using the same search and filters.
    #[arg(long, allow_hyphen_values = true)]
    cursor: Option<String>,
}

#[derive(Subcommand)]
pub enum Search {
    /// Search issues in this repository or across the workspace.
    Issues(DiscussionQuery),
    /// Search pull requests in this repository or across the workspace.
    Prs(DiscussionQuery),
    /// Search the visible repository catalog.
    Repos {
        #[command(flatten)]
        page: Page,
        #[arg(required = true)]
        terms: Vec<String>,
    },
    /// Find files across the workspace, or in one repository with -R.
    Code {
        #[arg(required = true)]
        terms: Vec<String>,
        #[arg(long, default_value="any", value_parser=["any","content","path","symbol"])]
        kind: String,
        #[arg(long)]
        directory: Option<String>,
        #[arg(long)]
        case_sensitive: bool,
        #[arg(long, allow_hyphen_values = true)]
        cursor: Option<String>,
        /// Branch, tag or commit in the selected repository.
        #[arg(long = "ref", requires = "repo")]
        revision: Option<String>,
        /// Repository page size. Workspace pages cover up to 20 files.
        #[arg(short='L',long,requires="repo",value_parser=clap::value_parser!(u8).range(1..=40))]
        limit: Option<u8>,
    },
}

impl Search {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Issues(_) => "server.search.issues",
            Self::Prs(_) => "server.search.prs",
            Self::Code { .. } => "server.search.code",
            Self::Repos { .. } => "server.search.repos",
        }
    }

    pub(super) async fn run(
        self,
        target: &Target,
        schema: &'static str,
    ) -> crate::core::error::Result<()> {
        let accounts = snapshot()?;
        let data = match &self {
            Self::Issues(terms) | Self::Prs(terms) => {
                let issues = matches!(self, Self::Issues(_));
                let words = terms.terms.join(" ");
                if !terms.workspace {
                    let kind = if issues { Kind::Issue } else { Kind::Pull };
                    let repo = target.resolve(&accounts).await?;
                    let data = scoped_search(
                        &repo,
                        kind,
                        &words,
                        terms.size.limit,
                        terms.size.after.as_deref(),
                    )
                    .await?;
                    return target.print(schema, data);
                }
                let limit = u8::try_from(terms.size.limit)
                    .ok()
                    .filter(|n| *n <= 50)
                    .ok_or(Error::Input("Workspace pages support at most 50 results"))?;
                let client = workspace(&accounts, &target.options)?;
                let mut params = vec![("q", words.as_str())];
                if let Some(owner) = &terms.owner {
                    if !crab_cli_hosted_target::component(owner) {
                        return Err(Error::Input("Expected an owner name").into());
                    }
                    params.push(("scope", owner));
                }
                let path = if issues {
                    "/api/v3/crab/search/issues"
                } else {
                    "/api/v3/crab/search/prs"
                };
                let page = Page {
                    limit,
                    cursor: terms.cursor.clone(),
                };
                let kind = if issues { "issue" } else { "pull" };
                page.work(&client, path, kind, &params).await?
            }
            Self::Repos { page, terms } => {
                if target.repo.is_some() {
                    return Err(Error::Input("Search the catalog without --repo").into());
                }
                let client = workspace(&accounts, &target.options)?;
                let mut data = page
                    .read(
                        &client,
                        "/api/v3/crab/search/repos",
                        &[("q", &terms.join(" "))],
                    )
                    .await?;
                data["items"] = data
                    .as_object_mut()
                    .and_then(|o| o.remove("repositories"))
                    .ok_or(Error::Invalid("Missing repository results"))?;
                finish_page(&mut data, page.cursor.as_deref(), page.limit.into())?;
                for row in items(&data)? {
                    field(row, "owner")?;
                    field(row, "name")?;
                }
                data
            }
            Self::Code {
                terms,
                kind,
                directory,
                case_sensitive,
                cursor,
                revision,
                limit,
            } => {
                let query = terms.join(" ");
                let mut params = vec![("q", query.as_str()), ("kind", kind.as_str())];
                if *case_sensitive {
                    params.push(("case_sensitive", "true"));
                }
                if let Some(c) = cursor {
                    params.push(("cursor", c));
                }
                let size = limit.unwrap_or(20);
                let mut data: Value;
                if target.repo.is_some() {
                    let repo = target.resolve(&accounts).await?;
                    let n = size.to_string();
                    params.push(("limit", &n));
                    if let Some(path) = directory {
                        params.push(("path", path));
                    }
                    if let Some(rev) = revision {
                        params.push(("rev", rev));
                    }
                    let path = format!("/api/v3/crab/repos/{}/browse/code-search", repo.full);
                    data = repo.client.get(&url(&path, &params)).await?;
                    let oid = field(&data, "commit")?.to_owned();
                    annotate(&mut data["items"], &repo.full, &oid)?;
                } else {
                    let client = workspace(&accounts, &target.options)?;
                    if let Some(path) = directory {
                        params.push(("directory", path));
                    }
                    data = client
                        .get(&url("/api/v3/crab/search/code", &params))
                        .await?;
                    let mut files = Vec::new();
                    let mut groups = data
                        .as_object_mut()
                        .and_then(|o| o.remove("groups"))
                        .ok_or(Error::Invalid("Missing code results"))?;
                    for group in groups
                        .as_array_mut()
                        .ok_or(Error::Invalid("Invalid code results"))?
                    {
                        let name = format!("{}/{}", field(group, "owner")?, field(group, "name")?);
                        let mut rows = group["files"].take();
                        annotate(&mut rows, &name, field(group, "commit")?)?;
                        files.append(rows.as_array_mut().ok_or(Error::Invalid("Missing files"))?);
                    }
                    data["items"] = Value::Array(files);
                }
                finish_page(&mut data, cursor.as_deref(), size.into())?;
                data
            }
        };
        target.options.print(schema, &data, || render_page(&data))
    }
}

fn annotate(rows: &mut Value, repo: &str, commit: &str) -> Result<()> {
    validate_oid(commit)?;
    for row in rows
        .as_array_mut()
        .ok_or(Error::Invalid("Missing code matches"))?
    {
        field(row, "path")?;
        field(row, "path_hex")?;
        if !row["lines"].is_array() {
            return Err(Error::Invalid("Missing code lines"));
        }
        row["repository"] = json!(repo);
        row["commit"] = json!(commit);
    }
    Ok(())
}

fn items(data: &Value) -> Result<&[Value]> {
    data["items"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Error::Invalid("Missing items"))
}

impl Page {
    async fn read(
        &self,
        client: &Client<'_>,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Value> {
        let limit = self.limit.to_string();
        let mut fields = params.to_vec();
        fields.push(("limit", &limit));
        if let Some(cursor) = &self.cursor {
            fields.push(("after", cursor));
        }
        client.get(&url(path, &fields)).await
    }

    async fn work(
        &self,
        client: &Client<'_>,
        path: &str,
        kind: &str,
        params: &[(&str, &str)],
    ) -> Result<Value> {
        let mut data = self.read(client, path, params).await?;
        finish_page(&mut data, self.cursor.as_deref(), self.limit.into())?;
        for row in items(&data)? {
            if row["kind"] != kind || !row["number"].is_u64() {
                return Err(Error::Invalid("Unexpected discussion type or number"));
            }
            field(row, "title")?;
            field(&row["repository"], "owner")?;
            field(&row["repository"], "name")?;
        }
        Ok(data)
    }
}

#[derive(Args)]
pub struct Inbox {
    /// Select one feed. By default show assignments, review requests and authored PRs.
    #[arg(long, value_parser=["assigned","authored","review-requested"])]
    relation: Option<String>,
    /// Defaults to issues for assignments and PRs for other relations.
    #[arg(long, requires="relation",value_parser=["issue","pr"])]
    kind: Option<String>,
    #[arg(long,default_value="open",value_parser=["open","closed","all"])]
    state: String,
    #[command(flatten)]
    page: Page,
}

impl Inbox {
    pub(super) async fn run(
        &self,
        options: &Options,
        schema: &'static str,
    ) -> crate::core::error::Result<()> {
        let accounts = snapshot()?;
        let client = workspace(&accounts, options)?;
        let feed = async |kind: &str, relation: &str| {
            self.page
                .work(
                    &client,
                    "/api/v3/crab/status",
                    kind,
                    &[
                        ("kind", kind),
                        ("relation", relation),
                        ("state", &self.state),
                    ],
                )
                .await
        };
        if let Some(relation) = &self.relation {
            let default = if relation == "assigned" {
                "issue"
            } else {
                "pr"
            };
            let kind = if self.kind.as_deref().unwrap_or(default) == "pr" {
                "pull"
            } else {
                "issue"
            };
            if relation == "review-requested" && (kind != "pull" || self.state != "open") {
                return Err(Error::Input("Review requests require open pull requests").into());
            }
            let data = feed(kind, &relation.replace('-', "_")).await?;
            return options.print(schema, &data, || render_page(&data));
        }
        if self.page.cursor.is_some() || self.state != "open" {
            return Err(
                Error::Input("Choose a single --relation for a cursor or state filter").into(),
            );
        }
        let (assigned, reviews, authored) = tokio::try_join!(
            feed("issue", "assigned"),
            feed("pull", "review_requested"),
            feed("pull", "authored")
        )?;
        let data = json!({"assigned":assigned,"reviewRequested":reviews,"authored":authored});
        options.print(schema, &data, || {
            for (key, title) in [
                ("assigned", "Issues assigned to you"),
                ("reviewRequested", "Review requests"),
                ("authored", "Your pull requests"),
            ] {
                println!("{title}");
                render_page(&data[key]);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_page_preserves_progress_and_rejects_missing_or_repeated_cursors() {
        let mut page = json!({"items":[],"next":"advance"});
        finish_page(&mut page, None, 20).unwrap();
        assert_eq!(page["hasMore"], true);
        assert!(finish_page(&mut page, Some("advance"), 20).is_err());
        assert!(finish_page(&mut json!({"items":[]}), None, 20).is_err());
        assert!(finish_page(&mut json!({"items":[1,2],"next":null}), None, 1).is_err());
    }

    #[test]
    fn query_and_cursor_cannot_change_the_resource_or_scope() {
        let path = url(
            "/api/v3/crab/search/issues",
            &[("q", "a&kind=pull #"), ("after", "x/+=?")],
        );
        assert_eq!(
            path,
            "/api/v3/crab/search/issues?q=a%26kind%3Dpull+%23&after=x%2F%2B%3D%3F"
        );
    }
}
