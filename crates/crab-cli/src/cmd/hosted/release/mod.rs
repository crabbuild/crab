//! Hosted Git releases. Resolve selectors before binding writes to immutable numbers.
mod assets;

use std::path::PathBuf;

use clap::{Args, Subcommand};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Error, Result,
    collaboration::{Repository, Target, field, safe},
    discovery::url,
    pr::validate_oid,
    snapshot,
};

#[derive(Args)]
pub struct Selector {
    /// Short Git tag, or a release number with --number.
    tag: String,
    /// Interpret the argument as a release number, including when a numeric tag exists.
    #[arg(long)]
    number: bool,
}

#[derive(Args)]
pub struct Change {
    #[command(flatten)]
    selector: Selector,
    /// Version from release view. Reuse the original version for upload retries.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    version: u64,
}

#[derive(Args)]
#[group(required = true, multiple = true)]
pub struct Edits {
    #[arg(short, long)]
    title: Option<String>,
    #[arg(short, long)]
    notes: Option<String>,
    /// Publish a draft and create or verify its tag.
    #[arg(long)]
    publish: bool,
    #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
    prerelease: Option<bool>,
}

#[derive(Subcommand)]
pub enum Release {
    /// List one page of visible releases, newest first.
    List {
        #[arg(short='L',long,default_value_t=20,value_parser=clap::value_parser!(u8).range(1..=50))]
        limit: u8,
        /// Continue from the previous page's next number.
        #[arg(long,value_parser=clap::value_parser!(u64).range(1..))]
        cursor: Option<u64>,
        #[arg(long)]
        query: Option<String>,
    },
    /// Show a release, its version and attached assets.
    View(Selector),
    /// Create a release at a branch, tag or full commit ID. Defaults to the default branch.
    Create {
        tag: String,
        #[arg(long)]
        target: Option<String>,
        #[arg(short, long)]
        title: Option<String>,
        #[arg(short, long, default_value = "")]
        notes: String,
        #[arg(short, long)]
        draft: bool,
        #[arg(short, long)]
        prerelease: bool,
        #[arg(long)]
        request_id: Option<Uuid>,
    },
    /// Edit metadata or publish a draft.
    Edit {
        #[command(flatten)]
        change: Change,
        #[command(flatten)]
        edits: Edits,
    },
    /// Delete the release record. Keep the Git tag.
    Delete {
        #[command(flatten)]
        change: Change,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Upload a file. Reuse --request-id only for the same bytes and metadata.
    Upload {
        #[command(flatten)]
        change: Change,
        file: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "application/octet-stream")]
        content_type: String,
        #[arg(long)]
        request_id: Option<Uuid>,
    },
    /// Download one exact asset name to an existing directory without overwriting.
    Download {
        #[command(flatten)]
        selector: Selector,
        name: String,
        #[arg(short = 'D', long, default_value = ".")]
        dir: PathBuf,
        /// Also require this lowercase SHA-256 checksum.
        #[arg(long)]
        sha256: Option<String>,
    },
    /// Remove an attachment by exact name or cancel a pending upload by request ID.
    DeleteAsset {
        #[command(flatten)]
        change: Change,
        #[arg(required_unless_present = "pending", conflicts_with = "pending")]
        name: Option<String>,
        #[arg(long)]
        pending: Option<Uuid>,
        #[arg(long, required = true)]
        yes: bool,
    },
}

impl Release {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::List { .. } => "server.release.list",
            Self::View(_) => "server.release.view",
            Self::Create { .. } => "server.release.create",
            Self::Edit { .. } => "server.release.edit",
            Self::Delete { .. } => "server.release.delete",
            Self::Upload { .. } => "server.release.upload",
            Self::Download { .. } => "server.release.download",
            Self::DeleteAsset { .. } => "server.release.delete-asset",
        }
    }

    pub(super) async fn run(
        self,
        target: &Target,
        schema: &'static str,
    ) -> crate::core::error::Result<()> {
        let accounts = snapshot()?;
        let repo = target.resolve(&accounts).await?;
        let root = format!("/api/v3/crab/repos/{}/releases", repo.full);
        let data = self.execute(&repo, &root).await?;
        target.options.print(schema, &data, || render(&data))
    }

    async fn execute(self, repo: &Repository<'_>, root: &str) -> Result<Value> {
        let selector = match &self {
            Self::List {
                limit,
                cursor,
                query,
            } => {
                let size = limit.to_string();
                let mut params = vec![("limit", size.as_str())];
                let before = cursor.map(|n| n.to_string());
                if let Some(n) = &before {
                    params.push(("before", n));
                }
                if let Some(q) = query {
                    params.push(("query", q));
                }
                let page: Value = repo.client.get(&url(root, &params)).await?;
                if !page["items"].is_array() {
                    return Err(Error::Invalid("Missing releases"));
                }
                return Ok(page);
            }
            Self::Create {
                tag,
                target,
                title,
                notes,
                draft,
                prerelease,
                request_id,
            } => {
                let mut path = format!("{root}/target");
                if let Some(rev) = target {
                    path = url(&path, &[("rev", rev)]);
                }
                let preview: Value = repo.client.get(&path).await?;
                let commit = field(&preview, "commit")?;
                validate_oid(commit)?;
                if let Some(rev) = target
                    && rev.len() == 40
                    && rev.bytes().all(|b| b.is_ascii_hexdigit())
                    && !commit.eq_ignore_ascii_case(rev)
                {
                    return Err(Error::Invalid("Unexpected release target"));
                }
                let id = request_id.unwrap_or_else(Uuid::now_v7);
                let body = json!({
                    "request_id": id, "tag_name": tag, "target_oid": commit,
                    "title": title.as_ref().unwrap_or(tag), "body": notes,
                    "draft": draft, "prerelease": prerelease,
                });
                let path = format!("{root}?repository_id={}", uuid(&preview, "repository_id")?);
                repo.before_write().await?;
                let result = repo
                    .client
                    .change(Method::POST, &path, &body, StatusCode::CREATED)
                    .await;
                let reply = receipt(repo, result, Some(id))?;
                if reply["tag_name"] != *tag || reply["target_oid"] != commit {
                    return Err(Error::Invalid("Check the created release and target"));
                }
                return Ok(reply);
            }
            Self::View(s) | Self::Download { selector: s, .. } => s,
            Self::Edit { change, .. }
            | Self::Delete { change, .. }
            | Self::Upload { change, .. }
            | Self::DeleteAsset { change, .. } => &change.selector,
        };
        let path = if selector.number {
            let n = selector
                .tag
                .parse::<std::num::NonZeroU64>()
                .map_err(|_| Error::Input("Expected a positive release number"))?;
            format!("{root}/{n}")
        } else {
            url(root, &[("tag", &selector.tag)])
        };
        let detail: Value = repo.client.get(&path).await?;
        let number = detail["number"]
            .as_u64()
            .ok_or(Error::Invalid("Missing release number"))?;
        if (selector.number && number.to_string() != selector.tag)
            || (!selector.number && detail["tag_name"] != selector.tag)
        {
            return Err(Error::Invalid("Unexpected release"));
        }
        let guard = uuid(&detail, "repository_id")?;
        let base = format!("{root}/{number}");
        let path = format!("{base}?repository_id={guard}");
        let assets = format!("{base}/assets");
        match self {
            Self::View(_) => Ok(detail),
            Self::Edit { change, edits } => {
                let mut body = json!({
                    "version": change.version, "title": detail["title"], "body": detail["body"],
                    "draft": detail["draft"], "prerelease": detail["prerelease"],
                });
                if let Some(title) = edits.title {
                    body["title"] = json!(title);
                }
                if let Some(notes) = edits.notes {
                    body["body"] = json!(notes);
                }
                if let Some(flag) = edits.prerelease {
                    body["prerelease"] = json!(flag);
                }
                if edits.publish {
                    body["draft"] = json!(false);
                }
                write(repo, Method::PATCH, &path, body, StatusCode::OK).await
            }
            Self::Delete { change, .. } => {
                write(
                    repo,
                    Method::DELETE,
                    &path,
                    json!({"version":change.version}),
                    StatusCode::NO_CONTENT,
                )
                .await?;
                Ok(json!({"number":number,"tag_name":detail["tag_name"],"deleted":true}))
            }
            Self::Upload {
                change,
                file,
                name,
                content_type,
                request_id,
            } => {
                let name = name
                    .as_deref()
                    .or_else(|| file.file_name()?.to_str())
                    .ok_or(Error::Input("Specify an asset name"))?;
                let path = format!("{assets}?repository_id={guard}&version={}", change.version);
                assets::upload(
                    repo,
                    &path,
                    &file,
                    name,
                    &content_type,
                    request_id.unwrap_or_else(Uuid::now_v7),
                )
                .await
            }
            Self::Download {
                name, dir, sha256, ..
            } => {
                let asset = assets::find(&detail, &name)?;
                let id = uuid(asset, "id")?;
                let path = format!("{assets}/{id}?repository_id={guard}");
                assets::download(&repo.client, &path, asset, &dir, sha256.as_deref()).await
            }
            Self::DeleteAsset {
                change,
                name,
                pending,
                ..
            } => {
                let id = match (pending, name) {
                    (None, Some(name)) => uuid(assets::find(&detail, &name)?, "id")?,
                    (Some(id), None)
                        if detail["pending_assets"]
                            .as_array()
                            .is_some_and(|rows| rows.iter().any(|a| a["id"] == id.to_string())) =>
                    {
                        id
                    }
                    _ => return Err(Error::Input("No matching pending upload")),
                };
                let path = format!("{assets}/{id}?repository_id={guard}");
                write(
                    repo,
                    Method::DELETE,
                    &path,
                    json!({"version":change.version}),
                    StatusCode::OK,
                )
                .await
            }
            Self::List { .. } | Self::Create { .. } => {
                Err(Error::Input("Expected a release selector"))
            }
        }
    }
}

fn uuid(data: &Value, key: &str) -> Result<Uuid> {
    Uuid::parse_str(field(data, key)?)
        .map_err(|_| Error::Invalid("Invalid release or repository identifier"))
}

async fn write(
    repo: &Repository<'_>,
    method: Method,
    path: &str,
    body: Value,
    status: StatusCode,
) -> Result<Value> {
    repo.before_write().await?;
    let result = repo.client.change(method, path, &body, status).await;
    if status == StatusCode::NO_CONTENT && result.is_ok() {
        return result;
    }
    receipt(repo, result, None)
}

fn receipt(repo: &Repository<'_>, result: Result<Value>, id: Option<Uuid>) -> Result<Value> {
    match result {
        Ok(mut row) if row.is_object() && row["version"].is_u64() && row["number"].is_u64() => {
            if let Some(id) = id {
                row["request_id"] = json!(id);
            }
            Ok(row)
        }
        Err(e @ (Error::Access(_) | Error::Rejected(400..=499, _))) => Err(e),
        other => Err(Error::Unknown {
            url: format!(
                "https://{}/{}/releases{}",
                repo.client.host,
                repo.full,
                id.map_or_else(String::new, |id| format!("?request_id={id}"))
            ),
            observation: "Check the release, tag and pending uploads.",
            source: Box::new(
                other
                    .err()
                    .unwrap_or(Error::Invalid("Missing release receipt")),
            ),
        }),
    }
}

fn render(data: &Value) {
    if let Some(items) = data["items"].as_array() {
        for row in items {
            summary(row);
        }
        if let Some(n) = data["next"].as_u64() {
            println!("Next page --cursor {n}");
        }
    } else if data["deleted"] == true {
        println!("Deleted release #{} and kept its tag", data["number"]);
    } else if let Some(path) = data["path"].as_str() {
        println!("{}  {}", safe(path), data["digest"]);
    } else {
        summary(data);
        if let Some(body) = data["body"].as_str() {
            println!("{}", safe(body));
        }
        for key in ["assets", "pending_assets"] {
            if let Some(rows) = data[key].as_array() {
                for row in rows {
                    println!(
                        "{key}  {}  {}  {}",
                        safe(row["name"].as_str().unwrap_or_default()),
                        row["id"],
                        row["digest"]
                    );
                }
            }
        }
    }
}

fn summary(row: &Value) {
    let state = if row["draft"] == true {
        "draft"
    } else if row["prerelease"] == true {
        "prerelease"
    } else {
        "published"
    };
    println!(
        "#{}  {}  {state}  {}  version {}  {}",
        row["number"],
        safe(row["tag_name"].as_str().unwrap_or_default()),
        row["target_oid"],
        row["version"],
        safe(row["title"].as_str().unwrap_or_default())
    );
}
