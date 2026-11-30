use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Durable advisory authority, independent of historical display names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LockAuthority {
    Account { account: Uuid },
    Local,
    Automation { organization: Uuid, identity: Uuid },
    DirectStorageAdvisory { identity: String },
    Retired { source_digest: [u8; 32] },
}

impl LockAuthority {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Account { account } => !account.is_nil(),
            Self::Local => true,
            Self::Automation {
                organization,
                identity,
            } => !organization.is_nil() && !identity.is_nil(),
            Self::DirectStorageAdvisory { identity } => {
                !identity.is_empty()
                    && identity.len() <= 4096
                    && !identity.chars().any(char::is_control)
            }
            Self::Retired { .. } => true,
        }
    }

    pub(super) fn live(&self) -> bool {
        self.valid() && !matches!(self, Self::Retired { .. })
    }
}

/// Versioned lock metadata; `owner` is historical display attribution only.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LockRecord {
    pub format: u32,
    pub path: String,
    pub authority: LockAuthority,
    pub owner: String,
    pub locked_at: u64,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released_at: Option<u64>,
}

impl<'de> Deserialize<'de> for LockRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            format: u32,
            path: String,
            authority: LockAuthority,
            owner: String,
            locked_at: u64,
            id: String,
            expires_at: Option<u64>,
            released_at: Option<u64>,
        }
        let fields = Fields::deserialize(deserializer)?;
        if fields.format != 2
            || fields.path.is_empty()
            || fields.id.is_empty()
            || !fields.authority.valid()
            || (matches!(fields.authority, LockAuthority::Retired { .. })
                && fields.released_at.is_none())
        {
            return Err(serde::de::Error::custom(
                "lock authority preparation required or invalid lock record",
            ));
        }
        Ok(Self {
            format: fields.format,
            path: fields.path,
            authority: fields.authority,
            owner: fields.owner,
            locked_at: fields.locked_at,
            id: fields.id,
            expires_at: fields.expires_at,
            released_at: fields.released_at,
        })
    }
}
