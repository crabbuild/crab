use super::*;

/// Durable import-job authority scope, independent of a mutable account handle.
#[derive(Clone, Debug, Deserialize, Hash, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum JobScope {
    Account { digest: String },
    Organization { id: Uuid },
}

/// Exact durable import identity within its original authority scope.
#[derive(Clone, Debug, Deserialize, Hash, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct JobKey {
    pub scope: JobScope,
    pub id: Uuid,
}

impl JobKey {
    pub(crate) fn valid(&self) -> bool {
        !self.id.is_nil()
            && match &self.scope {
                JobScope::Account { digest } => lower_hex(digest, 64),
                JobScope::Organization { id } => !id.is_nil(),
            }
    }

    pub(super) fn scope_path(&self) -> String {
        match &self.scope {
            JobScope::Account { digest } => digest.clone(),
            JobScope::Organization { id } => format!("organizations/{id}"),
        }
    }

    pub(crate) fn path(&self, root: &StorageRoot) -> object_store::path::Path {
        root.path(&format!(
            ".crab/http-server/v1/git-imports/{}/{}.json",
            self.scope_path(),
            self.id
        ))
    }

    pub(crate) fn repository_id(&self) -> Result<Uuid, ImportError> {
        if !self.valid() {
            return Err(ImportError::Invalid("The import job identity is invalid"));
        }
        let mut hash = blake3::Hasher::new_derive_key("crab git import destination v1");
        match &self.scope {
            JobScope::Account { digest } => {
                let value = blake3::Hash::from_hex(digest)
                    .map_err(|_| ImportError::Invalid("The import scope is invalid"))?;
                hash.update(value.as_bytes());
            }
            JobScope::Organization { id } => {
                hash.update(id.as_bytes());
            }
        }
        hash.update(self.id.as_bytes());
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
        Ok(uuid::Builder::from_custom_bytes(bytes).into_uuid())
    }
}

pub(super) fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
