//! Bounded run receipts. Admission and completion use the query lease transaction.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Read, Transaction, iceberg_query::Attempt};
use crate::cells::{Error, Result};
use crate::iceberg::query::Request;

const KEY: &str = "iceberg-history";
const DELIVERIES: &str = "iceberg-deliveries";
const DELIVERY_MS: i64 = 24 * 60 * 60_000;
// One metadata page per repository. Keep IPC separate so refresh never reads rows.
const LIMIT: usize = 24;
pub(crate) const MAX_BACKGROUND_BYTES: usize = 64 << 10;

#[derive(Serialize, Deserialize)]
pub(crate) struct Submission {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<super::iceberg_query::Restart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement: Option<Box<Request>>,
    pub owner: String,
    pub background: bool,
    pub statement_hash: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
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

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergRun {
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
    recoverable: bool,
    owner: String,
    run: IcebergRun,
    until: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Completion {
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

fn receipts(cx: &Transaction<'_>) -> Result<Vec<Receipt>> {
    let mut entries = cx.document::<Vec<Receipt>>(KEY)?.unwrap_or_default();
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
pub(super) struct Page(Option<Vec<Receipt>>);

impl Page {
    fn entries(&mut self, cx: &Transaction<'_>) -> Result<&mut Vec<Receipt>> {
        match &mut self.0 {
            Some(entries) => Ok(entries),
            slot @ None => Ok(slot.insert(receipts(cx)?)),
        }
    }

    pub(super) fn flush(self, cx: &Transaction<'_>) -> Result<()> {
        if let Some(entries) = self.0 {
            cx.put_document(KEY, &entries)?;
        }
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
        let entries = self.entries(cx)?;
        if entries.len() == LIMIT {
            // Bursts of short queries cannot evict an active attempt.
            let index = entries
                .iter()
                .position(|e| e.run.state != State::Running)
                .ok_or(Error::Unavailable)?;
            let mut receipt = entries.remove(index);
            let old = &receipt.run;
            if receipt.recoverable {
                cx.delete_document(&statement_key(old.id))?;
                receipt.recoverable = false;
            }
            if old.background && old.state == State::Completed {
                // A burst of foreground requests must not break a pending
                // download. Keep a separate bounded page without statements.
                receipt.until = old.finished_ms.ok_or(Error::Unavailable)? + DELIVERY_MS;
                if receipt.until <= cx.now_ms() {
                    cx.delete_document(&result_key(old.id))?;
                } else {
                    let mut page = cx.document::<Vec<Receipt>>(DELIVERIES)?.unwrap_or_default();
                    if page.len() == LIMIT {
                        cx.delete_document(&result_key(page.remove(0).run.id))?;
                    }
                    page.push(receipt);
                    cx.put_document(DELIVERIES, &page)?;
                }
            }
        }
        // Keep potentially large statements off the shared 128 KiB page.
        if let Some(statement) = &submission.statement {
            cx.put_document(&statement_key(attempt.lease), statement)?;
        }
        entries.push(Receipt {
            recoverable: submission.statement.is_some(),
            owner: submission.owner,
            until,
            run: IcebergRun {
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
        let entries = self.entries(cx)?;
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
        let entries = self.entries(cx)?;
        let entry = entries
            .iter_mut()
            .find(|e| {
                e.run.id == attempt.lease
                    && e.run.request_id == attempt.request
                    && e.run.state == State::Running
            })
            .ok_or(Error::Unavailable)?;
        let run = &mut entry.run;
        if (run.background && done.state == State::Completed) != done.ipc.is_some() {
            return Err(Error::Invalid("Invalid query result state"));
        }
        if let Some(ipc) = done.ipc {
            if done.result_bytes > MAX_BACKGROUND_BYTES
                || ipc.len() != done.result_bytes.div_ceil(3) * 4
            {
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
        let mut runs = receipts(cx)?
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
        if let Some(id) = result
            && runs.is_empty()
            && let Some(run) = displaced(cx, &owner, id)?
        {
            runs.push(run);
        }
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

fn displaced(cx: &Transaction<'_>, owner: &str, id: Uuid) -> Result<Option<IcebergRun>> {
    Ok(cx
        .document::<Vec<Receipt>>(DELIVERIES)?
        .unwrap_or_default()
        .into_iter()
        .find(|e| e.run.id == id && e.owner == owner && e.until > cx.now_ms())
        .map(|entry| entry.run))
}

pub(crate) struct Status;

pub(crate) struct Cancel;

impl Read for Status {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 529;
    type Input = (String, Uuid);
    type Output = Option<IcebergRun>;

    fn execute(cx: &mut Transaction<'_>, (owner, id): Self::Input) -> Result<Self::Output> {
        if let Some(entry) = receipts(cx)?
            .into_iter()
            .find(|e| e.run.id == id && e.owner == owner && e.run.background)
        {
            return Ok(Some(entry.run));
        }
        displaced(cx, &owner, id)
    }
}

impl Mutation for Cancel {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 529;
    type Input = (String, Uuid);
    type Output = (Option<IcebergRun>, Option<(Uuid, Vec<Uuid>)>);

    fn execute(
        cx: &mut Transaction<'_>,
        (owner, id): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let mut page = receipts(cx)?;
        let Some(index) = page
            .iter()
            .position(|e| e.run.id == id && e.owner == owner && e.run.background)
        else {
            return Ok(MutationResult::Rejected((displaced(cx, &owner, id)?, None)));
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
        cx.put_document(KEY, &page)?;
        Ok(MutationResult::Success((
            Some(page.swap_remove(index).run),
            Some(cleanup),
        )))
    }
}
