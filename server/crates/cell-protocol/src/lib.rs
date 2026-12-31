//! Durable Cell identities, operation IDs and transport envelopes.
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InvalidAddress(pub &'static str);

pub mod actions;
pub mod agents;
pub mod bindings;
pub mod catalog;
#[cfg(test)]
mod tests;
pub mod xet_index;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Address {
    Repository(Uuid),
    ActionRun(actions::Key),
    AgentSession(agents::Key),
    Directory,
    Organization(Uuid),
    Tenant(Uuid),
    Billing,
    Catalog(catalog::Partition),
    XetIndex(xet_index::Partition),
    PackageRegistryCatalog,
    PackageRegistry(Uuid),
}

impl Address {
    pub fn name(self) -> String {
        match self {
            Self::Repository(id) => id.to_string(),
            Self::ActionRun(key) => key.name(),
            Self::AgentSession(key) => key.name(),
            Self::Directory => "directory".into(),
            Self::Organization(id) => id.to_string(),
            Self::Tenant(id) => id.to_string(),
            Self::Billing => "billing".into(),
            Self::Catalog(partition) => partition.to_string(),
            Self::XetIndex(partition) => partition.to_string(),
            Self::PackageRegistryCatalog => "package-registry-catalog".into(),
            Self::PackageRegistry(id) => id.to_string(),
        }
    }

    pub fn class(self) -> &'static str {
        match self {
            Self::Repository(_) => bindings::REPOSITORY_CLASS,
            Self::ActionRun(_) => bindings::ACTIONS_CLASS,
            Self::AgentSession(_) => bindings::AGENTS_CLASS,
            Self::Directory => bindings::DIRECTORY_CLASS,
            Self::Organization(_) => bindings::ORGANIZATION_CLASS,
            Self::Tenant(_) => bindings::TENANT_CLASS,
            Self::Billing => bindings::BILLING_CLASS,
            Self::Catalog(_) => bindings::CATALOG_CLASS,
            Self::XetIndex(_) => bindings::XET_INDEX_CLASS,
            Self::PackageRegistryCatalog => bindings::PACKAGE_REGISTRY_CATALOG_CLASS,
            Self::PackageRegistry(_) => bindings::PACKAGE_REGISTRY_CLASS,
        }
    }

    pub fn namespace(self) -> &'static str {
        match self {
            Self::Repository(_) => bindings::REPOSITORY_NAMESPACE,
            Self::ActionRun(_) => bindings::ACTIONS_NAMESPACE,
            Self::AgentSession(_) => bindings::AGENTS_NAMESPACE,
            Self::Directory => bindings::DIRECTORY_NAMESPACE,
            Self::Organization(_) => bindings::ORGANIZATION_NAMESPACE,
            Self::Tenant(_) => bindings::TENANT_NAMESPACE,
            Self::Billing => bindings::BILLING_NAMESPACE,
            Self::Catalog(_) => bindings::CATALOG_NAMESPACE,
            Self::XetIndex(_) => bindings::XET_INDEX_NAMESPACE,
            Self::PackageRegistryCatalog => bindings::PACKAGE_REGISTRY_CATALOG_NAMESPACE,
            Self::PackageRegistry(_) => bindings::PACKAGE_REGISTRY_NAMESPACE,
        }
    }

    pub fn path(self) -> String {
        match self {
            Self::Repository(id) => format!("/repositories/{id}"),
            Self::ActionRun(key) => format!("/action-runs/{}", key.name()),
            Self::AgentSession(key) => format!("/agent-sessions/{}", key.name()),
            Self::Directory => "/directory".into(),
            Self::Organization(id) => format!("/organizations/{id}"),
            Self::Tenant(id) => format!("/tenants/{id}"),
            Self::Billing => "/billing".into(),
            Self::Catalog(partition) => format!("/catalog/{partition}"),
            Self::XetIndex(partition) => format!("/xet-index/{partition}"),
            Self::PackageRegistryCatalog => "/package-registry-catalog".into(),
            Self::PackageRegistry(id) => format!("/package-registries/{id}"),
        }
    }

    pub fn parse(path: &str) -> Result<Self, InvalidAddress> {
        if let Some(name) = path.strip_prefix("/action-runs/") {
            return actions::Key::parse(name).map(Self::ActionRun);
        }
        if let Some(name) = path.strip_prefix("/agent-sessions/") {
            return agents::Key::parse(name).map(Self::AgentSession);
        }
        if path == "/directory" {
            return Ok(Self::Directory);
        }
        if path == "/package-registry-catalog" {
            return Ok(Self::PackageRegistryCatalog);
        }
        if let Some(partition) = path.strip_prefix("/xet-index/") {
            return xet_index::Partition::parse(partition).map(Self::XetIndex);
        }
        if let Some(partition) = path.strip_prefix("/catalog/") {
            return catalog::Partition::parse(partition).map(Self::Catalog);
        }
        if let Some(id) = path.strip_prefix("/organizations/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::Organization)
                .ok_or(InvalidAddress("Cell address is invalid"));
        }
        if path == "/billing" {
            return Ok(Self::Billing);
        }
        if let Some(id) = path.strip_prefix("/tenants/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::Tenant)
                .ok_or(InvalidAddress("Cell address is invalid"));
        }
        if let Some(id) = path.strip_prefix("/package-registries/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::PackageRegistry)
                .ok_or(InvalidAddress("Cell address is invalid"));
        }
        let id = path
            .strip_prefix("/repositories/")
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|id| !id.is_nil())
            .ok_or(InvalidAddress("Cell address is invalid"))?;
        Ok(Self::Repository(id))
    }
}

impl From<Uuid> for Address {
    fn from(id: Uuid) -> Self {
        Self::Repository(id)
    }
}

impl From<&Uuid> for Address {
    fn from(id: &Uuid) -> Self {
        Self::Repository(*id)
    }
}

pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_RESULT_BYTES: usize = 2 * 1024 * 1024;
// Script and repository class names participate in persisted Cell identities.
// Keep them stable when adding authorities so existing Cells remain addressable.
pub const SCRIPT: &str = "crab-repository";
pub const VERSION: &str = "v1";
pub const INITIALIZE: u32 = 0;
pub const REPOSITORY_OWNER: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutationIdentity {
    pub request_id: Uuid,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request<I = Value> {
    pub target: Address,
    pub operation: u32,
    pub mutation: Option<MutationIdentity>,
    pub input: I,
    pub minimum: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub revision: u64,
    pub rejected: bool,
    pub output: Value,
}

// FNV-1a over the explicit UTF-8 wire name. Rust paths and source order
// must not affect the bytes used for command replay.
pub const fn hash(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut value = 0x811c_9dc5_u32;
    let mut index = 0;
    while index < bytes.len() {
        value = (value ^ bytes[index] as u32).wrapping_mul(0x0100_0193);
        index += 1;
    }
    value
}

pub const fn operation_id(name: &str) -> u32 {
    assert!(!name.is_empty(), "Cell operations need a stable wire name");
    // The high bits 10 exclude both control operations (zero and all ones).
    0x8000_0000 | (hash(name) & 0x3fff_ffff)
}
