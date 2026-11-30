use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ActorAuthority {
    Account { account: Uuid },
    Local,
    Automation { organization: Uuid, identity: Uuid },
    Integration { repository: Uuid, integration: Uuid },
}

impl ActorAuthority {
    pub(crate) fn account(self) -> Option<Uuid> {
        match self {
            Self::Account { account } => Some(account),
            Self::Local | Self::Automation { .. } | Self::Integration { .. } => None,
        }
    }

    pub(crate) fn validate(self) -> Result<(), &'static str> {
        let valid = match self {
            Self::Account { account } => !account.is_nil(),
            Self::Local => true,
            Self::Automation {
                organization,
                identity,
            } => !organization.is_nil() && !identity.is_nil(),
            Self::Integration {
                repository,
                integration,
            } => !repository.is_nil() && !integration.is_nil(),
        };
        if !valid {
            return Err("Actor authority contains an invalid UUID");
        }
        Ok(())
    }
}

impl From<super::AccountAuthority> for ActorAuthority {
    fn from(value: super::AccountAuthority) -> Self {
        match value {
            super::AccountAuthority::Local => Self::Local,
            super::AccountAuthority::Account { account } => Self::Account { account },
        }
    }
}
