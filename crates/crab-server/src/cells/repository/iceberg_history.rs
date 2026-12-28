//! Bounded run receipts. Admission and completion use the query lease transaction.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

use super::{
    CLASS, Mutation, MutationResult, Read, Transaction, iceberg_query::Attempt, iceberg_results,
};
use crate::cells::{Error, Result};
use crate::iceberg::query::Request;

const KEY: &str = "iceberg-history";
// One metadata page per private owner. Keep IPC separate so refresh never reads rows.
const LIMIT: usize = 24;
pub(crate) const MAX_BACKGROUND_BYTES: usize = 4 << 20;
pub(crate) const BLOCK: usize = 72 << 10;
pub(crate) const WINDOW: usize = 8;
const MAX_SAVED: usize = 6;

#[derive(Serialize, Deserialize)]
pub(crate) struct Submission {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<super::iceberg_query::Restart>,
    #[serde(default)]
    pub comparison: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement: Option<Box<Request>>,
    pub owner: String,
    pub background: bool,
    pub statement_hash: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "IcebergRunState"))]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
    ResultTooLarge,
}

#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergRun {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub comparison: Option<String>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub statement: Option<Box<Request>>,
    pub id: Uuid,
    pub request_id: Uuid,
    pub commit: Option<String>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    pub state: State,
    pub background: bool,
    pub statement_hash: String,
    pub inputs: Option<String>,
    pub result_bytes: usize,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    #[serde(default)]
    blocks: usize,
    #[serde(default)]
    recoverable: bool,
    owner: String,
    run: IcebergRun,
    until: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Completion {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<iceberg_results::Stream>,
    pub state: State,
    pub inputs: Option<String>,
    pub result_bytes: usize,
    pub ipc: Option<String>,
}

fn result_key(id: Uuid) -> String {
    format!("iceberg-result/{id}")
}

pub(super) fn statement_key(id: Uuid) -> String {
    format!("iceberg-statement/{id}")
}

fn owner_key(id: Uuid) -> String {
    format!("iceberg-run-owner/{id}")
}

fn page_key(owner: &str) -> String {
    format!("{KEY}/{owner}")
}

pub(super) fn block_key(id: Uuid, i: usize) -> String {
    format!("iceberg-block/{id}/{i}")
}

fn remove(cx: &Transaction<'_>, entry: Receipt) -> Result<()> {
    let id = entry.run.id;
    cx.delete_document(&owner_key(id))?;
    if entry.recoverable {
        cx.delete_document(&statement_key(id))?;
    }
    if entry.run.background {
        cx.delete_document(&result_key(id))?;
        cx.delete_document(&iceberg_results::key(id))?;
        for i in 0..entry.blocks {
            cx.delete_document(&block_key(id, i))?;
        }
    }
    Ok(())
}

fn receipts(cx: &Transaction<'_>, owner: &str) -> Result<Vec<Receipt>> {
    let mut entries = match cx.document::<Vec<Receipt>>(&page_key(owner))? {
        Some(entries) => entries,
        None => cx
            .document::<Vec<Receipt>>(KEY)?
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.owner == owner)
            .collect(),
    };
    for item in &mut entries {
        if item.run.state == State::Running && item.until <= cx.now_ms() {
            item.run.state = State::Interrupted;
        }
    }
    Ok(entries)
}

// Only accepted actions edit this page, in command order. A domain
// rejection cannot leave a pending edit and storage errors abort the
// entire transaction, including result blobs and the lease changes.
#[derive(Default)]
pub(super) struct Page {
    pages: BTreeMap<String, Vec<Receipt>>,
    migrated: bool,
}

impl Page {
    fn entries(&mut self, cx: &Transaction<'_>, owner: String) -> Result<&mut Vec<Receipt>> {
        // Split the old shared window once in the first writing transaction.
        // Preserve run IDs so an outstanding lease can still finish.
        if !self.migrated {
            if let Some(old) = cx.document::<Vec<Receipt>>(KEY)? {
                for entry in old {
                    cx.put_document(&owner_key(entry.run.id), &entry.owner)?;
                    self.pages
                        .entry(entry.owner.clone())
                        .or_default()
                        .push(entry);
                }
                cx.delete_document(KEY)?;
            }
            self.migrated = true;
        }
        Ok(match self.pages.entry(owner) {
            std::collections::btree_map::Entry::Occupied(page) => page.into_mut(),
            std::collections::btree_map::Entry::Vacant(page) => {
                let entries = receipts(cx, page.key())?;
                page.insert(entries)
            }
        })
    }

    fn for_run(&mut self, cx: &Transaction<'_>, id: Uuid) -> Result<&mut Vec<Receipt>> {
        let owner = match cx.document::<String>(&owner_key(id))? {
            Some(owner) => owner,
            None => {
                cx.document::<Vec<Receipt>>(KEY)?
                    .unwrap_or_default()
                    .into_iter()
                    .find(|e| e.run.id == id)
                    .ok_or(Error::Unavailable)?
                    .owner
            }
        };
        self.entries(cx, owner)
    }

    pub(super) fn flush(self, cx: &Transaction<'_>) -> Result<()> {
        for (owner, entries) in self.pages {
            cx.put_document(&page_key(&owner), &entries)?;
        }
        Ok(())
    }

    pub(super) fn edit(
        &mut self,
        cx: &Transaction<'_>,
        owner: String,
        id: Uuid,
        favorite: Option<bool>,
    ) -> Result<bool> {
        let entries = self.entries(cx, owner)?;
        let Some(index) = entries
            .iter()
            .position(|e| e.run.id == id && e.run.state != State::Running)
        else {
            return Ok(false);
        };
        if let Some(value) = favorite {
            if value
                && !entries[index].run.favorite
                && entries.iter().filter(|e| e.run.favorite).count() >= MAX_SAVED
            {
                return Ok(false);
            }
            entries[index].run.favorite = value;
        } else {
            remove(cx, entries.remove(index))?;
        }
        Ok(true)
    }

    pub(super) fn stage(
        &mut self,
        cx: &Transaction<'_>,
        id: Uuid,
        start: usize,
        blocks: Vec<String>,
    ) -> Result<()> {
        let entry = self
            .for_run(cx, id)?
            .iter_mut()
            .find(|e| e.run.id == id && e.run.background && e.run.state == State::Running)
            .ok_or(Error::Unavailable)?;
        let end = start.saturating_add(blocks.len());
        if start > entry.blocks
            || blocks.is_empty()
            || blocks.len() > WINDOW
            || end > (16usize << 20).div_ceil(BLOCK)
        {
            return Err(Error::Invalid("Invalid query result offset"));
        }
        // A new coordinator restarts at block zero. Discard the old tail
        // before committing any bytes from a replacement attempt.
        for i in end..entry.blocks {
            cx.delete_document(&block_key(id, i))?;
        }
        for (offset, block) in blocks.iter().enumerate() {
            if block.len() > BLOCK / 3 * 4 {
                return Err(Error::Invalid("Invalid result block"));
            }
            cx.put_document(&block_key(id, start + offset), block)?;
        }
        entry.blocks = end;
        Ok(())
    }

    pub(super) fn begin(
        &mut self,
        cx: &Transaction<'_>,
        attempt: Attempt,
        submission: Submission,
        commit: Option<String>,
        until: i64,
    ) -> Result<()> {
        let entries = self.entries(cx, submission.owner.clone())?;
        if entries.len() == LIMIT {
            // Bursts of short queries cannot evict an active attempt.
            let index = entries
                .iter()
                .position(|e| e.run.state != State::Running && !e.run.favorite)
                .ok_or(Error::Unavailable)?;
            remove(cx, entries.remove(index))?;
        }
        cx.put_document(&owner_key(attempt.lease), &submission.owner)?;
        // Keep potentially large statements off the shared 128 KiB page.
        if let Some(statement) = &submission.statement {
            cx.put_document(&statement_key(attempt.lease), statement)?;
        }
        entries.push(Receipt {
            blocks: 0,
            recoverable: submission.statement.is_some(),
            owner: submission.owner,
            until,
            run: IcebergRun {
                comparison: submission.comparison,
                favorite: false,
                statement: None,
                id: attempt.lease,
                request_id: attempt.request,
                commit,
                started_ms: cx.now_ms(),
                finished_ms: None,
                state: State::Running,
                background: submission.background,
                statement_hash: submission.statement_hash,
                inputs: None,
                result_bytes: 0,
            },
        });
        Ok(())
    }

    pub(super) fn retain_for_recovery(
        &mut self,
        cx: &Transaction<'_>,
        run: Uuid,
        until: i64,
    ) -> Result<()> {
        let entries = self.for_run(cx, run)?;
        let receipt = entries
            .iter_mut()
            .find(|e| e.run.id == run && e.run.state == State::Running)
            .ok_or(Error::Unavailable)?;
        receipt.until = until;
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        cx: &Transaction<'_>,
        attempt: Attempt,
        done: Completion,
    ) -> Result<()> {
        let entries = self.for_run(cx, attempt.lease)?;
        let entry = entries
            .iter_mut()
            .find(|e| {
                e.run.id == attempt.lease
                    && e.run.request_id == attempt.request
                    && e.run.state == State::Running
            })
            .ok_or(Error::Unavailable)?;
        let run = &mut entry.run;
        let complete = run.background && done.state == State::Completed;
        let chunked = complete && done.result_bytes > BLOCK;
        let mut blocks = if chunked {
            done.result_bytes.div_ceil(BLOCK)
        } else {
            0
        };
        if !done.pages.is_empty() {
            if !complete || run.comparison.is_some() || !(2..=10).contains(&done.pages.len()) {
                return Err(Error::Invalid("Invalid SQL result pages"));
            }
            for page in &done.pages {
                if page.bytes == 0 || page.bytes > 16 << 20 || page.digest.len() != 64 {
                    return Err(Error::Invalid("Invalid SQL page size or digest"));
                }
                blocks += page.bytes.div_ceil(BLOCK);
            }
            cx.put_document(&iceberg_results::key(run.id), &done.pages)?;
        }
        if blocks > 0 && entry.blocks != blocks {
            return Err(Error::Invalid("Incomplete query result"));
        }
        if blocks == 0 {
            for i in 0..entry.blocks {
                cx.delete_document(&block_key(run.id, i))?;
            }
            entry.blocks = 0;
        }
        if (complete && !chunked) != done.ipc.is_some() {
            return Err(Error::Invalid("Invalid query result state"));
        }
        if let Some(ipc) = done.ipc {
            if done.result_bytes > BLOCK || ipc.len() != done.result_bytes.div_ceil(3) * 4 {
                return Err(Error::Invalid("Invalid background query result size"));
            }
            cx.put_document(&result_key(run.id), &ipc)?;
        }
        run.state = done.state;
        run.finished_ms = Some(cx.now_ms());
        run.inputs = done.inputs;
        run.result_bytes = done.result_bytes;
        Ok(())
    }
}

pub(crate) struct History;

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 525;
    type Input = (String, Option<Uuid>, bool);
    type Output = (Vec<IcebergRun>, Option<String>);

    fn execute(
        cx: &mut Transaction<'_>,
        (owner, result, statements): Self::Input,
    ) -> Result<Self::Output> {
        let runs = receipts(cx, &owner)?
            .into_iter()
            .rev()
            .filter(|e| e.owner == owner && result.is_none_or(|id| id == e.run.id))
            .map(|mut e| {
                if statements && result.is_none() && e.recoverable {
                    e.run.statement = Some(
                        cx.document(&statement_key(e.run.id))?
                            .ok_or(Error::Unavailable)?,
                    );
                }
                Ok(e.run)
            })
            .collect::<Result<Vec<_>>>()?;
        let bytes = if let Some(id) = result
            && runs
                .first()
                .is_some_and(|r| r.background && r.state == State::Completed)
        {
            cx.document(&result_key(id))?
        } else {
            None
        };
        Ok((runs, bytes))
    }
}

pub(crate) struct ResultBlocks;

impl Read for ResultBlocks {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 528;
    type Input = (String, Uuid, usize);
    type Output = Vec<String>;

    fn execute(cx: &mut Transaction<'_>, (owner, id, start): Self::Input) -> Result<Self::Output> {
        let Some(entry) = receipts(cx, &owner)?.into_iter().find(|e| {
            e.owner == owner
                && e.run.id == id
                && e.run.background
                && e.run.state == State::Completed
        }) else {
            return Ok(vec![]);
        };
        // Appended pages cannot leak into the original export.
        let export = entry.run.result_bytes.div_ceil(BLOCK);
        (start..entry.blocks.min(export).min(start.saturating_add(WINDOW)))
            .map(|i| cx.document(&block_key(id, i))?.ok_or(Error::Unavailable))
            .collect()
    }
}

pub(crate) struct Status;

pub(crate) struct Cancel;

impl Read for Status {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 529;
    type Input = (String, Uuid);
    type Output = Option<IcebergRun>;

    fn execute(cx: &mut Transaction<'_>, (owner, id): Self::Input) -> Result<Self::Output> {
        if let Some(entry) = receipts(cx, &owner)?
            .into_iter()
            .find(|e| e.run.id == id && e.owner == owner && e.run.background)
        {
            return Ok(Some(entry.run));
        }
        Ok(None)
    }
}

impl Mutation for Cancel {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 529;
    type Input = (String, Uuid);
    type Output = (
        Option<IcebergRun>,
        Option<(Uuid, super::iceberg_query::Outcome)>,
    );

    fn execute(
        cx: &mut Transaction<'_>,
        (owner, id): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let mut history = Page::default();
        let page = history.entries(cx, owner.clone())?;
        let Some(index) = page
            .iter()
            .position(|e| e.run.id == id && e.owner == owner && e.run.background)
        else {
            return Ok(MutationResult::Rejected((None, None)));
        };
        let run = &mut page[index].run;
        if run.state != State::Running {
            return Ok(MutationResult::Rejected((
                Some(page.swap_remove(index).run),
                None,
            )));
        }
        // The terminal receipt and lease revocation must commit together.
        // Keep the retry pin so a lost DELETE or POST cannot start a new run.
        let cleanup = super::iceberg_query::cancel(cx, run)?;
        run.state = State::Cancelled;
        run.finished_ms = Some(cx.now_ms());
        for i in 0..page[index].blocks {
            cx.delete_document(&block_key(id, i))?;
        }
        page[index].blocks = 0;
        let run = page[index].run.clone();
        history.flush(cx)?;
        Ok(MutationResult::Success((Some(run), Some(cleanup))))
    }
}
