//! The Cell authenticates a committed prefix before any object write. A seal
//! moves that prefix and appends its successor in the same transaction.
use super::*;
use crate::repository::{Repository, catalog::CleanupRepositories};
use cellule::sdk::Context;

pub(crate) const PAGE_TARGET: usize = 12 * 1024;
const MAX_PAGES: usize = 64;
const TRASH: &str = "agents/v1/retire";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Page {
    pub start: usize,
    pub end: usize,
    pub bytes: usize,
    pub digest: String,
}

impl Page {
    pub fn from_bytes(start: usize, end: usize, bytes: &[u8]) -> Self {
        Self {
            start,
            end,
            bytes: bytes.len(),
            digest: blake3::hash(bytes).to_string(),
        }
    }
}

pub(crate) fn path(repo: &Repository, session: Uuid, start: usize) -> object_store::path::Path {
    repo.layout
        .repo_path(&format!("agents/private/v1/{}/{session}/{start}", repo.id))
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Archive {
    pub pages: Vec<Page>,
    pub pending: Option<(Page, i64)>,
    pub title: Option<String>,
    pub usage: Usage,
    pub prompts: Vec<(Uuid, usize, String)>,
    pub(super) resumes: Vec<ResumeReceipt>,
}

impl Archive {
    pub fn offset(&self) -> usize {
        self.pages.last().map_or(0, |p| p.end)
    }

    pub(super) fn reserve(&mut self, page: Page, records: &[Record], now: i64) -> Result<()> {
        let offset = self.offset();
        if self.pages.len() >= MAX_PAGES
            || page.start != offset
            || page.end <= offset
            || page.end - offset > records.len()
            || match &self.pending {
                Some((prior, _)) => prior != &page,
                None => page.end != offset + records.len(),
            }
        {
            return Err(Error::RequestConflict);
        }
        let bytes = serde_json::to_vec(&records[..page.end - offset])?;
        if bytes.len() < PAGE_TARGET || Page::from_bytes(offset, page.end, &bytes) != page {
            return Err(Error::RequestConflict);
        }
        // The uploader has ten seconds. Hold an unsealed key past its write
        // window even if a concurrent delete immediately erases this session.
        self.pending = Some((page, now.saturating_add(60_000)));
        Ok(())
    }

    pub(super) fn seal(&mut self, page: Page, records: &mut Vec<Record>) -> Result<()> {
        let start = self.offset();
        if self.pending.take().is_none_or(|(p, _)| p != page)
            || page.start != start
            || page.end <= start
            || page.end - start >= records.len()
        {
            return Err(Error::RequestConflict);
        }
        for (i, record) in records.drain(..page.end - start).enumerate() {
            let seq = start + i;
            match record {
                Record::Prompt { request_id, prompt } => {
                    if seq == 0 {
                        self.title = Some(prompt.trim().chars().take(100).collect());
                    }
                    self.prompts.push((
                        request_id,
                        seq,
                        blake3::hash(prompt.as_bytes()).to_string(),
                    ));
                }
                Record::Resumed { .. } => self.resumes.extend(record.resume_receipt(seq)),
                Record::Decision { usage, .. } => self.usage.add(usage),
                _ => {}
            }
        }
        self.pages.push(page);
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Retirement {
    key: Key,
    starts: Vec<usize>,
    after: i64,
    develop: bool,
}

pub(super) fn retire(ctx: &Transaction<'_>, turn: &FirstTurn) -> Result<()> {
    let Some(log) = ctx.document::<Journal>(journal::LOG)? else {
        return Ok(());
    };
    let mut starts: Vec<_> = log.archive.pages.iter().map(|p| p.start).collect();
    let mut after = ctx.now_ms();
    if let Some((pending, until)) = log.archive.pending {
        starts.push(pending.start);
        after = after.max(until);
    }
    if !starts.is_empty() {
        let work = Retirement {
            key: turn.key,
            starts,
            after,
            develop: turn.ask.develop,
        };
        ctx.put_document(TRASH, &work)?;
        // Command retirement owns the first wake while its guest is live.
        ctx.set_alarm(Some(ctx.now_ms()))?;
    }
    Ok(())
}

pub(super) fn after_command(ctx: &Transaction<'_>) -> Result<()> {
    ctx.set_alarm(ctx.document::<Retirement>(TRASH)?.map(|r| r.after))
}

pub(in crate::cells) async fn collect(
    context: &Context,
    repositories: Option<CleanupRepositories<'_>>,
) -> Result<bool> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now = crate::cells::unix_now_ms()?;
    let tx = Transaction::alarm(&storage, now);
    let Some(mut work) = tx.document::<Retirement>(TRASH)? else {
        return Ok(false);
    };
    if now < work.after {
        tx.set_alarm(Some(work.after))?;
        return Ok(true);
    }
    tx.set_alarm(Some(now.saturating_add(30_000)))?;
    storage.sync().await.map_err(Error::sdk)?;
    let Some(repositories) = repositories else {
        return Ok(true);
    };
    let remaining = work.starts.len();
    remove_pages(repositories, &mut work).await?;
    if work.starts.len() == remaining {
        return Ok(true);
    }
    if work.starts.is_empty() {
        use crate::cells::{
            Address, application::command_from_alarm, repository::agents::ArchiveDeleted,
        };
        let target = Address::Repository(work.key.repository);
        if command_from_alarm::<ArchiveDeleted>(context, target, work.key.session)
            .await
            .is_err()
        {
            return Ok(true);
        }
    }
    storage
        .transaction_sync(|s| {
            let tx = Transaction::alarm(s, now);
            if work.starts.is_empty() {
                tx.delete_document(TRASH)?;
                tx.set_alarm(None)?;
            } else {
                tx.put_document(TRASH, &work)?;
            }
            Ok(())
        })
        .map_err(Error::sdk)?;
    Ok(true)
}

async fn remove_pages(repositories: CleanupRepositories<'_>, work: &mut Retirement) -> Result<()> {
    let Some(repo) = repositories
        .find(work.key.repository)
        .await
        .map_err(Error::sdk)?
    else {
        return Ok(());
    };
    if work.develop
        && !matches!(
            repo.ref_oid(&crate::git::agent_root(work.key.session))
                .await,
            Ok(None)
        )
    {
        return Ok(());
    }
    // Only a confirmed delete or absence removes a locator. A lost commit
    // can only repeat deletion of this immutable key.
    for _ in 0..8 {
        let Some(&start) = work.starts.last() else {
            break;
        };
        match repo
            .store
            .delete(&path(&repo, work.key.session, start))
            .await
        {
            Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => {
                work.starts.pop();
            }
            Err(_) => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::http::{Harness, organizations};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retired_ask_pages_expire_after_repository_deletion() {
        let h = Harness::new(false).await;
        let (org, _, _) = organizations::bootstrap(&h).await;
        let cookie = h.login().await;
        let repo = organizations::repository(&h, org, &cookie, "history").await;
        let key = Key {
            repository: repo.id,
            session: Uuid::now_v7(),
        };
        let page = path(&repo, key.session, 0);
        repo.store.put(&page, vec![1].into()).await.unwrap();
        organizations::delete(&h, &cookie, &repo).await;
        let mut work = Retirement {
            key,
            starts: vec![0],
            after: 0,
            develop: false,
        };
        let repositories = h.server.cleanup_repositories();
        assert!(repositories.live.by_id(repo.id).is_none());
        remove_pages(repositories, &mut work).await.unwrap();
        assert!(work.starts.is_empty());
        // A lost acknowledgement leaves the previous locator durable.
        work.starts.push(0);
        remove_pages(repositories, &mut work).await.unwrap();
        assert!(work.starts.is_empty());
        assert!(matches!(
            repo.store.head(&page).await,
            Err(crab_storage::StorageError::NotFound { .. })
        ));
        h.close().await;
    }
}
