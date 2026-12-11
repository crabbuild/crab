use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::validation::{corrupt_object, validate_content_hash};

/// Maximum encoded browse-index record size.
pub const MAX_BROWSE_INDEXES_BYTES: u64 = 4096;

/// Derived Git indexes for one exact capsule state, never ref authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowseIndexes {
    version: u32,
    state_digest: String,
    commit_graph_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_state_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    object_index_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_page_hash: Option<String>,
}

impl BrowseIndexes {
    /// Bind durable indexes to their captured root and visible ref positions.
    pub fn new(
        state_digest: String,
        commit_graph_hash: String,
        path_state_hash: Option<String>,
    ) -> Result<Self> {
        let value = Self {
            version: 1,
            state_digest,
            commit_graph_hash,
            path_state_hash,
            object_index_hash: None,
            first_page_hash: None,
        };
        value.validate()?;
        Ok(value)
    }

    /// Return the captured capsule-state digest.
    #[must_use]
    pub fn state_digest(&self) -> &str {
        &self.state_digest
    }

    /// Return the immutable commit-graph descriptor hash.
    #[must_use]
    pub fn commit_graph_hash(&self) -> &str {
        &self.commit_graph_hash
    }

    /// Return the immutable complete path-state descriptor hash.
    #[must_use]
    pub fn path_state_hash(&self) -> Option<&str> {
        self.path_state_hash.as_deref()
    }

    /// Return the complete physical object-index descriptor for this captured state.
    #[must_use]
    pub fn object_index_hash(&self) -> Option<&str> {
        self.object_index_hash.as_deref()
    }

    /// Attach a durable, completely verified physical index before publishing readiness.
    pub fn with_object_index(mut self, hash: String) -> Result<Self> {
        self.object_index_hash = Some(hash);
        self.validate()?;
        Ok(self)
    }

    /// Return the durable first root page that answers before complete path state.
    #[must_use]
    pub fn first_page_hash(&self) -> Option<&str> {
        self.first_page_hash.as_deref()
    }

    /// Attach a durable first root page to a record without complete path state.
    pub fn with_first_page(mut self, hash: String) -> Result<Self> {
        self.first_page_hash = Some(hash);
        self.validate()?;
        Ok(self)
    }

    /// Encode a bounded record after every named index is durable.
    pub fn encode(&self) -> Result<Bytes> {
        self.validate()?;
        serde_json::to_vec(self)
            .map(Bytes::from)
            .map_err(|source| MetadataError::BrowseIndexRecord { source })
    }

    /// Decode only the supported bounded record with valid content identities.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() as u64 > MAX_BROWSE_INDEXES_BYTES {
            return Err(corrupt_object(
                "browse indexes",
                "record exceeds byte limit",
            ));
        }
        let value: Self = serde_json::from_slice(bytes)
            .map_err(|source| MetadataError::BrowseIndexRecord { source })?;
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(corrupt_object(
                "browse indexes",
                "unsupported record version",
            ));
        }
        for (field, hash) in [
            ("state digest", &self.state_digest),
            ("commit graph", &self.commit_graph_hash),
        ] {
            validate_content_hash(hash, field, "browse indexes")?;
        }
        if let Some(hash) = &self.path_state_hash {
            validate_content_hash(hash, "path state", "browse indexes")?;
        }
        if let Some(hash) = &self.object_index_hash {
            validate_content_hash(hash, "object index", "browse indexes")?;
        }
        if let Some(hash) = &self.first_page_hash {
            validate_content_hash(hash, "first page", "browse indexes")?;
            // Complete path state answers every page; a record naming both
            // would retain an early page that no reader can use.
            if self.path_state_hash.is_some() {
                return Err(corrupt_object(
                    "browse indexes",
                    "first page accompanies complete path state",
                ));
            }
        }
        Ok(())
    }
}

/// Read optional derived metadata without loading any index bodies or ref authority.
#[cfg(feature = "storage")]
pub async fn load_browse_indexes(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
) -> Result<Option<BrowseIndexes>> {
    match layout
        .store()
        .get_with_etag_bounded(
            &layout.capsule_browse_indexes_path(),
            MAX_BROWSE_INDEXES_BYTES,
        )
        .await
    {
        Ok((bytes, _)) => BrowseIndexes::decode(&bytes).map(Some),
        Err(crab_storage::StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_ready_record_round_trips_without_complete_path_attribution() {
        let encoded = serde_json::json!({
            "version": 1,
            "state_digest": "1".repeat(64),
            "commit_graph_hash": "2".repeat(64),
        });
        let record = BrowseIndexes::decode(&serde_json::to_vec(&encoded).unwrap()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&record.encode().unwrap()).unwrap(),
            encoded
        );
    }

    #[test]
    fn first_page_rides_only_on_records_without_path_state() {
        let early = BrowseIndexes::new("1".repeat(64), "2".repeat(64), None)
            .unwrap()
            .with_object_index("4".repeat(64))
            .unwrap()
            .with_first_page("5".repeat(64))
            .unwrap();
        let mut complete = serde_json::to_value(&early).unwrap();
        complete["path_state_hash"] = serde_json::json!("3".repeat(64));
        assert_eq!(
            (
                BrowseIndexes::decode(&early.encode().unwrap()).unwrap() == early,
                BrowseIndexes::decode(&serde_json::to_vec(&complete).unwrap()).is_err(),
                BrowseIndexes::new("1".repeat(64), "2".repeat(64), Some("3".repeat(64)))
                    .unwrap()
                    .with_first_page("5".repeat(64))
                    .is_err(),
            ),
            (true, true, true)
        );
    }

    #[test]
    fn browse_indexes_round_trip_exact_state_and_complete_descriptors() {
        let record = BrowseIndexes::new("1".repeat(64), "2".repeat(64), Some("3".repeat(64)))
            .unwrap()
            .with_object_index("4".repeat(64))
            .unwrap();
        assert_eq!(
            BrowseIndexes::decode(&record.encode().unwrap()).unwrap(),
            record
        );
    }

    #[test]
    fn malformed_browse_indexes_are_rejected() {
        let valid = serde_json::to_value(
            BrowseIndexes::new("1".repeat(64), "2".repeat(64), Some("3".repeat(64))).unwrap(),
        )
        .unwrap();
        for field in ["state_digest", "commit_graph_hash"] {
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(BrowseIndexes::decode(&serde_json::to_vec(&missing).unwrap()).is_err());
            let mut malformed = valid.clone();
            malformed[field] = serde_json::json!("../invalid");
            assert!(BrowseIndexes::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());
        }
        for field in ["path_state_hash", "object_index_hash", "first_page_hash"] {
            let mut malformed = valid.clone();
            malformed[field] = serde_json::json!("../invalid");
            assert!(BrowseIndexes::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());
        }
        for version in [0, 2, 3, u32::MAX] {
            let mut unsupported = valid.clone();
            unsupported["version"] = serde_json::json!(version);
            assert!(BrowseIndexes::decode(&serde_json::to_vec(&unsupported).unwrap()).is_err());
        }
        assert!(BrowseIndexes::decode(&vec![b' '; MAX_BROWSE_INDEXES_BYTES as usize + 1]).is_err());
    }
}
