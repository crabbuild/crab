#[cfg(test)]
use super::READ_CALLS;
use super::{Error, MAX_RESULT_BYTES, Result, Transaction};
pub(crate) use cellule::sdk::storage::SqlValue;

pub(crate) struct SqlStatement {
    pub sql: String,
    pub parameters: Vec<SqlValue>,
}

pub(crate) struct SqlBatch {
    pub statements: Vec<SqlStatement>,
}

pub(crate) struct SqlResultSet {
    pub rows: Vec<Vec<SqlValue>>,
    pub rows_affected: u64,
}

impl Transaction<'_> {
    pub(crate) fn install_schema(&self, schema: &str) -> Result<()> {
        let (remaining, _, _) = self.storage.sql_ingest(schema).map_err(Error::sdk)?;
        if !remaining.trim().is_empty() {
            return Err(Error::Invalid("Cell schema contains incomplete SQL"));
        }
        Ok(())
    }

    pub(crate) fn sql(&self, batch: &SqlBatch) -> Result<Vec<SqlResultSet>> {
        batch
            .statements
            .iter()
            .map(|statement| self.query(&statement.sql, &statement.parameters))
            .collect()
    }

    pub(crate) fn query(&self, sql: &str, parameters: &[SqlValue]) -> Result<SqlResultSet> {
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        let mut cursor = self
            .storage
            .sql_cursor(sql, parameters)
            .map_err(Error::sdk)?;
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        while let Some(row) = cursor.next_raw().map_err(Error::sdk)? {
            bytes += row
                .iter()
                .map(|value| match value {
                    SqlValue::Text(value) => value.len(),
                    SqlValue::Blob(value) => value.len(),
                    _ => 8,
                })
                .sum::<usize>();
            if bytes > MAX_RESULT_BYTES {
                return Err(Error::Invalid("Cell SQL result exceeds its byte limit"));
            }
            rows.push(row);
        }
        let rows_affected = if cursor.rows_written() == 0 {
            0
        } else {
            drop(cursor);
            // Cellar reports total writes, including triggers. CAS callers
            // need SQLite's direct statement count on this same turn.
            let mut changes = self
                .storage
                .sql_cursor("SELECT changes()", &[])
                .map_err(Error::sdk)?;
            match changes.next_raw().map_err(Error::sdk)?.as_deref() {
                Some([SqlValue::Integer(count)]) => u64::try_from(*count)
                    .map_err(|_| Error::Invalid("SQL affected-row count is negative"))?,
                _ => return Err(Error::Invalid("SQL affected-row count is invalid")),
            }
        };
        Ok(SqlResultSet {
            rows,
            rows_affected,
        })
    }
}
