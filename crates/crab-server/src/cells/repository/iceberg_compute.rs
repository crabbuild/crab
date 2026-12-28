use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Read, Transaction};
use crate::cells::{Error, Result};

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergCompute {
    pub revision: String,
    pub subjects: BTreeSet<String>,
    #[serde(default)]
    pub weights: BTreeMap<String, u8>,
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 524;
    type Input = String;
    type Output = IcebergCompute;

    fn execute(cx: &mut Transaction<'_>, scope: String) -> Result<Self::Output> {
        let key = format!("iceberg-compute/{scope}");
        Ok(cx.document(&key)?.unwrap_or_else(|| IcebergCompute {
            // Bind even the initial version to its ownership and issuer.
            revision: scope,
            subjects: BTreeSet::new(),
            weights: BTreeMap::new(),
        }))
    }
}

pub(crate) struct Set;

impl Mutation for Set {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 524;
    type Input = (String, String, String, bool, Uuid, Option<u8>);
    type Output = Option<IcebergCompute>;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, expected, subject, grant, next, weight): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let mut policy = Get::execute(cx, scope.clone())?;
        if policy.revision != expected {
            return Ok(MutationResult::Rejected(None));
        }
        if grant {
            if let Some(value) = weight {
                if !(1..=8).contains(&value) {
                    return Err(Error::Invalid("Invalid SQL weight"));
                }
                policy.weights.insert(subject.clone(), value);
            }
            policy.subjects.insert(subject);
        } else {
            policy.subjects.remove(&subject);
            policy.weights.remove(&subject);
        }
        policy.revision = next.to_string();
        if serde_json::to_vec(&policy).map_or(true, |bytes| bytes.len() > 64 * 1024) {
            return Err(Error::Invalid("SQL compute grant list exceeds 64 KiB"));
        }
        cx.put_document(&format!("iceberg-compute/{scope}"), &policy)?;
        Ok(MutationResult::Success(Some(policy)))
    }
}
