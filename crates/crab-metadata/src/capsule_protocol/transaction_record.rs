use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::validation::validate_content_hash;

const TRANSACTION_RECORD_VERSION: u32 = 1;
const GROUP_VERSION: u32 = 2;
/// Maximum number of independent branch transactions in one activation.
pub const MAX_CAPSULE_GROUP_SIZE: usize = 16;
/// Largest canonical multi-ref transaction record accepted from storage.
pub const MAX_CAPSULE_TRANSACTION_RECORD_BYTES: u64 = 16 * 1024;

/// Durable state of one uniquely identified multi-ref publication attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleTransactionStatus {
    Preparing,
    Committed,
    Aborted,
}

/// Per-attempt coordinator whose CAS is the multi-ref commit point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsuleTransactionRecord {
    version: u32,
    activation_id: String,
    transaction_id: String,
    status: CapsuleTransactionStatus,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    members: BTreeMap<String, String>,
}

impl CapsuleTransactionRecord {
    /// Create the initial state for one unique publication attempt.
    pub fn preparing(activation_id: String, transaction_id: String) -> Result<Self> {
        let record = Self {
            version: TRANSACTION_RECORD_VERSION,
            activation_id,
            transaction_id,
            status: CapsuleTransactionStatus::Preparing,
            members: BTreeMap::new(),
        };
        record.validate()?;
        Ok(record)
    }

    /// Bind one activation to distinct single-ref transactions by ref-name digest.
    pub fn preparing_group(
        activation_id: String,
        transactions: &[super::CapsuleTransaction],
    ) -> Result<Self> {
        let mut members = BTreeMap::new();
        for transaction in transactions {
            let [edit] = transaction.edits() else {
                return Err(contract_error("group member must edit one branch"));
            };
            let key = blake3::hash(edit.ref_name().as_bytes())
                .to_hex()
                .to_string();
            if !edit.ref_name().starts_with("refs/heads/")
                || edit.expected_old().is_none()
                || edit.new_oid().is_none()
                || members.insert(key, transaction.id()?).is_some()
            {
                return Err(contract_error(
                    "group requires distinct existing branch updates",
                ));
            }
        }
        let record = Self {
            version: GROUP_VERSION,
            activation_id,
            transaction_id: group_digest(&members),
            status: CapsuleTransactionStatus::Preparing,
            members,
        };
        record.validate()?;
        Ok(record)
    }

    /// Match a prepared ref to its own transaction, including in a partial ref capture.
    #[must_use]
    pub fn matches_ref(&self, reference: &str, transaction: &str) -> bool {
        if self.members.is_empty() {
            return self.transaction_id == transaction;
        }
        let key = blake3::hash(reference.as_bytes()).to_hex();
        self.members
            .get(key.as_str())
            .is_some_and(|id| id == transaction)
    }

    /// Check the exact transaction referenced by a plan or coordinator descriptor.
    #[must_use]
    pub fn contains_transaction(&self, transaction: &str) -> bool {
        if self.members.is_empty() {
            return self.transaction_id == transaction;
        }
        self.members.values().any(|id| id == transaction)
    }

    /// Decode and verify one canonical transaction record.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let record: Self =
            serde_json::from_slice(bytes).map_err(|source| MetadataError::CorruptObject {
                path: "capsule-protocol transaction record".to_owned(),
                reason: format!("transaction record is invalid JSON: {source}"),
            })?;
        record.validate().map_err(as_corruption)?;
        if record.encode()?.as_ref() != bytes {
            return Err(corrupt("transaction record is not canonically encoded"));
        }
        Ok(record)
    }

    /// Encode this record as deterministic JSON.
    pub fn encode(&self) -> Result<Bytes> {
        self.validate()?;
        serde_json::to_vec(self).map(Bytes::from).map_err(|source| {
            MetadataError::Internal(format!(
                "capsule transaction record serialization failed: {source}"
            ))
        })
    }

    #[must_use]
    pub fn activation_id(&self) -> &str {
        &self.activation_id
    }

    #[must_use]
    pub fn transaction_id(&self) -> &str {
        &self.transaction_id
    }

    #[must_use]
    pub fn status(&self) -> CapsuleTransactionStatus {
        self.status
    }

    /// Build the committed successor of this exact preparing record.
    pub fn commit(&self) -> Result<Self> {
        self.transition(CapsuleTransactionStatus::Committed)
    }

    /// Build the aborted successor of this exact preparing record.
    pub fn abort(&self) -> Result<Self> {
        self.transition(CapsuleTransactionStatus::Aborted)
    }

    fn transition(&self, status: CapsuleTransactionStatus) -> Result<Self> {
        if self.status != CapsuleTransactionStatus::Preparing {
            return Err(contract_error(
                "only a preparing transaction record can reach a terminal state",
            ));
        }
        let record = Self {
            status,
            ..self.clone()
        };
        record.validate()?;
        Ok(record)
    }

    fn validate(&self) -> Result<()> {
        match self.version {
            TRANSACTION_RECORD_VERSION if self.members.is_empty() => {}
            GROUP_VERSION if (2..=MAX_CAPSULE_GROUP_SIZE).contains(&self.members.len()) => {
                let mut ids = BTreeSet::new();
                for (key, id) in &self.members {
                    validate_content_hash(key, "ref digest", "capsule group")?;
                    validate_content_hash(id, "transaction id", "capsule group")?;
                    if !ids.insert(id) {
                        return Err(contract_error("duplicate transaction in capsule group"));
                    }
                }
                if self.transaction_id != group_digest(&self.members) {
                    return Err(contract_error("capsule group digest mismatch"));
                }
            }
            _ => {
                return Err(contract_error(
                    "invalid transaction record version or members",
                ));
            }
        }
        validate_content_hash(
            &self.activation_id,
            "activation id",
            "capsule-protocol transaction record",
        )?;
        validate_content_hash(
            &self.transaction_id,
            "transaction id",
            "capsule-protocol transaction record",
        )
    }
}

fn group_digest(members: &BTreeMap<String, String>) -> String {
    let mut hash = blake3::Hasher::new_derive_key("crab capsule transaction group v2");
    for (key, transaction) in members {
        hash.update(key.as_bytes());
        hash.update(transaction.as_bytes());
    }
    hash.finalize().to_hex().to_string()
}

fn as_corruption(error: MetadataError) -> MetadataError {
    corrupt(error.to_string())
}

fn corrupt(reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: "capsule-protocol transaction record".to_owned(),
        reason: reason.into(),
    }
}

fn contract_error(reason: impl Into<String>) -> MetadataError {
    MetadataError::CapsuleContract {
        record: "transaction record",
        reason: reason.into(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    #[test]
    fn group_binds_each_ref_to_its_transaction_even_for_single_ref_reads() {
        use crate::capsule_protocol::{CapsuleRefEdit, CapsuleTransaction};
        let transactions = ["refs/heads/a", "refs/heads/b"].map(|name| {
            CapsuleTransaction::new(
                &"1".repeat(64),
                vec![CapsuleRefEdit::new(
                    name,
                    Some("2".repeat(40)),
                    Some("3".repeat(40)),
                    None,
                )],
            )
            .unwrap()
        });
        let mut record =
            CapsuleTransactionRecord::preparing_group("4".repeat(64), &transactions).unwrap();
        let id = transactions[0].id().unwrap();
        assert!(record.matches_ref("refs/heads/a", &id));
        assert!(!record.matches_ref("refs/heads/b", &id));
        assert!(!record.matches_ref("refs/heads/c", &id));
        assert!(
            CapsuleTransactionRecord::preparing_group(
                "4".repeat(64),
                &[transactions[0].clone(), transactions[0].clone()]
            )
            .is_err()
        );
        record.members.pop_first();
        assert!(record.encode().is_err());
    }

    #[test]
    fn transaction_record_round_trips_canonically() {
        let record = CapsuleTransactionRecord::preparing("1".repeat(64), "2".repeat(64))
            .unwrap()
            .commit()
            .unwrap();

        assert_eq!(
            CapsuleTransactionRecord::decode(&record.encode().unwrap()).unwrap(),
            record
        );
    }

    #[test]
    fn terminal_transaction_record_cannot_transition_again() {
        for record in [
            CapsuleTransactionRecord::preparing("1".repeat(64), "2".repeat(64))
                .unwrap()
                .commit()
                .unwrap(),
            CapsuleTransactionRecord::preparing("3".repeat(64), "4".repeat(64))
                .unwrap()
                .abort()
                .unwrap(),
        ] {
            assert!(record.commit().is_err());
            assert!(record.abort().is_err());
        }
    }
}
