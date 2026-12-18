//! Repository-bound requests shared by issues, pull requests and labels.
use super::{Accounts, Client, Error, Options, Result, ServerLogin, repo, select, snapshot};
use clap::{Args, Subcommand, ValueEnum};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Args)]
pub struct Target {
    #[command(flatten)]
    pub(super) options: Options,
    /// Select [HOST/]OWNER/NAME instead of inferring the signed-in Git remote.
    #[arg(short = 'R', long, global = true)]
    repo: Option<String>,
}

pub(super) struct Repository<'a> {
    pub client: Client<'a>,
    pub login: &'a ServerLogin,
    pub full: String,
}

impl Target {
    pub(super) async fn resolve<'a>(&self, accounts: &'a Accounts) -> Result<Repository<'a>> {
        let hostname = self.options.hostname.as_deref();
        let (host, full) = if let Some(name) = &self.repo {
            let (host, full) = repo::target(name, hostname)?;
            (select(accounts, host.as_deref())?.0.to_owned(), full)
        } else {
            repo::infer(accounts, hostname).await?
        };
        let (host, login) = accounts
            .get_key_value(&host)
            .ok_or(Error::Access("No login for that server"))?;
        Ok(Repository {
            client: Client::new(host, &login.token)?,
            login,
            full,
        })
    }

    pub(super) fn print(
        &self,
        schema: &'static str,
        data: Value,
    ) -> crate::core::error::Result<()> {
        self.options.print(schema, &data, || {
            if schema == "server.issue.status" {
                for (section, title) in [
                    ("assigned", "Assigned to you"),
                    ("authored", "Opened by you"),
                ] {
                    println!("{title}");
                    if let Some(rows) = data[section]["items"].as_array() {
                        for row in rows {
                            print_row(row);
                        }
                    }
                    if data[section]["hasMore"] == true {
                        println!("More results available via crab search issues");
                    }
                }
            } else if let Some(items) = data["items"].as_array() {
                if schema == "server.pr.pending-review" {
                    if let Some(version) = data["version"].as_str().filter(|_| !items.is_empty()) {
                        println!("Draft {}", safe(version));
                    } else {
                        println!("No pending comments");
                    }
                }
                if schema == "server.pr.reviewers" && items.is_empty() {
                    println!("No reviews or requests");
                }
                for row in items {
                    print_row(row);
                    if schema == "server.pr.pending-review"
                        && let Some(body) = row["body"].as_str()
                    {
                        println!("{}", safe(body));
                    }
                }
                if data["hasMore"] == true {
                    eprintln!("More results available. Increase --limit to see them.");
                }
            } else {
                print_row(&data);
                if let Some(body) = data["body"].as_str().filter(|body| !body.is_empty()) {
                    println!("\n{}", safe(body));
                }
                if let Some(url) = data["url"].as_str() {
                    println!("{}", safe(url));
                }
            }
        })
    }
}

fn safe(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

fn print_row(row: &Value) {
    let fields = [
        "number",
        "state",
        "title",
        "name",
        "context",
        "status",
        "conclusion",
        "color",
        "description",
        "headOid",
        "mergeOid",
        "result",
    ];
    let columns = fields
        .iter()
        .filter_map(|k| match &row[*k] {
            Value::String(s) => Some(safe(s).replace('\n', " ")),
            Value::Number(n) => Some(format!("#{n}")),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !columns.is_empty() {
        println!("{}", columns.join("\t"));
    }
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or(Error::Invalid("Missing required Crab Server field"))
}

#[derive(Args)]
pub struct Limit {
    /// Maximum number of results.
    #[arg(short='L',long,default_value_t=30,value_parser=clap::value_parser!(u32).range(1..=10000))]
    pub(super) limit: u32,
}

#[derive(Subcommand)]
pub enum Org {
    /// List organizations you belong to.
    List(Limit),
}

impl Org {
    pub(super) async fn run(
        self,
        options: &Options,
        schema: &'static str,
    ) -> crate::core::error::Result<()> {
        let Self::List(limit) = self;
        let accounts = snapshot()?;
        let (host, login) = select(&accounts, options.hostname.as_deref())?;
        let client = Client::new(host, &login.token)?;
        let viewer = client.verify(login).await?;
        if !viewer
            .scopes
            .iter()
            .any(|s| s == "read:org" || s == "admin:org" || s == "write:org")
        {
            return Err(Error::Access("Organization listing requires read:org scope").into());
        }
        let query = "query($first:Int!,$after:String){
            viewer { items:organizations(first:$first,after:$after){
                nodes { id login description url } pageInfo { hasNextPage endCursor }
            } }
        }";
        let data = pages(&client, query, json!({}), "/viewer/items", limit.limit).await?;
        options.print(schema, &data, || {
            if let Some(items) = data["items"].as_array() {
                for item in items {
                    if let Some(login) = item["login"].as_str() {
                        println!("{}", safe(login));
                    }
                }
            }
        })
    }
}

// Follow opaque cursors on the same document. The caller supplies only fixed
// selections and passes all server or user strings in variables.
async fn pages(
    client: &Client<'_>,
    query: &str,
    mut vars: Value,
    path: &str,
    limit: u32,
) -> Result<Value> {
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    loop {
        let first = (limit as usize - items.len()).min(100);
        vars["first"] = json!(first);
        let mut data = client.graphql(query, vars.clone()).await?;
        let page = data
            .pointer_mut(path)
            .ok_or(Error::Rejected(404, "Repository or collection unavailable"))?;
        let more = page["pageInfo"]["hasNextPage"]
            .as_bool()
            .ok_or(Error::Invalid("Invalid pagination metadata"))?;
        let nodes = page["nodes"]
            .as_array_mut()
            .ok_or(Error::Invalid("Invalid collection"))?;
        if nodes.len() > first || nodes.iter().any(|n| !n.is_object()) || more && nodes.is_empty() {
            return Err(Error::Invalid("Invalid page of results"));
        }
        items.append(nodes);
        if !more || items.len() == limit as usize {
            return Ok(json!({"items":items,"hasMore":more}));
        }
        let cursor = field(&page["pageInfo"], "endCursor")?;
        if !seen.insert(cursor.to_owned()) {
            return Err(Error::Invalid("Repeated pagination cursor"));
        }
        vars["after"] = json!(cursor);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Issue,
    Pull,
}

pub(super) const SUMMARY: &str = "id number title state url";
pub(super) const PULL_FIELDS: &str = "id number title state url isDraft headRefName baseRefName headOid:headRefOid headRepository { nameWithOwner } merged mergeCommit { oid }";
pub(super) const DETAILS: &str = "body author { login } labels(first:100) { nodes { id name } pageInfo { hasNextPage } } assignees(first:100) { nodes { id login } pageInfo { hasNextPage } }";

#[derive(ValueEnum, Clone, Copy)]
enum State {
    Open,
    Closed,
    All,
    Merged,
}

#[derive(Args)]
pub struct List {
    #[command(flatten)]
    size: Limit,
    #[arg(short = 's', long, default_value = "open")]
    state: State,
    #[arg(short = 'l', long = "label", value_delimiter = ',')]
    labels: Vec<String>,
}

impl List {
    pub(super) async fn run(&self, repo: &Repository<'_>, kind: Kind) -> Result<Value> {
        let states = match (kind, self.state) {
            (_, State::All) => {
                if kind == Kind::Pull {
                    json!(["OPEN", "CLOSED", "MERGED"])
                } else {
                    json!(["OPEN", "CLOSED"])
                }
            }
            (_, State::Open) => json!(["OPEN"]),
            (_, State::Closed) => json!(["CLOSED"]),
            (Kind::Pull, State::Merged) => json!(["MERGED"]),
            _ => return Err(Error::Input("An issue cannot be merged")),
        };
        let (collection, ty, fields) = match kind {
            Kind::Issue => ("issues", "IssueState", SUMMARY),
            Kind::Pull => ("pullRequests", "PullRequestState", PULL_FIELDS),
        };
        repo.pages(
            &format!("$states:[{ty}!],$labels:[String!]"),
            &format!("{collection}(states:$states,labels:$labels,first:$first,after:$after)"),
            fields,
            json!({"states":states,"labels":self.labels}),
            self.size.limit,
        )
        .await
    }
}

#[derive(Args)]
pub struct Terms {
    #[command(flatten)]
    size: Limit,
    #[arg(required = true)]
    terms: Vec<String>,
}

#[derive(Subcommand)]
pub enum Search {
    /// Find issues in this repository.
    Issues(Terms),
    /// Find pull requests in this repository.
    Prs(Terms),
}

impl Search {
    pub(super) async fn issue_status(repo: &Repository<'_>) -> Result<Value> {
        let open = |filter: &str| {
            Self::Issues(Terms {
                size: Limit { limit: 30 },
                terms: vec!["is:open".into(), filter.into()],
            })
        };
        let (assigned, authored) =
            tokio::try_join!(open("assignee:@me").run(repo), open("author:@me").run(repo))?;
        Ok(json!({"assigned":assigned,"authored":authored}))
    }

    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Issues(_) => "server.search.issues",
            Self::Prs(_) => "server.search.prs",
        }
    }

    pub(super) async fn run(self, repo: &Repository<'_>) -> Result<Value> {
        let (ty, filter, terms) = match self {
            Self::Issues(t) => ("Issue", "is:issue", t),
            Self::Prs(t) => ("PullRequest", "is:pr", t),
        };
        let words = terms.terms.join(" ");
        if words.split_whitespace().any(|term| {
            matches!(
                term.split_once(':'),
                Some(("repo" | "type", _) | ("is", "issue" | "pr"))
            )
        }) {
            return Err(Error::Input(
                "Select the repository with --repo and the type with the search command",
            ));
        }
        let query = format!(
            "query($first:Int!,$after:String,$query:String!){{ items:search(type:ISSUE,query:$query,first:$first,after:$after) {{ nodes {{ __typename ... on {ty} {{ {SUMMARY} repository {{ nameWithOwner }} }} }} pageInfo {{ hasNextPage endCursor }} }} }}"
        );
        let data = pages(
            &repo.client,
            &query,
            json!({"query":format!("{words} {filter} repo:{}",repo.full)}),
            "/items",
            terms.size.limit,
        )
        .await?;
        for item in data["items"]
            .as_array()
            .ok_or(Error::Invalid("Invalid search result"))?
        {
            if item["__typename"] != ty
                || !field(&item["repository"], "nameWithOwner")?.eq_ignore_ascii_case(&repo.full)
            {
                return Err(Error::Invalid(
                    "Unexpected search result type or repository",
                ));
            }
        }
        Ok(data)
    }
}

#[derive(Deserialize)]
struct Response {
    repository_id: Uuid,
    name: String,
    data: Value,
}

impl Repository<'_> {
    pub(super) async fn guarded_preview(&self, url: &str) -> Result<(Uuid, Value)> {
        let current: Response = self.client.get(url).await?;
        if current.name != self.full || current.repository_id.is_nil() || !current.data.is_object()
        {
            return Err(Error::Invalid("Invalid repository preview"));
        }
        Ok((current.repository_id, current.data))
    }

    pub(super) async fn guarded_post(&self, path: &str, id: Uuid, input: &Value) -> Result<Value> {
        self.before_write().await?;
        let outcome: Result<Response> = self
            .client
            .post(path, &json!({"repository_id":id,"input":input}))
            .await;
        match outcome {
            Ok(reply)
                if reply.repository_id == id
                    && reply.name == self.full
                    && reply.data.is_object() =>
            {
                Ok(reply.data)
            }
            Err(error @ (Error::Access(_) | Error::Rejected(400..=499, _))) => Err(error),
            other => {
                // A lost response can follow a committed change. Never resubmit
                // it with a fresh version or switch to another protocol.
                let source = other
                    .err()
                    .unwrap_or(Error::Invalid("Unconfirmed repository write"));
                Err(Error::Unknown {
                    url: format!("https://{}/{}", self.client.host, self.full),
                    observation: "Check the repository and pending actions in Crab Server.",
                    source: Box::new(source),
                })
            }
        }
    }

    fn variables(&self, mut vars: Value) -> Result<Value> {
        let (owner, name) = self
            .full
            .split_once('/')
            .ok_or(Error::Input("Expected OWNER/NAME"))?;
        vars["owner"] = json!(owner);
        vars["name"] = json!(name);
        Ok(vars)
    }

    pub async fn read(&self, decl: &str, fields: &str, vars: Value) -> Result<Value> {
        let query = format!(
            "query($owner:String!,$name:String! {decl}) {{ repository(owner:$owner,name:$name) {{ {fields} }} }}"
        );
        let mut data = self.client.graphql(&query, self.variables(vars)?).await?;
        if !data["repository"].is_object() {
            return Err(Error::Rejected(404, "Repository unavailable"));
        }
        Ok(data["repository"].take())
    }

    pub async fn pages(
        &self,
        decl: &str,
        collection: &str,
        fields: &str,
        vars: Value,
        limit: u32,
    ) -> Result<Value> {
        let query = format!(
            "query($owner:String!,$name:String!,$first:Int!,$after:String {decl}) {{ repository(owner:$owner,name:$name) {{ items:{collection} {{ nodes {{ {fields} }} pageInfo {{ hasNextPage endCursor }} }} }} }}"
        );
        pages(
            &self.client,
            &query,
            self.variables(vars)?,
            "/repository/items",
            limit,
        )
        .await
    }

    pub async fn before_write(&self) -> Result<()> {
        self.client.verify(self.login).await?;
        if snapshot()?.get(self.client.host).map(|l| l.generation) != Some(self.login.generation) {
            return Err(Error::Access("Server login changed during operation"));
        }
        Ok(())
    }

    pub async fn mutate(&self, operation: &str, input: Value, selection: &str) -> Result<Value> {
        self.before_write().await?;
        let ty = format!(
            "{}{}Input",
            operation[..1].to_ascii_uppercase(),
            &operation[1..]
        );
        let doc = format!(
            "mutation($input:{ty}!) {{ result:{operation}(input:$input) {{ {selection} }} }}"
        );
        let mut data = self.client.graphql(&doc, json!({"input":input})).await?;
        if !data["result"].is_object() {
            return Err(Error::Invalid("Missing mutation result"));
        }
        Ok(data["result"].take())
    }

    pub async fn item(&self, kind: Kind, number: u32) -> Result<Value> {
        let (key, fields) = match kind {
            Kind::Issue => ("issue", SUMMARY),
            Kind::Pull => ("pullRequest", PULL_FIELDS),
        };
        let selection = format!("item:{key}(number:$number) {{ {fields} {DETAILS} }}");
        let mut data = self
            .read("$number:Int!", &selection, json!({"number":number}))
            .await?;
        let item = data["item"].take();
        if item["number"] != number {
            return Err(Error::Rejected(
                404,
                "Requested item unavailable in this repository",
            ));
        }
        field(&item, "id")?;
        Ok(item)
    }

    pub async fn comment(&self, id: &str, body: &str) -> Result<Value> {
        let mut result = self
            .mutate(
                "addComment",
                json!({"subjectId":id,"body":body}),
                "commentEdge { node { id url body } }",
            )
            .await?;
        let comment = result["commentEdge"]["node"].take();
        field(&comment, "id")?;
        Ok(comment)
    }
}
