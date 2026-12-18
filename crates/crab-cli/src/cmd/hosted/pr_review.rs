//! Inline anchors and author-private pending reviews.
use super::{
    Error, Result,
    collaboration::{Repository, field},
    pr::validate_oid,
};
use clap::Args;
use serde_json::{Value, json};
use std::fmt::Write;
use uuid::Uuid;

#[derive(Args)]
pub struct Inline {
    number: u32,
    /// Repository-relative file in the inspected diff.
    #[arg(long)]
    path: String,
    /// One-based ending line.
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..))]
    line: u32,
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..))]
    start_line: Option<u32>,
    #[arg(long,default_value="new",value_parser=["old","new"])]
    side: String,
    #[arg(short = 'b', long)]
    body: String,
    /// Exact head inspected by the reviewer.
    #[arg(long)]
    match_head_commit: String,
    /// Save privately until the pending review is submitted.
    #[arg(long)]
    pending: bool,
    /// Replace a specific comment in your draft.
    #[arg(long, requires_all = ["pending", "version"])]
    replace: Option<Uuid>,
    /// Draft version inspected before replacing a comment.
    #[arg(long, requires = "replace")]
    version: Option<Uuid>,
}

impl Inline {
    pub(super) async fn run(&self, repo: &Repository<'_>) -> Result<Value> {
        let number = self.number;
        let start = self.start_line.unwrap_or(self.line);
        if start > self.line || self.line - start >= 200 || self.body.trim().is_empty() {
            return Err(Error::Input(
                "Provide a comment and a range of 1 to 200 lines",
            ));
        }
        if self.path.len() > 1024
            || self
                .path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(Error::Input("Expected a repository-relative file path"));
        }
        validate_oid(&self.match_head_commit)?;
        let op = if self.pending {
            "pending-review"
        } else {
            "inline"
        };
        let preview = repo.preview("pulls", number, op, None).await?;
        preview.require_head(&self.match_head_commit)?;
        let id = Uuid::now_v7();
        let mut path_hex = String::with_capacity(self.path.len() * 2);
        for byte in self.path.bytes() {
            let _ = write!(path_hex, "{byte:02x}");
        }
        let comment = json!({"request_id":id,"body":self.body,"base_oid":field(&preview.data,"base_oid")?,
            "head_oid":self.match_head_commit,"path_hex":path_hex,"side":self.side,"start_line":start,"end_line":self.line});
        let name = format!("{}:{}", self.path, self.line);
        if self.pending {
            let draft = &preview.data["pending"];
            check_version(draft, self.version)?;
            let input = json!({"request_id":id,"expected":draft["version"],
                "edit":{"action":"save","comment":comment,"replace":self.replace}});
            let saved = preview.submit(repo, input).await?;
            // Replacement preserves the comment ID but advances the draft version.
            let comment_id = self.replace.unwrap_or(id);
            if saved["version"] != json!(id)
                || !comments(&saved)?
                    .iter()
                    .any(|item| item["id"] == json!(comment_id))
            {
                return Err(Error::Invalid("Unconfirmed draft comment"));
            }
            return Ok(
                json!({"number":number,"state":"pending","name":name,"commentId":comment_id,"version":saved["version"]}),
            );
        }
        let saved = preview.submit(repo, comment).await?;
        if saved["head_oid"] != self.match_head_commit
            || saved["path_hex"] != path_hex
            || saved["end_line"] != self.line
        {
            return Err(Error::Invalid("Unconfirmed inline anchor"));
        }
        Ok(json!({"number":number,"state":"posted","name":name,"thread":saved}))
    }
}

#[derive(Args)]
pub struct Pending {
    number: u32,
    /// Publish all comments in the inspected draft as one review.
    #[arg(long,group="edit",value_parser=["approve","comment","request-changes"],requires_all=["version","match_head_commit"])]
    submit: Option<String>,
    #[arg(long, requires = "submit")]
    match_head_commit: Option<String>,
    #[arg(short = 'b', long, requires = "submit")]
    body: Option<String>,
    /// Remove one saved comment by ID.
    #[arg(long, group = "edit", requires = "version")]
    remove: Option<Uuid>,
    /// Discard the private draft.
    #[arg(long, group = "edit", requires = "version")]
    discard: bool,
    /// Exact draft version from pending-review.
    #[arg(long)]
    version: Option<Uuid>,
}

fn comments(draft: &Value) -> Result<&[Value]> {
    draft["comments"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Error::Invalid("Missing pending comments"))
}

fn check_version(draft: &Value, version: Option<Uuid>) -> Result<()> {
    if let Some(expected) = version
        && draft["version"] != json!(expected)
    {
        return Err(Error::Rejected(
            409,
            "Draft changed. Inspect your pending review again.",
        ));
    }
    Ok(())
}

impl Pending {
    pub(super) async fn run(&self, repo: &Repository<'_>) -> Result<Value> {
        let number = self.number;
        let op = if self.submit.is_some() {
            "submit-review"
        } else {
            "pending-review"
        };
        let preview = repo.preview("pulls", number, op, None).await?;
        let draft = &preview.data["pending"];
        check_version(draft, self.version)?;
        let id = Uuid::now_v7();
        if let Some(submit) = &self.submit {
            let expected = self
                .match_head_commit
                .as_deref()
                .ok_or(Error::Input("Provide the reviewed commit"))?;
            validate_oid(expected)?;
            preview.require_head(expected)?;
            let state = match submit.as_str() {
                "approve" => "approved",
                "request-changes" => "changes_requested",
                _ => "commented",
            };
            let input = json!({"request_id":id,"expected":self.version,"body":self.body.as_deref().unwrap_or_default(),
                "state":state,"base_revision":preview.data["base_revision"]});
            let saved = preview.submit(repo, input).await?;
            if !saved["review"].is_u64()
                || saved["threads"].as_array().map(Vec::len) != Some(comments(draft)?.len())
            {
                return Err(Error::Invalid("Unconfirmed review publication"));
            }
            return Ok(
                json!({"number":number,"state":state,"review":saved["review"],"threads":saved["threads"]}),
            );
        }
        let edit = if let Some(comment) = self.remove {
            if !comments(draft)?
                .iter()
                .any(|item| item["id"] == json!(comment))
            {
                return Err(Error::Input("Unknown draft comment"));
            }
            json!({"action":"remove","id":comment})
        } else if self.discard {
            json!({"action":"discard"})
        } else {
            return draft_view(number, draft);
        };
        let result = preview
            .submit(
                repo,
                json!({"request_id":id,"expected":self.version,"edit":edit}),
            )
            .await?;
        draft_view(number, &result)
    }
}

fn draft_view(number: u32, draft: &Value) -> Result<Value> {
    let mut items = comments(draft)?.to_vec();
    for row in &mut items {
        row["name"] = json!(format!(
            "{}:{} ({})",
            field(row, "path")?,
            row["end_line"],
            field(row, "id")?
        ));
    }
    Ok(json!({"number":number,"version":draft["version"],"items":items}))
}
