#[cfg(test)]
use super::READ_CALLS;
use super::{Error, MAX_RESULT_BYTES, Result, Transaction};
use cellule::sdk::clone::{self, Object, StructuredValue};
use serde::{Serialize, de::DeserializeOwned};

pub(in crate::cells) const MAX_DOCUMENT_BYTES: usize = 128 * 1024;

impl Transaction<'_> {
    pub(crate) fn document<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        self.storage
            .get(key)
            .map_err(Error::sdk)?
            .map(decode_document)
            .transpose()
    }

    pub(crate) fn put_document<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let value = serde_json::to_value(value)?;
        if serde_json::to_vec(&value)?.len() > MAX_DOCUMENT_BYTES {
            return Err(Error::Invalid("Cell document exceeds its byte limit"));
        }
        // Native KV and application SQL share this SDK transaction. Metadata,
        // indexes, and the command receipt must commit or roll back together.
        self.storage.put_json(key, &value).map_err(Error::sdk)
    }

    pub(crate) fn delete_document(&self, key: &str) -> Result<bool> {
        self.storage.delete(key).map_err(Error::sdk)
    }

    /// Deletes values without decoding them, so that a large one cannot stop
    /// the cleanup of the others. Returns their number.
    pub(in crate::cells) fn delete_first(&self, prefix: &str, limit: usize) -> Result<usize> {
        let options = cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            limit: Some(limit),
            ..Default::default()
        };
        let values = self.storage.list(&options).map_err(Error::sdk)?;
        for (key, _) in &values {
            self.delete_document(key)?;
        }
        Ok(values.len())
    }

    /// Store bytes, which take less space than a document that spells them out.
    ///
    /// Keep them under a prefix of their own, because no document read accepts them.
    pub(in crate::cells) fn put_bytes(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let buffer = Object::ArrayBuffer {
            bytes,
            max_length: None,
            immutable: false,
        };
        let value = StructuredValue {
            root: clone::Value::Reference(0),
            objects: vec![buffer],
        };
        self.storage.put_clone(key, &value).map_err(Error::sdk)
    }

    /// Stored bytes with their keys, the latest key first.
    ///
    /// This reads one row at a time. Finish with it before listing other bytes,
    /// which would end it.
    pub(in crate::cells) fn bytes(
        &self,
        prefix: &str,
    ) -> Result<impl Iterator<Item = Result<(String, Vec<u8>)>> + use<>> {
        self.byte_rows(cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            reverse: true,
            ..Default::default()
        })
    }

    /// Like [`Self::bytes`], but in ascending order and only what follows a key.
    pub(in crate::cells) fn bytes_after(
        &self,
        prefix: &str,
        after: Option<String>,
    ) -> Result<impl Iterator<Item = Result<(String, Vec<u8>)>> + use<>> {
        self.byte_rows(cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            start_after: after,
            ..Default::default()
        })
    }

    /// Every key with a prefix, whatever it holds.
    #[cfg(test)]
    pub(in crate::cells) fn keys(&self, prefix: &str) -> Result<Vec<String>> {
        let options = cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            ..Default::default()
        };
        let values = self.storage.list(&options).map_err(Error::sdk)?;
        Ok(values.into_iter().map(|(key, _)| key).collect())
    }

    fn byte_rows(
        &self,
        options: cellule::sdk::storage::ListOptions,
    ) -> Result<impl Iterator<Item = Result<(String, Vec<u8>)>> + use<>> {
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        let rows = self.storage.list_cursor(&options).map_err(Error::sdk)?;
        Ok(rows.map(|row| {
            let (key, value) = row.map_err(Error::sdk)?;
            Ok((key, decode_bytes(value)?))
        }))
    }

    pub(crate) fn documents<T: DeserializeOwned>(
        &self,
        prefix: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        // Descending pagination needs the exclusive upper bound.
        self.document_page(
            prefix,
            cellule::sdk::storage::ListOptions {
                end: before.map(str::to_owned),
                reverse: true,
                ..Default::default()
            },
            limit,
        )
    }

    pub(in crate::cells) fn oldest_before<T: DeserializeOwned>(
        &self,
        prefix: &str,
        end: String,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        self.document_page(
            prefix,
            cellule::sdk::storage::ListOptions {
                end: Some(end),
                ..Default::default()
            },
            limit,
        )
    }

    pub(crate) fn documents_after<T: DeserializeOwned>(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        self.document_page(
            prefix,
            cellule::sdk::storage::ListOptions {
                start_after: after.map(str::to_owned),
                ..Default::default()
            },
            limit,
        )
    }

    fn document_page<T: DeserializeOwned>(
        &self,
        prefix: &str,
        mut options: cellule::sdk::storage::ListOptions,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        if !(1..=51).contains(&limit) {
            return Err(Error::Invalid("Cell document page size is invalid"));
        }
        options.prefix = Some(prefix.to_owned());
        options.limit = Some(limit);
        let mut bytes = 0usize;
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        self.storage
            .list(&options)
            .map_err(Error::sdk)?
            .into_iter()
            .map(|(key, value)| {
                if let cellule::storage::StoredValue::Json(json) = &value {
                    bytes = bytes.saturating_add(json.len());
                }
                if bytes > MAX_RESULT_BYTES {
                    return Err(Error::Invalid("Cell document page exceeds its byte limit"));
                }
                decode_document(value).map(|value| (key, value))
            })
            .collect()
    }
}

fn decode_document<T: DeserializeOwned>(value: cellule::storage::StoredValue) -> Result<T> {
    let cellule::storage::StoredValue::Json(json) = value else {
        return Err(Error::Invalid("Cell document is not JSON"));
    };
    if json.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::Invalid("Cell document exceeds its byte limit"));
    }
    serde_json::from_str(&json).map_err(Error::sdk)
}

fn decode_bytes(value: cellule::storage::StoredValue) -> Result<Vec<u8>> {
    let cellule::storage::StoredValue::Structured(value) = value else {
        return Err(Error::Invalid("Cell value is a document"));
    };
    let mut value = clone::decode(&value).map_err(|_| Error::Invalid("Cell value is damaged"))?;
    match value.objects.pop() {
        Some(Object::ArrayBuffer { bytes, .. }) => Ok(bytes),
        _ => Err(Error::Invalid("Cell value holds no bytes")),
    }
}
