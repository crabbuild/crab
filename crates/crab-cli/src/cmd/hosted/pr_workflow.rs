//! Server-owned pull request operations with independent concurrency checks.
use super::{
    Error, Result,
    collaboration::{Repository, field},
    discussion::{LockOptions, Preview, set_lock},
    pr::validate_oid,
    pr_review::{Inline, Pending},
};
use clap::Subcommand;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Subcommand)]
pub enum Workflow {
    /// Restrict replies to maintainers.
    Lock {
        number: u32,
        #[command(flatten)]
        options: LockOptions,
    },
    /// Allow replies again.
    Unlock { number: u32 },
    /// Merge the base into the PR branch, or rebase it.
    UpdateBranch {
        number: u32,
        #[arg(long)]
        rebase: bool,
        /// Run in the head fork, using a pull number from its upstream.
        #[arg(long)]
        upstream: bool,
        #[arg(long)]
        match_head_commit: Option<String>,
        #[arg(long)]
        preview: bool,
    },
    /// List reviewer requests, decisions and eligible members.
    Reviewers { number: u32 },
    /// Post a comment on a specific line of the inspected diff.
    Inline(Inline),
    /// Inspect, edit or publish your private batch of review comments.
    PendingReview(Pending),
    /// Inspect the current auto-merge or merge queue request.
    AutoMerge { number: u32 },
}

impl Workflow {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::Lock { .. } => "server.pr.lock",
            Self::Unlock { .. } => "server.pr.unlock",
            Self::UpdateBranch { .. } => "server.pr.update-branch",
            Self::Reviewers { .. } => "server.pr.reviewers",
            Self::Inline(_) => "server.pr.inline",
            Self::PendingReview(_) => "server.pr.pending-review",
            Self::AutoMerge { .. } => "server.pr.auto-merge",
        }
    }

    pub(super) async fn run(&self, repo: &Repository<'_>) -> Result<Value> {
        match self {
            Self::Lock { number, options } => set_lock(repo, "pulls", *number, Some(options)).await,
            Self::Unlock { number } => set_lock(repo, "pulls", *number, None).await,
            Self::UpdateBranch {
                number,
                upstream,
                rebase,
                match_head_commit,
                preview,
            } => {
                let kind = if *upstream { "upstream-pulls" } else { "pulls" };
                let current = repo.preview(kind, *number, "update-branch", None).await?;
                let mut input = current.data["update"].clone();
                if input.is_null() {
                    return Err(Error::Input(
                        "No branch update available. Inspect the PR and branch tips.",
                    ));
                }
                let head = field(&input, "head_oid")?;
                if let Some(expected) = match_head_commit {
                    super::pr::require_head(head, expected)?;
                }
                if *preview {
                    return Ok(
                        json!({"number":number,"state":"behind","headOid":head,"baseOid":input["base_oid"],"rebaseBlocked":current.data["rebase_blocked"]}),
                    );
                }
                if *rebase && current.data["rebase_blocked"] != false {
                    return Err(Error::Access("Branch policy blocks rebasing"));
                }
                input["method"] = json!(if *rebase { "rebase" } else { "merge_commit" });
                let result = current.submit(repo, input).await?;
                let commit = field(&result, "commit")?;
                validate_oid(commit)?;
                Ok(json!({"number":number,"headOid":commit,"state":"updated"}))
            }
            Self::Inline(args) => args.run(repo).await,
            Self::PendingReview(args) => args.run(repo).await,
            Self::Reviewers { number } => {
                let view = reviewers(repo, *number).await?;
                let mut items = Vec::new();
                for row in rows(&view.data, "items")? {
                    let reviewer = &row["reviewer"];
                    let login = reviewer["profile"]["handle"]
                        .as_str()
                        .or_else(|| reviewer["name"].as_str());
                    let state = row["request"]["state"]["kind"]
                        .as_str()
                        .or_else(|| row["review"]["state"].as_str());
                    items.push(json!({"name":login,"state":state,"requestId":row["request"]["id"],"review":row["review"],"decision":row["decision"]}));
                }
                for team in rows(&view.data, "teams")? {
                    if !team["state"].is_null() {
                        items.push(json!({"name":team["name"],"state":team["state"]["kind"],"teamId":team["id"]}));
                    }
                }
                Ok(
                    json!({"items":items,"version":view.version()?,"candidates":view.data["candidates"],"teams":view.data["teams"]}),
                )
            }
            Self::AutoMerge { number } => {
                let view = repo.preview("pulls", *number, "auto-merge", None).await?;
                auto_status(*number, &view.data["auto_merge"])
            }
        }
    }
}

pub(super) async fn change_base(
    repo: &Repository<'_>,
    number: u32,
    oid: &str,
    branch: &str,
) -> Result<Value> {
    let preview = repo
        .preview("pulls", number, "base", Some(("branch", branch)))
        .await?;
    preview.require_head(oid)?;
    let base = &preview.data["base"];
    let reference = format!("refs/heads/{branch}");
    if base["name"] != reference {
        return Err(Error::Invalid("Unexpected target branch"));
    }
    let target = field(base, "oid")?;
    validate_oid(target)?;
    let result = preview
        .submit(
            repo,
            json!({"request_id":Uuid::now_v7(),"version":preview.version()?,
        "base_ref":reference,"base_oid":target,"head_oid":oid}),
        )
        .await?;
    if result["saved"] != true {
        return Err(Error::Invalid("Unconfirmed base change"));
    }
    Ok(json!({"number":number,"name":branch,"state":"retargeted","baseOid":target,"headOid":oid}))
}

fn rows<'a>(data: &'a Value, key: &str) -> Result<&'a [Value]> {
    data[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Error::Invalid("Incomplete reviewer page"))
}

async fn reviewers(repo: &Repository<'_>, number: u32) -> Result<Preview> {
    let mut preview = repo.preview("pulls", number, "reviewers", None).await?;
    // A request ID identifies the original reviewer even after membership
    // changes. Never cancel by matching a recorded display name.
    while let Some(after) = preview.data["next"].as_str() {
        let page = repo
            .preview("pulls", number, "reviewers", Some(("after", after)))
            .await?;
        if page.id != preview.id
            || page.version()? != preview.version()?
            || page.data["next"].as_str().is_some_and(|next| next <= after)
        {
            return Err(Error::Rejected(
                409,
                "Reviewer list changed. Refresh before continuing.",
            ));
        }
        let items = preview.data["items"]
            .as_array_mut()
            .ok_or(Error::Invalid("Missing reviewers"))?;
        items.extend_from_slice(rows(&page.data, "items")?);
        preview.data["next"] = page.data["next"].clone();
    }
    Ok(preview)
}

pub(super) async fn reviewer(
    repo: &Repository<'_>,
    number: u32,
    name: &str,
    add: bool,
) -> Result<Value> {
    let preview = reviewers(repo, number).await?;
    let data = &preview.data;
    let change = if let Some(team) = name.strip_prefix("team:") {
        let mut choices = rows(data, "teams")?
            .iter()
            .filter(|r| r["name"] == team || r["id"] == team);
        let selected = choices.next().ok_or(Error::Input("Unknown team"))?;
        if choices.next().is_some() {
            return Err(Error::Input("Ambiguous team. Specify its UUID."));
        }
        json!({"kind":if add {"request_team"}else{"cancel_team"},"team_id":field(selected,"id")?})
    } else if add {
        let candidate = rows(data, "candidates")?
            .iter()
            .find(|r| r["profile"]["handle"] == name || r["id"] == name)
            .ok_or(Error::Input(
                "Select a current reviewer by account handle or actor ID",
            ))?;
        json!({"kind":"request","actor_id":field(candidate,"id")?})
    } else {
        let entry = rows(data, "items")?
            .iter()
            .find(|r| {
                (r["reviewer"]["profile"]["handle"] == name || r["request"]["id"] == name)
                    && r["request"]["state"]["kind"] == "requested"
            })
            .ok_or(Error::Input("No active request for this reviewer"))?;
        json!({"kind":"cancel","id":field(&entry["request"],"id")?})
    };
    let result = preview
        .submit(repo, json!({"version":preview.version()?,"change":change}))
        .await?;
    let state = if add { "requested" } else { "cancelled" };
    if result["state"]["kind"] != state && result.get("team").is_none() {
        return Err(Error::Invalid("Unconfirmed reviewer change"));
    }
    Ok(json!({"number":number,"state":state,"name":name,"request":result}))
}

fn auto_status(number: u32, data: &Value) -> Result<Value> {
    let request = &data["request"];
    let state = if request.is_null() {
        "inactive"
    } else if let Some(stop) = request["stopped"].as_str() {
        stop
    } else if request["testing"] == true {
        "testing"
    } else if request["waiting_for_queue"] == true {
        "waiting"
    } else if request["queue"] == true {
        "queued"
    } else {
        "scheduled"
    };
    if !data["can_disable"].is_boolean() {
        return Err(Error::Invalid("Missing auto-merge status"));
    }
    Ok(
        json!({"number":number,"state":state,"headOid":request["head_oid"],"request":request,
        "canEnable":data["can_enable"],"canDisable":data["can_disable"],"canEnqueue":data["can_enqueue"]}),
    )
}

pub(super) async fn cancel(repo: &Repository<'_>, number: u32) -> Result<Value> {
    let preview = repo
        .preview("pulls", number, "disable-auto-merge", None)
        .await?;
    if preview.data["can_disable"] != true {
        return Err(Error::Input("No cancellable auto-merge request"));
    }
    let request = field(&preview.data["request"], "request_id")?;
    // The merge worker holds the same lease during reconciliation. Disarm
    // is idempotent for this UUID only. Never reselect a replacement job.
    let mut backoff = [500, 1000, 2000, 4000].into_iter();
    let data = loop {
        match preview.submit(repo, json!({"request_id":request})).await {
            Err(Error::Rejected(429, _)) => {
                let Some(delay) = backoff.next() else {
                    return Err(Error::Rejected(
                        429,
                        "Merge is busy. Inspect crab pr auto-merge before retrying.",
                    ));
                };
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
            result => break result?,
        }
    };
    if data["request"]["request_id"] != request || data["request"]["stopped"] != "canceled" {
        return Err(Error::Invalid("Unconfirmed cancellation"));
    }
    auto_status(number, &data)
}

pub(super) async fn schedule(
    repo: &Repository<'_>,
    number: u32,
    head: &str,
    method: &str,
    queue: bool,
    when_ready: bool,
) -> Result<Value> {
    let preview = repo.preview("pulls", number, "auto-merge", None).await?;
    preview.require_head(head)?;
    let settings = &preview.data["auto_merge"];
    let request = Uuid::now_v7();
    if queue && settings["queue_method"] != method {
        return Err(Error::Input(
            "Choose the merge method configured for this queue",
        ));
    }
    let input = json!({
        "version":preview.version()?, "base_oid":field(&preview.data,"base_oid")?,
        "head_oid":head, "request_id":request, "method":method, "queue":queue, "when_ready":when_ready
    });
    let data = preview.submit(repo, input).await?;
    if data["request"]["request_id"] != json!(request) {
        return Err(Error::Invalid("Unconfirmed auto-merge request"));
    }
    auto_status(number, &data)
}
