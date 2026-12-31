use super::{
    Error, Result,
    collaboration::{DETAILS, Kind, List, PULL_FIELDS, Repository, Target, field},
    git,
    pr_workflow::{self, Workflow},
    snapshot,
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::io::Write;

#[derive(Args)]
pub struct Selector {
    /// PR number or same-repository HTTPS URL. Defaults to the current pushed branch.
    pr: Option<String>,
}

#[derive(Subcommand)]
pub enum Pr {
    #[command(flatten)]
    Workflow(Workflow),
    /// Open a pull request between pushed branches.
    Create {
        #[arg(short = 'B', long)]
        base: String,
        /// Pushed branch, or OWNER/REPO:BRANCH for a fork on this server.
        #[arg(short = 'H', long)]
        head: String,
        #[arg(short = 't', long)]
        title: String,
        #[arg(short = 'b', long, default_value = "")]
        body: String,
        #[arg(short = 'd', long)]
        draft: bool,
    },
    /// List pull requests.
    List(List),
    /// Inspect a pull request.
    View(Selector),
    /// Show the open pull request for this branch.
    Status,
    /// Fetch and detach at the verified pull request commit.
    Checkout(Selector),
    /// Write the unified diff to stdout.
    Diff(Selector),
    /// Edit text, change base or change one reviewer request.
    Edit {
        #[command(flatten)]
        selector: Selector,
        #[arg(short = 't', long)]
        title: Option<String>,
        #[arg(short = 'b', long)]
        body: Option<String>,
        #[arg(short='B',long,group="change", conflicts_with_all=["title","body"])]
        base: Option<String>,
        /// Use a current account handle or team:NAME.
        #[arg(long,group="change",conflicts_with_all=["title","body"])]
        add_reviewer: Option<String>,
        /// Cancel by handle, request ID or team:NAME.
        #[arg(long,group="change",conflicts_with_all=["title","body"])]
        remove_reviewer: Option<String>,
    },
    /// Add a discussion comment.
    Comment {
        #[command(flatten)]
        selector: Selector,
        #[arg(short = 'b', long)]
        body: String,
    },
    /// Mark a draft ready for review, or convert to draft with --undo.
    Ready {
        #[command(flatten)]
        selector: Selector,
        #[arg(long)]
        undo: bool,
    },
    /// Submit a review for an exact commit.
    Review {
        #[command(flatten)]
        selector: Selector,
        #[arg(long, short = 'a', group = "event")]
        approve: bool,
        #[arg(long, short = 'r', group = "event")]
        request_changes: bool,
        #[arg(long, short = 'c', group = "event")]
        comment: bool,
        #[arg(long, short = 'b', default_value = "")]
        body: String,
        #[arg(long)]
        match_head_commit: Option<String>,
    },
    /// Close without merging.
    Close(Selector),
    /// Reopen a closed pull request.
    Reopen(Selector),
    /// Inspect checks for the exact head. Missing or incomplete results fail closed.
    Checks {
        #[command(flatten)]
        selector: Selector,
        /// Poll until checks finish or five minutes elapse.
        #[arg(long)]
        watch: bool,
    },
    /// Merge the inspected head, optionally requiring a specific commit.
    Merge {
        #[command(flatten)]
        selector: Selector,
        /// Delete the saved source ref after merge, only if the server confirms it is safe.
        #[arg(short = 'd', long)]
        delete_branch: bool,
        /// Schedule a merge once the server's requirements are satisfied.
        #[arg(long, conflicts_with = "delete_branch")]
        auto: bool,
        /// Use the repository merge queue.
        #[arg(long, requires = "auto")]
        queue: bool,
        /// Wait for requirements before entering the queue.
        #[arg(long, requires = "queue")]
        when_ready: bool,
        /// Cancel the observed auto-merge request.
        #[arg(long,conflicts_with_all=["auto","method","delete_branch","match_head_commit"])]
        disable_auto: bool,
        #[arg(long, group = "method")]
        merge: bool,
        #[arg(long, group = "method")]
        squash: bool,
        #[arg(long, group = "method")]
        rebase: bool,
        #[arg(long)]
        match_head_commit: Option<String>,
    },
}

impl Pr {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Workflow(action) => action.schema(),
            Self::Create { .. } => "server.pr.create",
            Self::List(_) => "server.pr.list",
            Self::View(_) => "server.pr.view",
            Self::Status => "server.pr.status",
            Self::Checkout(_) => "server.pr.checkout",
            Self::Diff(_) => "server.pr.diff",
            Self::Edit { .. } => "server.pr.edit",
            Self::Comment { .. } => "server.pr.comment",
            Self::Ready { .. } => "server.pr.ready",
            Self::Review { .. } => "server.pr.review",
            Self::Close(_) => "server.pr.close",
            Self::Reopen(_) => "server.pr.reopen",
            Self::Checks { .. } => "server.pr.checks",
            Self::Merge { .. } => "server.pr.merge",
        }
    }

    pub(super) async fn run(
        self,
        target: &Target,
        schema: &'static str,
    ) -> crate::core::error::Result<()> {
        let accounts = snapshot()?;
        let repo = target.resolve(&accounts).await?;
        let selector = match &self {
            Self::Workflow(action) => return target.print(schema, action.run(&repo).await?),
            Self::Create {
                base,
                head,
                title,
                body,
                draft,
            } => {
                let result = create(&repo, base, head, title, body, *draft).await?;
                return target.print(schema, result);
            }
            Self::List(list) => return target.print(schema, list.run(&repo, Kind::Pull).await?),
            Self::Status => None,
            Self::View(s)
            | Self::Checkout(s)
            | Self::Diff(s)
            | Self::Close(s)
            | Self::Reopen(s)
            | Self::Checks { selector: s, .. }
            | Self::Edit { selector: s, .. }
            | Self::Comment { selector: s, .. }
            | Self::Ready { selector: s, .. }
            | Self::Review { selector: s, .. }
            | Self::Merge { selector: s, .. } => s.pr.as_deref(),
        };
        let fields = match &self {
            Self::View(_) | Self::Status | Self::Checkout(_) | Self::Merge { .. } => {
                format!("{PULL_FIELDS} {DETAILS} crabMergeRequestId")
            }
            _ => "id number headOid:headRefOid headRefName headRepository { nameWithOwner }"
                .to_owned(),
        };
        let (number, inspected) = if let Some(reference) = selector {
            (parse_number(reference, repo.client.host, &repo.full)?, None)
        } else {
            let (number, inspected) = current(&repo, &fields).await?;
            (number, Some(inspected))
        };
        if matches!(self, Self::Diff(_)) {
            if target.options.json {
                return Err(Error::Input("pr diff emits raw bytes. Omit --json.").into());
            }
            let bytes = repo
                .client
                .diff(&format!("/api/v3/repos/{}/pulls/{number}", repo.full))
                .await?;
            std::io::stdout()
                .lock()
                .write_all(&bytes)
                .map_err(Error::Io)?;
            return Ok(());
        }
        // Keep the head verified against the local branch for the mutation.
        // Looking it up again here could silently select a newer push.
        let pr = match inspected {
            Some(pr) => pr,
            None => repo.item(Kind::Pull, number, &fields).await?,
        };
        target.print(schema, self.execute(&repo, number, pr).await?)
    }

    async fn execute(self, repo: &Repository<'_>, number: u32, pr: Value) -> Result<Value> {
        if matches!(self, Self::View(_) | Self::Status) {
            return Ok(pr);
        }
        let id = field(&pr, "id")?;
        let oid = field(&pr, "headOid")?;
        validate_oid(oid)?;
        let mut input = json!({"pullRequestId":id});
        let operation = match self {
            Self::Checkout(_) => {
                require_checkout(repo).await?;
                let full = field(&pr["headRepository"], "nameWithOwner")?;
                let (_, name) = crab_cli_hosted_target::target(full, Some(repo.client.host))
                    .map_err(Error::Input)?;
                if name != full {
                    return Err(Error::Invalid("Invalid head repository"));
                }
                let url = format!("https://{}/{name}.git", repo.client.host);
                git::checkout(
                    repo.client.host,
                    repo.login.generation,
                    &url,
                    field(&pr, "headRefName")?,
                    oid,
                )
                .await?;
                return Ok(pr);
            }
            Self::Checks { watch, .. } => return checks(repo, number, oid, watch).await,
            Self::Edit {
                base: Some(branch), ..
            } => return pr_workflow::change_base(repo, number, oid, &branch).await,
            Self::Edit {
                add_reviewer: Some(reviewer),
                ..
            } => return pr_workflow::reviewer(repo, number, &reviewer, true).await,
            Self::Edit {
                remove_reviewer: Some(reviewer),
                ..
            } => return pr_workflow::reviewer(repo, number, &reviewer, false).await,
            Self::Edit { title, body, .. } => {
                if title.is_none() && body.is_none() {
                    return Err(Error::Input("Specify --title or --body"));
                }
                if let Some(title) = title {
                    input["title"] = json!(title);
                }
                if let Some(body) = body {
                    input["body"] = json!(body);
                }
                "updatePullRequest"
            }
            Self::Comment { body, .. } => return repo.comment(id, &body).await,
            Self::Ready { undo, .. } => {
                if undo {
                    "convertPullRequestToDraft"
                } else {
                    "markPullRequestReadyForReview"
                }
            }
            Self::Close(_) => "closePullRequest",
            Self::Reopen(_) => "reopenPullRequest",
            Self::Review {
                approve,
                request_changes,
                comment,
                body,
                match_head_commit,
                ..
            } => {
                let event = if approve {
                    "APPROVE"
                } else if request_changes {
                    "REQUEST_CHANGES"
                } else if comment {
                    "COMMENT"
                } else {
                    return Err(Error::Input(
                        "Choose --approve, --comment or --request-changes",
                    ));
                };
                if !approve && body.trim().is_empty() {
                    return Err(Error::Input("Provide a review body"));
                }
                let reviewed = if let Some(oid) = match_head_commit {
                    oid
                } else {
                    require_checkout(repo).await?;
                    git::local(&["rev-parse", "--verify", "HEAD^{commit}"]).await?
                };
                require_head(oid, &reviewed)?;
                let mut response = repo
                    .mutate(
                        "addPullRequestReview",
                        json!({"pullRequestId":id,"commitOID":reviewed,"event":event,"body":body}),
                        "pullRequestReview { id state url author { login } commit { oid } }",
                    )
                    .await?;
                let review = response["pullRequestReview"].take();
                field(&review, "id")?;
                if review["commit"]["oid"] != oid {
                    return Err(Error::Invalid(
                        "Cannot verify the reviewed commit. Inspect the PR before retrying.",
                    ));
                }
                return Ok(review);
            }
            Self::Merge {
                match_head_commit,
                delete_branch,
                auto,
                disable_auto,
                queue,
                when_ready,
                squash,
                rebase,
                ..
            } => {
                if let Some(expected) = match_head_commit {
                    require_head(oid, &expected)?;
                }
                if disable_auto {
                    return pr_workflow::cancel(repo, number).await;
                }
                if auto {
                    let method = if squash {
                        "squash"
                    } else if rebase {
                        "rebase"
                    } else {
                        "merge_commit"
                    };
                    return pr_workflow::schedule(repo, number, oid, method, queue, when_ready)
                        .await;
                }
                let method = if squash {
                    "SQUASH"
                } else if rebase {
                    "REBASE"
                } else {
                    "MERGE"
                };
                return merge(repo, &pr, number, method, delete_branch).await;
            }
            _ => return Ok(pr),
        };
        let result = change(repo, operation, input.clone()).await?;
        if result["id"] != id {
            return Err(Error::Invalid(
                "Unexpected pull request in mutation response",
            ));
        }
        for key in ["title", "body"] {
            if let Some(expected) = input.get(key)
                && result[key] != *expected
            {
                return Err(Error::Invalid(
                    "Incomplete pull request edit. Inspect the current title and body before retrying.",
                ));
            }
        }
        Ok(result)
    }
}

async fn create(
    repo: &Repository<'_>,
    base: &str,
    head: &str,
    title: &str,
    body: &str,
    draft: bool,
) -> Result<Value> {
    let data = repo.read("", "id", json!({})).await?;
    let mut input = json!({
        "repositoryId": field(&data, "id")?,
        "baseRefName": base, "headRefName": head,
        "title": title, "body": body, "draft": draft,
    });
    if let Some((source, branch)) = head.split_once(':') {
        let (owner, name) = source
            .split_once('/')
            .ok_or(Error::Input("For a fork specify OWNER/REPO:BRANCH"))?;
        if !crab_cli_hosted_target::component(owner)
            || !crab_cli_hosted_target::component(name)
            || branch.contains(':')
        {
            return Err(Error::Input("Invalid fork or branch"));
        }
        let fork = repo
            .client
            .graphql(
                "query($o:String!,$n:String!){repository(owner:$o,name:$n){id}}",
                json!({"o":owner,"n":name}),
            )
            .await?;
        input["headRepositoryId"] = json!(field(&fork["repository"], "id")?);
        input["headRefName"] = json!(branch);
    }
    change(repo, "createPullRequest", input).await
}

async fn change(repo: &Repository<'_>, operation: &str, input: Value) -> Result<Value> {
    let mut result = repo
        .mutate(
            operation,
            input,
            &format!("pullRequest {{ {PULL_FIELDS} body }}"),
        )
        .await?;
    let pr = result["pullRequest"].take();
    field(&pr, "id")?;
    Ok(pr)
}

fn parse_number(reference: &str, host: &str, full: &str) -> Result<u32> {
    let prefix = format!("https://{host}/{full}/pull/");
    reference
        .strip_prefix(&prefix)
        .unwrap_or(reference)
        .parse::<u32>()
        .ok()
        .filter(|&n| n > 0 && i32::try_from(n).is_ok())
        .ok_or(Error::Input(
            "Expected a PR number or URL for this repository",
        ))
}

pub(super) fn validate_oid(oid: &str) -> Result<()> {
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid("Expected a full Git commit ID"));
    }
    Ok(())
}

pub(super) fn require_head(head: &str, expected: &str) -> Result<()> {
    if expected != head {
        return Err(Error::Input(
            "The reviewed commit differs from the current head. Inspect the new head before continuing.",
        ));
    }
    Ok(())
}

async fn require_checkout(repo: &Repository<'_>) -> Result<()> {
    let matches = git::remotes()
        .await?
        .iter()
        .filter_map(|url| crab_cli_hosted_target::remote(url))
        .any(|(host, full)| host == repo.client.host && full.eq_ignore_ascii_case(&repo.full));
    if !matches {
        return Err(Error::Input(
            "Run in a checkout of the selected pull request repository",
        ));
    }
    Ok(())
}

async fn current(repo: &Repository<'_>, fields: &str) -> Result<(u32, Value)> {
    require_checkout(repo).await?;
    let branch = git::local(&["symbolic-ref", "--short", "HEAD"]).await?;
    // Two matching heads already prove ambiguity. Use the selected row for
    // the operation so another push cannot replace the inspected head.
    let mut data = repo
        .pages(
            "$branch:String!",
            "pullRequests(states:[OPEN],headRefName:$branch,first:$first,after:$after)",
            fields,
            json!({"branch":branch}),
            2,
        )
        .await?;
    let (number, remote) = unique_head(&mut data, &repo.full, &branch)?;
    let local = git::local(&["rev-parse", "HEAD"]).await?;
    require_head(field(&remote, "headOid")?, &local)?;
    Ok((number, remote))
}

fn unique_head(data: &mut Value, full: &str, branch: &str) -> Result<(u32, Value)> {
    let complete = data["hasMore"] == false;
    let items = data["items"]
        .as_array_mut()
        .ok_or(Error::Invalid("Invalid pull request collection"))?;
    if !complete || items.len() != 1 {
        return Err(Error::Input(
            "No unique open pull request. Specify its number.",
        ));
    }
    let item = items[0].take();
    if item["headRepository"]["nameWithOwner"] != full || item["headRefName"] != branch {
        return Err(Error::Input("Specify the pull request number for a fork"));
    }
    let number = item["number"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or(Error::Invalid("Invalid pull request number"))?;
    field(&item, "id")?;
    Ok((number, item))
}

fn matches_merge(row: &Value, pr: &Value, request: &str) -> bool {
    row["crabMergeRequestId"] == request
        && row["number"] == pr["number"]
        && row["id"] == pr["id"]
        && row["headOid"] == pr["headOid"]
}

async fn publish_merge(
    repo: &Repository<'_>,
    pr: &Value,
    number: u32,
    method: &str,
) -> Result<Value> {
    let request = uuid::Uuid::now_v7().to_string();
    let input = json!({
        "pullRequestId":field(pr,"id")?, "expectedHeadOid":field(pr,"headOid")?,
        "mergeMethod":method, "crabRequestId":request,
    });
    let fields = format!("{PULL_FIELDS} body crabMergeRequestId");
    let source = match repo
        .mutate(
            "mergePullRequest",
            input,
            &format!("pullRequest {{ {fields} }}"),
        )
        .await
    {
        Ok(mut result) if matches_merge(&result["pullRequest"], pr, &request) => {
            return Ok(result["pullRequest"].take());
        }
        Ok(_) => Error::Invalid("Unexpected merge result"),
        Err(
            error @ (Error::Transport(_)
            | Error::Rejected(200 | 500..=599, _)
            | Error::Decode(_)
            | Error::Invalid(_)),
        ) => error,
        Err(error) => return Err(error),
    };

    // Publication can outlive the HTTP request. Observe only this writer's
    // exact merge. Never replay the mutation or clean up a concurrent merge.
    let observe = async {
        for delay in [0, 1, 2, 4, 8, 8] {
            if delay > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
            }
            let row = repo.item(Kind::Pull, number, &fields).await.ok()?;
            if !matches_merge(&row, pr, &request) {
                break;
            }
            if row["merged"] == true {
                return Some(row);
            }
            if row["state"] != "OPEN" {
                break;
            }
        }
        None
    };
    if let Ok(Some(row)) = tokio::time::timeout(std::time::Duration::from_secs(30), observe).await {
        return Ok(row);
    }
    Err(Error::Unknown {
        url: format!(
            "https://{}/{}/pull/{number}?request_id={request}",
            repo.client.host, repo.full
        ),
        observation: "Merge unconfirmed. Check crabMergeRequestId with pr view --json.",
        source: Box::new(source),
    })
}

async fn merge(
    repo: &Repository<'_>,
    pr: &Value,
    number: u32,
    method: &str,
    delete: bool,
) -> Result<Value> {
    let oid = field(pr, "headOid")?;
    let path = format!("/api/v3/repos/{}/pulls/{number}/head-branch", repo.full);
    // Check extension support before the irreversible step. Re-read the
    // versioned preview after merge, since an open PR cannot be deleted.
    let source = if delete {
        if pr["headRepository"]["nameWithOwner"] != repo.full {
            return Err(Error::Input(
                "Automatic cleanup requires a same-repository pull request",
            ));
        }
        let preview: Value = repo.client.get(&path).await?;
        Some(field(&preview, "repository_id")?.to_owned())
    } else {
        None
    };
    let mut result = if pr["merged"] == true && delete {
        // A retry following a partial result must never submit another merge.
        pr.clone()
    } else {
        publish_merge(repo, pr, number, method).await?
    };
    if result["id"] != pr["id"] || result["merged"] != true || result["state"] != "MERGED" {
        return Err(Error::Invalid(
            "Merge publication unconfirmed. Inspect the pull request before retrying.",
        ));
    }
    let merged = field(&result["mergeCommit"], "oid")?.to_owned();
    validate_oid(&merged)?;
    result["mergeOid"] = json!(merged);
    if let Some(source) = source {
        cleanup(repo, &path, &source, oid)
            .await
            .map_err(|source| Error::Merged {
                oid: merged,
                source: Box::new(source),
            })?;
        result["branchDeleted"] = json!(true);
    }
    Ok(result)
}

async fn cleanup(repo: &Repository<'_>, path: &str, source: &str, oid: &str) -> Result<()> {
    let preview: Value = repo.client.get(path).await?;
    let branch = &preview["branch"];
    if preview["repository_id"] != source
        || branch["repository_id"] != source
        || branch["head_oid"] != oid
    {
        return Err(Error::Input("Branch moved or cleanup is unavailable"));
    }
    if branch["action"] == "restore" {
        return Ok(());
    }
    if branch["action"] != "delete"
        || !branch["retarget"].is_null()
        || preview["cleanup_pending"] == true
    {
        return Err(Error::Input(
            "Inspect branch cleanup and stacked pull requests on Crab Server",
        ));
    }
    let version = branch["version"]
        .as_u64()
        .ok_or(Error::Invalid("Missing branch version"))?;
    repo.before_write().await?;
    let body = json!({
        "request_id": uuid::Uuid::now_v7(), "repository_id": source,
        "head_oid": oid, "version": version,
    });
    let result: Value = repo.client.post(path, &body).await?;
    if result["commit"] != oid {
        return Err(Error::Invalid("Branch deletion unconfirmed"));
    }
    Ok(())
}

async fn checks(repo: &Repository<'_>, number: u32, oid: &str, watch: bool) -> Result<Value> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        let result = tokio::time::timeout_at(deadline, check_pages(repo, number, oid))
            .await
            .map_err(|_| Error::Invalid("Check watch timed out"))??;
        match result["state"].as_str() {
            Some("SUCCESS") => return Ok(result),
            Some("PENDING" | "EXPECTED") if watch => {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
            Some("PENDING" | "EXPECTED") => return Err(Error::Rejected(409, "Checks are pending")),
            _ => return Err(Error::Rejected(409, "Checks failed")),
        }
    }
}

async fn check_pages(repo: &Repository<'_>, number: u32, oid: &str) -> Result<Value> {
    let mut items = Vec::new();
    let mut cursor = Value::Null;
    let mut seen = std::collections::BTreeSet::new();
    let mut initial = None;
    loop {
        let selection = "
            pullRequest(number:$number){ headRef { target { ... on Commit {
                oid statusCheckRollup { crabComplete state contexts(first:100,after:$after) {
                    totalCount pageInfo { hasNextPage endCursor }
                    nodes { ... on StatusContext { context state } ... on CheckRun { name status conclusion } }
                } }
            } } } }";
        let vars = json!({"number": number, "after": cursor});
        let data = match repo
            .read("$number:Int!,$after:String", selection, vars)
            .await
        {
            Err(Error::Rejected(200, _)) => {
                return Err(Error::Invalid(
                    "Cannot verify all checks. Check access and server support for complete check rollups.",
                ));
            }
            response => response?,
        };
        let commit = &data["pullRequest"]["headRef"]["target"];
        if commit["oid"] != oid {
            return Err(Error::Invalid(
                "Pull request head unavailable or changed during check lookup",
            ));
        }
        let rollup = &commit["statusCheckRollup"];
        if rollup.is_null() {
            return Err(Error::Rejected(
                404,
                "No checks reported for the head commit",
            ));
        }
        let contexts = &rollup["contexts"];
        let total = contexts["totalCount"]
            .as_u64()
            .ok_or(Error::Invalid("Missing check count"))?;
        let state = field(rollup, "state")?;
        // A matching totalCount alone cannot distinguish a truncated native
        // scan on an older peer from a complete rollup.
        if rollup["crabComplete"] != true
            || total == 0
            || total > 10000
            || *initial.get_or_insert((state.to_owned(), total)) != (state.to_owned(), total)
        {
            return Err(Error::Invalid(
                "Check coverage incomplete or changed. Inspect the commit on Crab Server.",
            ));
        }
        let nodes = contexts["nodes"]
            .as_array()
            .ok_or(Error::Invalid("Invalid check page"))?;
        if nodes.is_empty() || nodes.iter().any(|v| !v.is_object()) {
            return Err(Error::Invalid("Missing checks"));
        }
        items.extend(nodes.iter().cloned());
        if contexts["pageInfo"]["hasNextPage"] == false {
            if items.len() as u64 != total {
                return Err(Error::Invalid("Incomplete check listing"));
            }
            return Ok(json!({"headOid":oid,"state":state,"items":items,"hasMore":false}));
        }
        let next = field(&contexts["pageInfo"], "endCursor")?;
        if !seen.insert(next.to_owned()) || items.len() as u64 >= total {
            return Err(Error::Invalid("Invalid check cursor"));
        }
        cursor = json!(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_confirmation_binds_the_request_to_the_reviewed_pull_and_head() {
        let pr = json!({"number":1,"id":"pull","headOid":"reviewed"});
        let mut result = pr.clone();
        result["crabMergeRequestId"] = json!("receipt");
        assert!(matches_merge(&result, &pr, "receipt"));
        for key in ["id", "number", "headOid", "crabMergeRequestId"] {
            let mut changed = result.clone();
            changed[key] = Value::Null;
            assert!(!matches_merge(&changed, &pr, "receipt"), "{key}");
        }
    }

    #[test]
    fn branch_selection_rejects_incomplete_duplicate_and_fork_heads() {
        let row = json!({"number":1,"id":"p1","headRepository":{"nameWithOwner":"a/b"},"headRefName":"next"});
        let page = json!({"items":[row],"hasMore":false});
        assert_eq!(unique_head(&mut page.clone(), "a/b", "next").unwrap().0, 1);
        assert!(unique_head(&mut page.clone(), "a/fork", "next").is_err());
        assert!(unique_head(&mut page.clone(), "a/b", "other").is_err());
        assert!(unique_head(&mut json!({"items":[row],"hasMore":true}), "a/b", "next").is_err());
        assert!(
            unique_head(
                &mut json!({"items":[row,row],"hasMore":false}),
                "a/b",
                "next"
            )
            .is_err()
        );
    }

    #[test]
    fn explicit_pull_request_cannot_change_the_repository_or_host() {
        for (value, valid) in [
            ("1", true),
            ("https://example.test/group/demo/pull/12", true),
            ("https://example.test/group/other/pull/12", false),
            ("https://other.test/group/demo/pull/12", false),
            ("0", false),
            ("1?token=value", false),
        ] {
            assert_eq!(
                parse_number(value, "example.test", "group/demo").is_ok(),
                valid,
                "{value}"
            );
        }
    }

    #[test]
    fn local_and_requested_review_commits_must_match_exactly() {
        let head = "a".repeat(40);
        assert!(validate_oid(&head).is_ok());
        assert!(require_head(&head, &head).is_ok());
        assert!(require_head(&head, &head[..7]).is_err());
        assert!(require_head(&head, &"b".repeat(40)).is_err());
        assert!(validate_oid(&"-".repeat(40)).is_err());
    }
}
