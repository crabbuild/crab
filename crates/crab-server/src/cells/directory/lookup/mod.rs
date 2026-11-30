use super::*;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct ActorSummary {
    pub id: Uuid,
    pub handle: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub avatar: Option<avatar::AvatarConfig>,
}

impl From<ActorProfile> for ActorSummary {
    fn from(profile: ActorProfile) -> Self {
        Self {
            id: profile.id,
            handle: profile.handle,
            name: profile.name,
            avatar: profile.avatar,
        }
    }
}

pub(crate) struct LookupActors;
impl Read for LookupActors {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 6;
    type Input = Vec<IdentityKey>;
    type Output = Vec<Option<ActorSummary>>;

    fn execute(context: &mut Transaction<'_>, identities: Self::Input) -> Result<Self::Output> {
        if identities.len() > 100 {
            return Err(Error::Invalid("Actor lookup is limited to 100 identities"));
        }
        for identity in &identities {
            identity.validate()?;
        }
        // All names come from one Directory snapshot. Qualified identity lookup
        // prevents two providers with the same subject from sharing attribution.
        identities
            .iter()
            .map(|identity| own_profile(context, identity).map(|profile| profile.map(Into::into)))
            .collect()
    }
}

pub(crate) struct LookupAccounts;
impl Read for LookupAccounts {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 12;
    type Input = Vec<IdentityKey>;
    type Output = Vec<Option<Uuid>>;
    fn execute(context: &mut Transaction<'_>, identities: Self::Input) -> Result<Self::Output> {
        if identities.len() > 100 {
            return Err(Error::Invalid(
                "Account lookup is limited to 100 identities",
            ));
        }
        identities
            .iter()
            .map(|identity| {
                identity.validate()?;
                let rows = context.query(
                    "SELECT account_id FROM account_origins WHERE issuer = ? AND subject = ?",
                    &[
                        SqlValue::Text(identity.issuer.clone()),
                        SqlValue::Text(identity.subject.clone()),
                    ],
                )?;
                rows.rows
                    .first()
                    .map(|row| match row.as_slice() {
                        [SqlValue::Blob(id)] => Uuid::from_slice(id).map_err(Error::sdk),
                        _ => Err(Error::Invalid("Account identity record is invalid")),
                    })
                    .transpose()
            })
            .collect()
    }
}
pub(crate) struct LookupProfiles;
impl Read for LookupProfiles {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 13;
    type Input = Vec<Uuid>;
    type Output = Vec<Option<ActorSummary>>;
    fn execute(context: &mut Transaction<'_>, ids: Self::Input) -> Result<Self::Output> {
        if ids.len() > 100 || ids.iter().any(Uuid::is_nil) {
            return Err(Error::Invalid(
                "Profile lookup requires at most 100 valid actor IDs",
            ));
        }
        ids.into_iter()
            .map(|id| profile(context, id).map(|profile| profile.map(Into::into)))
            .collect()
    }
}

pub(crate) struct LookupIdentities;
impl Read for LookupIdentities {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 23;
    type Input = Vec<Uuid>;
    type Output = Vec<Option<IdentityKey>>;

    fn execute(context: &mut Transaction<'_>, ids: Self::Input) -> Result<Self::Output> {
        identities(context, ids, |_, identity| Ok(identity))
    }
}

fn identities<T>(
    context: &Transaction<'_>,
    ids: Vec<Uuid>,
    map: impl Fn(Uuid, IdentityKey) -> Result<T>,
) -> Result<Vec<Option<T>>> {
    if ids.len() > 100 || ids.iter().any(Uuid::is_nil) {
        return Err(Error::Invalid(
            "Identity lookup requires at most 100 valid actor IDs",
        ));
    }
    ids.into_iter()
        .map(|id| {
            let rows = context.query(
                "SELECT issuer, subject FROM account_origins WHERE account_id = ?",
                &[SqlValue::Blob(id.as_bytes().to_vec())],
            )?;
            match rows.rows.first().map(Vec::as_slice) {
                Some([SqlValue::Text(issuer), SqlValue::Text(subject)]) => map(
                    id,
                    IdentityKey {
                        issuer: issuer.clone(),
                        subject: subject.clone(),
                    },
                )
                .map(Some),
                None => Ok(None),
                _ => Err(Error::Invalid("Account identity record is invalid")),
            }
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RoutingLookup {
    pub actors: Vec<Uuid>,
    pub check_availability: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RoutingAccount {
    pub account: Uuid,
    pub busy: bool,
}

pub(crate) struct LookupRoutingAccounts;
impl Read for LookupRoutingAccounts {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 32;
    type Input = RoutingLookup;
    type Output = Vec<Option<RoutingAccount>>;

    fn execute(context: &mut Transaction<'_>, input: RoutingLookup) -> Result<Self::Output> {
        if input.actors.len() > 100 || input.actors.iter().any(Uuid::is_nil) {
            return Err(Error::Invalid(
                "Routing lookup requires at most 100 valid accounts",
            ));
        }
        input
            .actors
            .into_iter()
            .map(|account| {
                let present = !context
                    .query(
                        "SELECT 1 FROM accounts WHERE id=?",
                        &[SqlValue::Blob(account.as_bytes().to_vec())],
                    )?
                    .rows
                    .is_empty();
                if !present {
                    return Ok(None);
                }
                Ok(Some(RoutingAccount {
                    account,
                    busy: input.check_availability && review_availability::busy(context, account)?,
                }))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;

pub(crate) struct AccountsExist;
impl Read for AccountsExist {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 14;
    type Input = Vec<Uuid>;
    type Output = Vec<bool>;
    fn execute(context: &mut Transaction<'_>, ids: Self::Input) -> Result<Self::Output> {
        if ids.len() > 100 || ids.iter().any(Uuid::is_nil) {
            return Err(Error::Invalid(
                "Account lookup requires at most 100 valid actor IDs",
            ));
        }
        ids.into_iter()
            .map(|id| {
                Ok(!context
                    .query(
                        "SELECT 1 FROM accounts WHERE id = ?",
                        &[SqlValue::Blob(id.as_bytes().to_vec())],
                    )?
                    .rows
                    .is_empty())
            })
            .collect()
    }
}
