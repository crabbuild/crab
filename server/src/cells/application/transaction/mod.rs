use super::{Error, MAX_RESULT_BYTES, MutationResult, Result, Storage};
use crate::cells::enrollment::ExecutionPolicy;

mod documents;
mod sql;
pub(in crate::cells) use documents::MAX_DOCUMENT_BYTES;
pub(crate) use sql::{SqlBatch, SqlResultSet, SqlStatement, SqlValue};

// Cell handlers are synchronous. Taking a delta around a read isolates its
// storage calls even when other fixtures are active on different threads.
#[cfg(test)]
thread_local! {
    pub(in crate::cells) static READ_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests;

pub(crate) struct Transaction<'a> {
    pub(super) storage: &'a Storage,
    now_ms: i64,
    owner_epoch: Option<u64>,
    pub(in crate::cells) result_bytes: usize,
    pub(in crate::cells) executor: Option<&'a dyn ExecutionPolicy>,
}

impl<'a> Transaction<'a> {
    pub(super) fn request(
        storage: &'a Storage,
        now_ms: i64,
        epoch: u64,
        result_bytes: usize,
        executor: Option<&'a dyn ExecutionPolicy>,
    ) -> Self {
        Self {
            storage,
            now_ms,
            owner_epoch: Some(epoch),
            result_bytes,
            executor,
        }
    }

    pub(in crate::cells) fn alarm(storage: &'a Storage, now_ms: i64) -> Self {
        Self {
            storage,
            now_ms,
            owner_epoch: None,
            result_bytes: MAX_RESULT_BYTES,
            executor: None,
        }
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.now_ms
    }

    #[cfg(test)]
    pub(in crate::cells) fn wait(&mut self, ms: i64) {
        self.now_ms += ms;
    }

    #[cfg(test)]
    pub(in crate::cells) fn alarm_deadline(&self) -> Result<Option<i64>> {
        self.storage.get_alarm().map_err(Error::sdk)
    }

    pub(crate) fn owner_epoch(&self) -> Result<u64> {
        self.owner_epoch.ok_or(Error::Unavailable)
    }

    pub(crate) fn apply<T>(
        &self,
        operation: impl FnOnce(&mut Transaction<'_>) -> Result<MutationResult<T>>,
    ) -> Result<MutationResult<T>> {
        // Rejected domain work rolls back in its own scope. Its caller may
        // still commit a terminal decision alongside the transport receipt.
        self.storage
            .transaction_sync(|storage| {
                // A savepoint changes only storage. Keep the request's clock,
                // fencing epoch, reply budget and executor policy.
                let mut application = Transaction { storage, ..*self };
                let result = operation(&mut application)?;
                if matches!(result, MutationResult::Rejected(_)) {
                    storage.rollback()?;
                }
                Ok(result)
            })
            .map_err(|error| error.downcast::<Error>().unwrap_or_else(Error::sdk))
    }

    pub(in crate::cells) fn set_alarm(&self, deadline: Option<i64>) -> Result<()> {
        match deadline {
            Some(deadline) => self.storage.set_alarm(deadline),
            None => self.storage.delete_alarm(),
        }
        .map_err(Error::sdk)
    }
}
