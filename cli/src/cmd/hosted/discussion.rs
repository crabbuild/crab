//! Guarded previews shared by issues and pull requests.
use super::{
    Error, Result,
    collaboration::{Repository, field},
};
use clap::Args;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) struct Preview {
    path: String,
    pub id: Uuid,
    pub data: Value,
}

impl Repository<'_> {
    pub async fn preview(
        &self,
        kind: &str,
        number: u32,
        action: &str,
        filter: Option<(&str, &str)>,
    ) -> Result<Preview> {
        if number == 0 {
            return Err(Error::Input("Expected a positive discussion number"));
        }
        let path = format!("/api/v3/crab/repos/{}/{kind}/{number}/{action}", self.full);
        let url = if let Some((key, value)) = filter {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair(key, value)
                .finish();
            format!("{path}?{query}")
        } else {
            path.clone()
        };
        let (id, data) = self.guarded_preview(&url).await?;
        Ok(Preview { path, id, data })
    }
}

impl Preview {
    pub fn version(&self) -> Result<u64> {
        self.data["version"]
            .as_u64()
            .ok_or(Error::Invalid("Missing discussion version"))
    }

    pub fn require_head(&self, expected: &str) -> Result<()> {
        if field(&self.data, "head_oid")? != expected {
            return Err(Error::Rejected(
                409,
                "Pull request head changed. Review the new comparison.",
            ));
        }
        Ok(())
    }

    pub async fn submit(&self, repo: &Repository<'_>, input: Value) -> Result<Value> {
        repo.guarded_post(&self.path, self.id, &input).await
    }
}

#[derive(Args)]
pub struct LockOptions {
    /// Reason visible on the discussion.
    #[arg(short='r',long,value_parser=["off-topic","too-heated","resolved","spam"])]
    reason: Option<String>,
    /// Omit to keep the conversation locked until unlocked.
    #[arg(long,value_parser=["hour","day","week"])]
    duration: Option<String>,
}

pub(super) async fn set_lock(
    repo: &Repository<'_>,
    kind: &str,
    number: u32,
    lock: Option<&LockOptions>,
) -> Result<Value> {
    let preview = repo.preview(kind, number, "lock", None).await?;
    let locked = lock.is_some();
    let change = match lock {
        Some(options) => {
            json!({"kind":"lock","reason":options.reason.as_ref().map(|s|s.replace('-',"_")),"duration":options.duration})
        }
        None => json!({"kind":"unlock"}),
    };
    let data = preview
        .submit(repo, json!({"version":preview.version()?,"change":change}))
        .await?;
    if data["locked"] != locked {
        return Err(Error::Invalid("Unconfirmed conversation lock"));
    }
    Ok(json!({"number":number, "state":if locked {"locked"} else {"unlocked"}, "lock":data}))
}
