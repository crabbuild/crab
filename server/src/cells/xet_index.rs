//! Bind the Xet domain to the currently executing Cell transaction.
use super::{Error as CellError, application::Transaction};
pub(crate) use crab_server_xet_index::*;
use crab_server_xet_index::{Error as IndexError, Result as IndexResult};

#[cfg(test)]
#[path = "xet_index_tests.rs"]
mod tests;

impl From<IndexError> for CellError {
    fn from(error: IndexError) -> Self {
        match error {
            IndexError::Invalid(reason) => Self::Invalid(reason),
            IndexError::NotInitialized => Self::NotInitialized,
            IndexError::Json(source) => Self::Json(source),
            IndexError::Storage(source) => match source.downcast::<Self>() {
                Ok(error) => *error,
                Err(source) => Self::Runtime { source },
            },
        }
    }
}

fn storage(error: CellError) -> IndexError {
    IndexError::Storage(Box::new(error))
}

impl Store for Transaction<'_> {
    fn query(&self, sql: &str, parameters: &[SqlValue]) -> IndexResult<Vec<Vec<SqlValue>>> {
        self.query(sql, parameters)
            .map(|set| set.rows)
            .map_err(storage)
    }

    fn install_schema(&self, schema: &str) -> IndexResult<()> {
        self.install_schema(schema).map_err(storage)
    }

    fn partition(&self, key: &str) -> IndexResult<Option<Partition>> {
        self.document(key).map_err(storage)
    }

    fn put_partition(&self, key: &str, value: &Partition) -> IndexResult<()> {
        self.put_document(key, value).map_err(storage)
    }

    fn counter(&self, key: &str) -> IndexResult<Option<u64>> {
        self.document(key).map_err(storage)
    }

    fn put_counter(&self, key: &str, value: &u64) -> IndexResult<()> {
        self.put_document(key, value).map_err(storage)
    }

    fn now_ms(&self) -> i64 {
        self.now_ms()
    }
}
