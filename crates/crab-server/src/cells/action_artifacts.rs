//! One immutable artifact namespace per ActionRun. Only the parent writes this ledger.
use super::{
    Error, Result,
    actions::{self, Key},
    application::Transaction,
};
use crate::{repository::Repository, server::Server};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const LEDGER: &str = "actions/v1/artifacts";
const MAX_UPLOADS: usize = 64;
const MAX_BYTES: u64 = 1 << 30;
// One stored ZIP block beyond the content budget covers both copies of
// each bounded filename, local headers and the central directory.
pub(super) const MAX_CONTENT: usize = 16 << 20;
pub(super) const MAX_ARCHIVE: u64 = (MAX_CONTENT + super::executor::PACK_CHUNK_BYTES) as u64;
const DAY: i64 = 86_400_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Artifact {
    pub id: Uuid,
    pub name: String,
    pub job: usize,
    pub step: usize,
    pub bytes: u64,
    pub sha256: String,
    pub expires_ms: i64,
    pub sealed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_attempt: Option<u32>,
    // A cache shares this attempt's upload quota. Never
    // expose it through a named download or the repository artifacts API.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(in crate::cells) cache: bool,
}

pub(super) fn path(repo: &Repository, key: Key, id: Uuid) -> object_store::path::Path {
    repo.layout.repo_path(&format!(
        "actions/artifacts/v1/{}/{}/{}/{id}",
        key.repository, key.run, key.attempt
    ))
}

pub(super) fn ledger(ctx: &Transaction<'_>) -> Result<Vec<Artifact>> {
    Ok(ctx.document(LEDGER)?.unwrap_or_default())
}

// A selective retry borrows immutable archives until their original
// expiration. Only the uploading attempt owns deletion and storage charges.
pub(super) fn inherit(ctx: &Transaction<'_>, entries: &[Artifact]) -> Result<()> {
    if !entries.is_empty() {
        ctx.put_document(LEDGER, &entries)?;
    }
    Ok(())
}

pub(super) fn visible(ctx: &Transaction<'_>) -> Result<Vec<Artifact>> {
    Ok(ledger(ctx)?
        .into_iter()
        .filter(|a| !a.cache && a.sealed && a.expires_ms > ctx.now_ms())
        .collect())
}

impl Artifact {
    pub(super) fn reserve(&self, ctx: &Transaction<'_>) -> Result<Self> {
        if !actions::permits(ctx)?.contains(&self.job)
            || !(1..=MAX_ARCHIVE).contains(&self.bytes)
            || self.sealed
        {
            return Err(Error::RequestConflict);
        }
        let mut entries = ledger(ctx)?;
        if let Some(prior) = entries.iter().find(|a| {
            (!a.cache && !self.cache && a.name == self.name)
                || (a.job, a.step) == (self.job, self.step)
        }) {
            if prior.cache != self.cache
                || prior.name != self.name
                || prior.job != self.job
                || prior.step != self.step
                || prior.sha256 != self.sha256
                || prior.bytes != self.bytes
                || prior.expires_ms <= ctx.now_ms()
            {
                return Err(Error::RequestConflict);
            }
            return Ok(prior.clone());
        }
        if entries.len() >= MAX_UPLOADS
            || entries
                .iter()
                .fold(self.bytes, |total, a| total.saturating_add(a.bytes))
                > MAX_BYTES
        {
            return Err(Error::Invalid("Actions artifact quota exceeded"));
        }
        entries.push(self.clone());
        ctx.put_document(LEDGER, &entries)?;
        Ok(self.clone())
    }

    pub(super) fn seal(&self, ctx: &Transaction<'_>) -> Result<()> {
        let mut entries = ledger(ctx)?;
        let prior = entries
            .iter_mut()
            .find(|a| a.id == self.id)
            .ok_or(Error::RequestConflict)?;
        let mut expected = self.clone();
        expected.sealed = prior.sealed;
        if *prior != expected
            || !actions::permits(ctx)?.contains(&self.job)
            || self.expires_ms <= ctx.now_ms()
        {
            return Err(Error::RequestConflict);
        }
        prior.sealed = true;
        ctx.put_document(LEDGER, &entries)
    }

    pub(super) fn new(
        job: usize,
        step: usize,
        name: String,
        days: i64,
        body: &[u8],
    ) -> Result<Self> {
        let retention = match days {
            0 => 30,
            1..=30 => days,
            _ => return Err(Error::Invalid("Invalid Actions artifact retention")),
        };
        Ok(Self {
            id: Uuid::now_v7(),
            job,
            step,
            name,
            bytes: body.len() as u64,
            sha256: format!("{:x}", Sha256::digest(body)),
            expires_ms: super::unix_now_ms()?.saturating_add(retention * DAY),
            sealed: false,
            source_attempt: None,
            cache: false,
        })
    }

    pub(super) async fn store(
        &self,
        server: &Server,
        repo: &Repository,
        key: Key,
        body: Bytes,
    ) -> Result<()> {
        let target = path(repo, key, self.id);
        server
            .reserve_asset_storage(repo, &target, self.bytes)
            .await
            .map_err(Error::sdk)?;
        repo.store
            .put_if_absent_verified(&target, body)
            .await
            .map_err(Error::sdk)?;
        Ok(())
    }

    pub(crate) async fn read(&self, repo: &Repository, mut key: Key) -> Result<Bytes> {
        if let Some(attempt) = self.source_attempt {
            if attempt == 0 || attempt >= key.attempt {
                return Err(Error::RequestConflict);
            }
            key.attempt = attempt;
        }
        if key.repository != repo.id
            || !self.sealed
            || self.expires_ms <= super::unix_now_ms()?
            || !(1..=MAX_ARCHIVE).contains(&self.bytes)
        {
            return Err(Error::Expired);
        }
        let (body, _) = repo
            .store
            .get_with_etag_bounded(&path(repo, key, self.id), self.bytes)
            .await
            .map_err(Error::sdk)?;
        let data = body.clone();
        let hash = tokio::task::spawn_blocking(move || format!("{:x}", Sha256::digest(&data)))
            .await
            .map_err(Error::sdk)?;
        if body.len() as u64 != self.bytes || hash != self.sha256 {
            return Err(Error::Invalid("Actions artifact integrity failure"));
        }
        Ok(body)
    }
}

// Finish has committed retirement in the Repository. Only that Cell can
// see cross-run restore holds. An attempt alarm must never delete a cache.
pub(super) fn release_caches(ctx: &Transaction<'_>) -> Result<()> {
    let mut entries = ledger(ctx)?;
    if entries.iter().any(|a| a.cache) {
        entries.retain(|a| !a.cache);
        ctx.put_document(LEDGER, &entries)?;
    }
    Ok(())
}

pub(super) fn schedule(ctx: &Transaction<'_>, logs: Option<i64>) -> Result<Option<Uuid>> {
    let next = ledger(ctx)?
        .into_iter()
        .filter(|a| a.source_attempt.is_none() && !a.cache)
        .min_by_key(|a| if a.sealed { a.expires_ms } else { 0 });
    let Some(entry) = next else {
        ctx.set_alarm(logs)?;
        return Ok(None);
    };
    let now = ctx.now_ms();
    let due = !entry.sealed || entry.expires_ms <= now;
    let wake = if due {
        now.saturating_add(60_000)
    } else {
        entry.expires_ms
    };
    ctx.set_alarm(Some(logs.map_or(wake, |at| at.min(wake))))?;
    Ok(due.then_some(entry.id))
}

pub(super) fn collected(ctx: &Transaction<'_>, id: Uuid) -> Result<()> {
    let mut all = ledger(ctx)?;
    all.retain(|a| a.id != id);
    ctx.put_document(LEDGER, &all)?;
    ctx.set_alarm(Some(ctx.now_ms()))
}
