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
    ActionRun(super::actions::Key),
    AgentSession(super::agents::Key),
    Directory,
    Organization(Uuid),
    Tenant(Uuid),
    Billing,
    Catalog(super::catalog::Partition),
    XetIndex(super::xet_index::Partition),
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
            Self::Repository(_) => super::repository::CLASS,
            Self::ActionRun(_) => super::actions::CLASS,
            Self::AgentSession(_) => super::agents::CLASS,
            Self::Directory => super::directory::CLASS,
            Self::Organization(_) => super::organization::CLASS,
            Self::Tenant(_) => super::tenant::CLASS,
            Self::Billing => super::billing::CLASS,
            Self::Catalog(_) => super::catalog::CLASS,
            Self::XetIndex(_) => super::xet_index::CLASS,
            Self::PackageRegistryCatalog => super::package_registry_catalog::CLASS,
            Self::PackageRegistry(_) => super::package_registry::CLASS,
        }
    }

    pub(crate) fn namespace(self) -> &'static str {
        match self {
            Self::Repository(_) => super::repository::NAMESPACE,
            Self::ActionRun(_) => super::actions::NAMESPACE,
            Self::AgentSession(_) => super::agents::NAMESPACE,
            Self::Directory => super::directory::NAMESPACE,
            Self::Organization(_) => super::organization::NAMESPACE,
            Self::Tenant(_) => super::tenant::NAMESPACE,
            Self::Billing => super::billing::NAMESPACE,
            Self::Catalog(_) => super::catalog::NAMESPACE,
            Self::XetIndex(_) => super::xet_index::NAMESPACE,
            Self::PackageRegistryCatalog => super::package_registry_catalog::NAMESPACE,
            Self::PackageRegistry(_) => super::package_registry::NAMESPACE,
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

    pub(crate) fn parse(path: &str) -> super::Result<Self> {
        if let Some(name) = path.strip_prefix("/action-runs/") {
            return super::actions::Key::parse(name).map(Self::ActionRun);
        }
        if let Some(name) = path.strip_prefix("/agent-sessions/") {
            return super::agents::Key::parse(name).map(Self::AgentSession);
        }
        if path == "/directory" {
            return Ok(Self::Directory);
        }
        if path == "/package-registry-catalog" {
            return Ok(Self::PackageRegistryCatalog);
        }
        if let Some(partition) = path.strip_prefix("/xet-index/") {
            return super::xet_index::Partition::parse(partition).map(Self::XetIndex);
        }
        if let Some(partition) = path.strip_prefix("/catalog/") {
            return super::catalog::Partition::parse(partition).map(Self::Catalog);
        }
        if let Some(id) = path.strip_prefix("/organizations/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::Organization)
                .ok_or(super::Error::Invalid("Cell address is invalid"));
        }
        if path == "/billing" {
            return Ok(Self::Billing);
        }
        if let Some(id) = path.strip_prefix("/tenants/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::Tenant)
                .ok_or(super::Error::Invalid("Cell address is invalid"));
        }
        if let Some(id) = path.strip_prefix("/package-registries/") {
            return Uuid::parse_str(id)
                .ok()
                .filter(|id| !id.is_nil())
                .map(Self::PackageRegistry)
                .ok_or(super::Error::Invalid("Cell address is invalid"));
        }
        let id = path
            .strip_prefix("/repositories/")
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|id| !id.is_nil())
            .ok_or(super::Error::Invalid("Cell address is invalid"))?;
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
