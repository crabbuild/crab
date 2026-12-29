//! Bounded run receipts. Admission and completion use the query lease transaction.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

use super::iceberg_outputs::{self, Manifest, Stored};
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
const DAY: i64 = 86_400_000;
const EXPIRY: &str = "iceberg-expiry/";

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
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
    ResultTooLarge,
    ResultExpired,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cleanup_ms: Option<i64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<Manifest>,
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

impl IcebergRun {
    pub(crate) fn active(&self) -> bool {
        matches!(self.state, State::Queued | State::Running)
    }

    pub(crate) fn result_expired(&self, now: i64) -> bool {
        self.state == State::ResultExpired
            || (self.background
                && self.state == State::Completed
                && self
                    .finished_ms
                    .is_none_or(|at| at.saturating_add(DAY) <= now))
    }
}

fn archived(id: Uuid) -> String {
    format!("iceberg-archived/{id}")
}

impl Receipt {
    fn index(&mut self, cx: &Transaction<'_>) -> Result<bool> {
        let next = self.next_cleanup();
        if self.cleanup_ms == next {
            return Ok(false);
        }
        let id = self.run.id;
        if let Some(old) = self.cleanup_ms {
            cx.delete_document(&expiry_key(old, id))?;
        }
        if let Some(at) = next {
            cx.put_document(
                &expiry_key(at, id),
                &Expiry {
                    at,
                    id,
                    owner: self.owner.clone(),
                },
            )?;
        }
        self.cleanup_ms = next;
        Ok(true)
    }

    fn forgotten(&self, now: i64) -> bool {
        !self.run.favorite && !self.run.active() && self.history_end() <= now
    }

    fn history_end(&self) -> i64 {
        self.run
            .finished_ms
            .unwrap_or(self.until)
            .saturating_add(7 * DAY)
    }

    fn next_cleanup(&self) -> Option<i64> {
        if self.run.state == State::Queued {
            return None;
        }
        // Favorites pin the receipt and saved statement, never the result.
        if self.run.background && self.run.state == State::Completed {
            return Some(
                self.run
                    .finished_ms
                    .unwrap_or(self.until)
                    .saturating_add(DAY),
            );
        }
        if self.blocks > 0 && matches!(self.run.state, State::Running | State::Interrupted) {
            return Some(self.until);
        }
        (!self.run.favorite).then(|| self.history_end())
    }

    fn visible(mut self, now: i64) -> Option<Self> {
        if self.forgotten(now) {
            return None;
        }
        // A delayed alarm must not extend access. Do not persist this projection
        // until the same transaction also removes the staged and sealed bytes.
        if self.run.result_expired(now) {
            self.run.state = State::ResultExpired;
        }
        Some(self)
    }

    fn clear_result(&mut self, cx: &Transaction<'_>) -> Result<()> {
        if self.run.background {
            let id = self.run.id;
            if let Some(Stored::Object(manifest)) = cx.document(&result_key(id))? {
                iceberg_outputs::discard(cx, manifest)?;
            }
            cx.delete_document(&result_key(id))?;
            cx.delete_document(&iceberg_results::key(id))?;
            for i in 0..self.blocks {
                cx.delete_document(&block_key(id, i))?;
            }
            self.blocks = 0;
        }
        Ok(())
    }
}

fn expiry_key(at: i64, id: Uuid) -> String {
    format!("{EXPIRY}{at:019}/{id}")
}

#[derive(Serialize, Deserialize)]
struct Expiry {
    at: i64,
    id: Uuid,
    owner: String,
}

pub(super) fn deadline(cx: &Transaction<'_>) -> Result<Option<i64>> {
    Ok(cx
        .documents_after::<Expiry>(EXPIRY, None, 1)?
        .first()
        .map(|(_, e)| e.at))
}

pub(super) fn expire(cx: &Transaction<'_>) -> Result<()> {
    // Bound one alarm to two exports even if a repository was offline for days.
    // The index, owner page, bytes and next alarm share a Cell transaction.
    let end = format!("{EXPIRY}{:019}/", cx.now_ms().saturating_add(1));
    let due = cx.oldest_before::<Expiry>(EXPIRY, end, 2)?;
    if due.is_empty() {
        return Ok(());
    }
    let mut history = Page::default();
    for (key, expiry) in due {
        cx.delete_document(&key)?;
        if let Some(mut old) = cx.document::<Receipt>(&archived(expiry.id))? {
            if old.cleanup_ms != Some(expiry.at) {
                continue;
            }
            if old.forgotten(cx.now_ms()) {
                cx.delete_document(&archived(expiry.id))?;
                remove(cx, old)?;
            } else {
                old.clear_result(cx)?;
                old.run.state = State::ResultExpired;
                old.index(cx)?;
                cx.put_document(&archived(expiry.id), &old)?;
            }
            continue;
        }
        let entries = history.entries(cx, expiry.owner)?;
        let Some(index) = entries
            .iter()
            .position(|e| e.run.id == expiry.id && e.cleanup_ms == Some(expiry.at))
        else {
            continue;
        };
        let entry = &mut entries[index];
        entry.cleanup_ms = None;
        if entry.forgotten(cx.now_ms()) {
            remove(cx, entries.remove(index))?;
        } else if entry.run.result_expired(cx.now_ms()) {
            entry.clear_result(cx)?;
            entry.run.state = State::ResultExpired;
        } else if entry.run.state == State::Interrupted {
            entry.clear_result(cx)?;
        }
    }
    history.reschedule = true;
    history.flush(cx)
}

fn remove(cx: &Transaction<'_>, mut entry: Receipt) -> Result<()> {
    let id = entry.run.id;
    cx.delete_document(&owner_key(id))?;
    if entry.recoverable {
        cx.delete_document(&statement_key(id))?;
    }
    if let Some(at) = entry.cleanup_ms {
        cx.delete_document(&expiry_key(at, id))?;
    }
    entry.clear_result(cx)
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
    reschedule: bool,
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

    pub(super) fn flush(mut self, cx: &Transaction<'_>) -> Result<()> {
        for (owner, mut entries) in self.pages {
            for entry in &mut entries {
                self.reschedule |= entry.index(cx)?;
            }
            if entries.is_empty() {
                cx.delete_document(&page_key(&owner))?;
            } else {
                cx.put_document(&page_key(&owner), &entries)?;
            }
        }
        if self.reschedule {
            super::schedule(cx)?;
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
        if favorite.is_none()
            && let Some(old) = cx.document::<Receipt>(&archived(id))?
        {
            if old.owner != owner || old.forgotten(cx.now_ms()) {
                return Ok(false);
            }
            cx.delete_document(&archived(id))?;
            remove(cx, old)?;
            self.reschedule = true;
            return Ok(true);
        }
        let entries = self.entries(cx, owner)?;
        let Some(index) = entries
            .iter()
            .position(|e| e.run.id == id && !e.run.active() && !e.forgotten(cx.now_ms()))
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
            self.reschedule = true;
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

    pub(super) fn leave_queue(
        &mut self,
        cx: &Transaction<'_>,
        id: Uuid,
        until: Option<i64>,
    ) -> Result<()> {
        let entry = self
            .for_run(cx, id)?
            .iter_mut()
            .find(|e| e.run.id == id && e.run.state == State::Queued)
            .ok_or(Error::Unavailable)?;
        if let Some(until) = until {
            entry.until = until;
            entry.run.state = State::Running;
        } else {
            entry.run.state = State::Interrupted;
            entry.run.finished_ms = Some(cx.now_ms());
        }
        Ok(())
    }

    pub(super) fn begin(
        &mut self,
        cx: &Transaction<'_>,
        attempt: Attempt,
        submission: Submission,
        queued: bool,
        commit: Option<String>,
        until: i64,
    ) -> Result<()> {
        let entries = self.entries(cx, submission.owner.clone())?;
        let rollover = entries.len() == LIMIT;
        if rollover {
            // Bursts of short queries cannot evict an active attempt.
            let index = entries
                .iter()
                .position(|e| !e.run.active() && !e.run.favorite)
                .ok_or(Error::Unavailable)?;
            let mut old = entries.remove(index);
            // Rollover only trims the recent view. A bookmarked private export
            // and its receipt retain their original deadlines and owner.
            if old.run.background
                && old.run.comparison.is_none()
                && matches!(old.run.state, State::Completed | State::ResultExpired)
                && !old.forgotten(cx.now_ms())
            {
                old.index(cx)?;
                cx.put_document(&archived(old.run.id), &old)?;
            } else {
                remove(cx, old)?;
            }
        }
        cx.put_document(&owner_key(attempt.lease), &submission.owner)?;
        // Keep potentially large statements off the shared 128 KiB page.
        if let Some(statement) = &submission.statement {
            cx.put_document(&statement_key(attempt.lease), statement)?;
        }
        entries.push(Receipt {
            cleanup_ms: None,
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
                state: if queued {
                    State::Queued
                } else {
                    State::Running
                },
                background: submission.background,
                statement_hash: submission.statement_hash,
                inputs: None,
                result_bytes: 0,
            },
        });
        self.reschedule |= rollover;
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
        let external = done.object.is_some();
        let chunked = complete && !external && done.result_bytes > BLOCK;
        let blocks = if chunked {
            done.result_bytes.div_ceil(BLOCK)
        } else {
            0
        };
        if let Some(manifest) = done.object {
            if !complete || run.comparison.is_some() {
                return Err(Error::Invalid("Invalid SQL result"));
            }
            if let Some(index) = &manifest.index {
                if !manifest.streams.is_empty() || index.export_bytes() != Some(done.result_bytes) {
                    return Err(Error::Invalid("Invalid streamed SQL result"));
                }
            } else if done.result_bytes > MAX_BACKGROUND_BYTES
                || !matches!(manifest.streams.len(), 1 | 3..=11)
                || manifest.streams[0].bytes != done.result_bytes
                || manifest
                    .streams
                    .iter()
                    .any(|s| s.bytes == 0 || s.bytes > 16 << 20 || s.digest.len() != 64)
            {
                return Err(Error::Invalid("Invalid SQL output manifest"));
            }
            iceberg_outputs::seal(cx, &manifest)?;
            cx.put_document(&result_key(run.id), &Stored::Object(manifest))?;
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
        if (complete && !external && !chunked) != done.ipc.is_some() {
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

fn lookup(cx: &Transaction<'_>, owner: &str, id: Option<Uuid>) -> Result<Vec<Receipt>> {
    if let Some(id) = id
        && let Some(record) = cx.document::<Receipt>(&archived(id))?
    {
        return Ok(if record.owner == owner {
            vec![record]
        } else {
            Vec::new()
        });
    }
    receipts(cx, owner)
}

pub(crate) struct History;

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 525;
    type Input = (String, Option<Uuid>, bool);
    type Output = (Vec<IcebergRun>, Option<Stored>);

    fn execute(
        cx: &mut Transaction<'_>,
        (owner, result, statements): Self::Input,
    ) -> Result<Self::Output> {
        let runs = lookup(cx, &owner, result)?
            .into_iter()
            .rev()
            .filter_map(|e| e.visible(cx.now_ms()))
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
    const ID: u32 = 532;
    type Input = (String, Uuid, usize);
    type Output = Vec<String>;

    fn execute(cx: &mut Transaction<'_>, (owner, id, start): Self::Input) -> Result<Self::Output> {
        let Some(entry) = lookup(cx, &owner, Some(id))?
            .into_iter()
            .filter_map(|e| e.visible(cx.now_ms()))
            .find(|e| {
                e.owner == owner
                    && e.run.id == id
                    && e.run.background
                    && e.run.state == State::Completed
            })
        else {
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
        if let Some(entry) = lookup(cx, &owner, Some(id))?
            .into_iter()
            .find(|e| e.run.id == id && e.owner == owner && e.run.background)
            .and_then(|e| e.visible(cx.now_ms()))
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
        if !run.active() {
            return Ok(MutationResult::Rejected((
                page.swap_remove(index).visible(cx.now_ms()).map(|e| e.run),
                None,
            )));
        }
        // The terminal receipt and lease revocation must commit together.
        // Keep the retry pin so a lost DELETE or POST cannot start a new run.
        let cleanup = super::iceberg_query::cancel(cx, run)?;
        run.state = State::Cancelled;
        run.finished_ms = Some(cx.now_ms());
        page[index].clear_result(cx)?;
        let run = page[index].run.clone();
        history.flush(cx)?;
        Ok(MutationResult::Success((Some(run), Some(cleanup))))
    }
}

#[cfg(test)]
pub(crate) struct Age;

#[cfg(test)]
impl Mutation for Age {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_404;
    type Input = (Uuid, i64);
    type Output = (bool, bool);

    fn execute(
        cx: &mut Transaction<'_>,
        (id, days): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if days > 0 {
            let mut history = Page::default();
            if let Some(mut old) = cx.document::<Receipt>(&archived(id))? {
                old.run.finished_ms = Some(cx.now_ms() - days * DAY);
                old.index(cx)?;
                cx.put_document(&archived(id), &old)?;
                super::schedule(cx)?;
            } else {
                let entry = history
                    .for_run(cx, id)?
                    .iter_mut()
                    .find(|e| e.run.id == id)
                    .unwrap();
                if entry.run.state == State::Running {
                    entry.until = cx.now_ms();
                } else {
                    entry.run.finished_ms = Some(cx.now_ms() - days * DAY);
                }
                history.flush(cx)?;
            }
        }
        let retained = cx.document::<Stored>(&result_key(id))?.is_some()
            || cx
                .document::<Vec<iceberg_results::Stream>>(&iceberg_results::key(id))?
                .is_some()
            || !cx
                .documents_after::<String>(&format!("iceberg-block/{id}/"), None, 1)?
                .is_empty();
        let metadata = cx.document::<String>(&owner_key(id))?.is_some()
            || cx.document::<Request>(&statement_key(id))?.is_some();
        Ok(MutationResult::Success((retained, metadata)))
    }
}
