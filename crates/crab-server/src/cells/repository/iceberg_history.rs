//! Bounded run receipts. Admission and completion use the query lease transaction.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Read, Transaction, iceberg_query::Attempt};
use crate::cells::{Error, Result};

const KEY: &str = "iceberg-history";
// One metadata page per repository. Keep IPC separate so refresh never reads rows.
const LIMIT: usize = 24;
pub(crate) const MAX_BACKGROUND_BYTES: usize = 64 << 10;

#[derive(Serialize, Deserialize)]
pub(crate) struct Submission {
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
            let old = entries.remove(index).run;
            if old.background && old.state == State::Completed {
                cx.delete_document(&result_key(old.id))?;
            }
        }
        entries.push(Receipt {
            owner: submission.owner,
            until,
            run: IcebergRun {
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
    type Input = (String, Option<Uuid>);
    type Output = (Vec<IcebergRun>, Option<String>);

    fn execute(cx: &mut Transaction<'_>, (owner, result): Self::Input) -> Result<Self::Output> {
        let runs = receipts(cx)?
            .into_iter()
            .rev()
            .filter(|e| e.owner == owner && result.is_none_or(|id| id == e.run.id))
            .map(|e| e.run)
            .collect::<Vec<_>>();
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
