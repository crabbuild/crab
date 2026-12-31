use super::{Error, Result};
pub(crate) mod actions;
pub(crate) mod agents;
pub(crate) mod bindings;
pub(crate) mod catalog;
#[cfg(test)]
mod tests;
pub(crate) mod xet_index;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Address {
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
    pub(crate) fn name(self) -> String {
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

    pub(crate) fn class(self) -> &'static str {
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

    pub(crate) fn namespace(self) -> &'static str {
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

    pub(crate) fn path(self) -> String {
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

    pub(crate) fn parse(path: &str) -> Result<Self> {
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
                .ok_or(Error::Invalid("Cell address is invalid"));
        }
        if path == "/billing" {
            return Ok(Self::Billing);
        }
        if let Some(id) = path.strip_prefix("/tenants/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::Tenant)
                .ok_or(Error::Invalid("Cell address is invalid"));
        }
        if let Some(id) = path.strip_prefix("/package-registries/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::PackageRegistry)
                .ok_or(Error::Invalid("Cell address is invalid"));
        }
        let id = path
            .strip_prefix("/repositories/")
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|id| !id.is_nil())
            .ok_or(Error::Invalid("Cell address is invalid"))?;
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
