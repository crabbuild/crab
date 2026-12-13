use super::*;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth::scim) struct User {
    pub(in crate::auth::scim) id: Uuid,
    pub(in crate::auth::scim) external_id: String,
    pub(in crate::auth::scim) profile: super::super::Profile,
    pub(in crate::auth::scim) version: u64,
    pub(in crate::auth::scim) created: String,
    pub(in crate::auth::scim) updated: String,
    pub(in crate::auth::scim) deleted: bool,
}

impl User {
    pub(in crate::auth::scim) fn tag(&self) -> String {
        format!("W/\"{}\"", self.version)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth::scim) struct Group {
    pub(in crate::auth::scim) id: Uuid,
    pub(in crate::auth::scim) external_id: Option<String>,
    pub(in crate::auth::scim) name: String,
    pub(in crate::auth::scim) members: BTreeSet<Uuid>,
    pub(in crate::auth::scim) revision: u64,
    pub(in crate::auth::scim) created: String,
    pub(in crate::auth::scim) updated: String,
    pub(in crate::auth::scim) deleted: bool,
}

impl Group {
    pub(in crate::auth::scim) fn tag(&self) -> String {
        format!("W/\"{}\"", self.revision)
    }
}
