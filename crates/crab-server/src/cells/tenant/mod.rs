use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

pub(in crate::cells) const CLASS: &str = "Tenant";
pub(in crate::cells) const NAMESPACE: &str = "TENANTS";
const MAX_VERSION: u64 = 9_007_199_254_740_991;
const DETAILS: &str = "tenant/v1/details";
const BOOTSTRAP: &str = "tenant/v1/bootstrap";
const EVENTS: &str = "tenant/v1/events/";

mod dispatch;
pub(in crate::cells) use dispatch::{authorize, dispatch_mutation, dispatch_read};

pub(crate) mod availability;
pub(crate) mod connections;
pub(crate) mod credentials;
pub(crate) mod sso;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tenant {
    pub id: Uuid,
    pub name: String,
    pub revision: u64,
    pub created_at_ms: u64,
    pub availability: Option<availability::Availability>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Details {
    name: String,
    created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    pub actor: Uuid,
    pub active: bool,
    pub administrator: bool,
    pub version: u64,
    pub incarnation: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BootstrapInput {
    pub actor: Uuid,
    pub name: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Caller {
    pub actor: Uuid,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountKey {
    pub actor: Uuid,
    pub account: Uuid,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountChange {
    pub actor: Uuid,
    pub account: Uuid,
    pub expected_version: u64,
    pub active: bool,
    pub administrator: bool,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Change<T> {
    Applied(T),
    Conflict,
    LastAdministrator,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    PersonalCredentialPolicyChanged {
        revision: u64,
        reason: String,
    },
    PersonalCredentialAuthorized {
        authorization: Uuid,
        credential: crate::auth::PersonalCredential,
        reason: String,
    },
    PersonalCredentialAuthorizationRevoked {
        authorization: Uuid,
        reason: String,
    },

    Created,
    AccountChanged {
        account: Account,
    },
    ConnectionDraftChanged {
        connection: Uuid,
        version: u64,
    },
    ConnectionTested {
        connection: Uuid,
        test: Uuid,
        version: u64,
        draft_version: u64,
        reason: String,
    },
    SsoPolicyChanged {
        previous: Option<u64>,
        current: u64,
        reason: String,
    },
    SsoConnectionApproved {
        connection: Uuid,
        test: Uuid,
        reason: String,
    },
    SsoConnectionDisabled {
        connection: Uuid,
        reason: String,
    },
    SsoAuthorized {
        authorization: Uuid,
        connection: Uuid,
        policy_revision: u64,
        expires_at: u64,
    },
    SsoAuthorizationRevoked {
        authorization: Uuid,
        reason: String,
    },
    AvailabilityChanged {
        previous: Option<availability::Availability>,
        current: availability::Availability,
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub revision: u64,
    pub actor: Uuid,
    pub created_at_ms: u64,
    pub action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    pub actor: Uuid,
    pub after: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditPage {
    pub items: Vec<Event>,
    pub next: Option<u64>,
}

fn valid_actor(actor: Uuid) -> Result<()> {
    if actor.is_nil() {
        return Err(Error::Invalid("tenant account ID is invalid"));
    }
    Ok(())
}

pub(crate) fn validate_name(name: &str) -> Result<()> {
    if name.trim() != name
        || name.is_empty()
        || name.chars().count() > 100
        || name.chars().any(char::is_control)
    {
        return Err(Error::Invalid(
            "tenant name must contain 1–100 characters without surrounding whitespace or controls",
        ));
    }
    Ok(())
}

fn number(value: &SqlValue) -> Result<u64> {
    match value {
        SqlValue::Integer(value) => u64::try_from(*value)
            .map_err(|_| Error::Invalid("tenant record contains a negative value")),
        _ => Err(Error::Invalid("tenant record contains an invalid number")),
    }
}

fn account(context: &Transaction<'_>, actor: Uuid) -> Result<Option<Account>> {
    valid_actor(actor)?;
    let rows = context.query(
        "SELECT active, administrator, version, incarnation FROM tenant_accounts WHERE actor = ?",
        &[SqlValue::Blob(actor.as_bytes().to_vec())],
    )?;
    rows.rows
        .first()
        .map(|row| {
            let [active, administrator, version, incarnation] = row.as_slice() else {
                return Err(Error::Invalid("tenant account record is invalid"));
            };
            Ok(Account {
                actor,
                active: number(active)? == 1,
                administrator: number(administrator)? == 1,
                version: number(version)?,
                incarnation: number(incarnation)?,
            })
        })
        .transpose()
}

fn record(context: &Transaction<'_>) -> Result<Option<Tenant>> {
    let Some(details) = context.document::<Details>(DETAILS)? else {
        return Ok(None);
    };
    let rows = context.query(
        "SELECT id, app_revision FROM tenant_identity WHERE singleton = 1",
        &[],
    )?;
    let Some([SqlValue::Blob(id), revision]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("tenant identity is missing"));
    };
    Ok(Some(Tenant {
        id: Uuid::from_slice(id).map_err(Error::sdk)?,
        name: details.name,
        revision: number(revision)?,
        created_at_ms: details.created_at_ms,
        availability: availability::record(context)?,
    }))
}

fn next_revision(context: &Transaction<'_>) -> Result<u64> {
    let rows = context.query("UPDATE tenant_identity SET app_revision = app_revision + 1 WHERE singleton = 1 AND app_revision < 9007199254740991 RETURNING app_revision", &[])?;
    let Some([revision]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("tenant revision limit reached"));
    };
    number(revision)
}

fn advance(context: &Transaction<'_>, actor: Uuid, action: Action) -> Result<()> {
    let revision = next_revision(context)?;
    let event = Event {
        revision,
        actor,
        created_at_ms: u64::try_from(context.now_ms())
            .map_err(|_| Error::Invalid("tenant clock is negative"))?,
        action,
    };
    context.put_document(&format!("{EVENTS}{revision:016x}"), &event)
}

pub(crate) struct Bootstrap;
impl Mutation for Bootstrap {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = BootstrapInput;
    type Output = Change<Tenant>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        valid_actor(input.actor)?;
        validate_name(&input.name)?;
        let digest = blake3::hash(&serde_json::to_vec(&input)?)
            .to_hex()
            .to_string();
        if let Some(previous) = context.document::<String>(BOOTSTRAP)? {
            if previous != digest {
                return Ok(MutationResult::Rejected(Change::Conflict));
            }
            return Ok(MutationResult::Success(Change::Applied(
                record(context)?.ok_or(Error::Invalid("tenant bootstrap has no record"))?,
            )));
        }
        let details = Details {
            name: input.name,
            created_at_ms: u64::try_from(context.now_ms())
                .map_err(|_| Error::Invalid("tenant clock is negative"))?,
        };
        context.put_document(DETAILS, &details)?;
        context.put_document(BOOTSTRAP, &digest)?;
        context.query("INSERT INTO tenant_accounts(actor, active, administrator, version, incarnation) VALUES (?, 1, 1, 1, 1)", &[SqlValue::Blob(input.actor.as_bytes().to_vec())])?;
        advance(context, input.actor, Action::Created)?;
        context.put_document(
            availability::KEY,
            &availability::Availability {
                enabled: true,
                revision: 1,
            },
        )?;
        let tenant = record(context)?.ok_or(Error::Invalid("tenant creation has no record"))?;
        Ok(MutationResult::Success(Change::Applied(tenant)))
    }
}

pub(crate) struct SetAccount;
impl Mutation for SetAccount {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 2;
    type Input = AccountChange;
    type Output = Change<Account>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.expected_version > MAX_VERSION {
            return Err(Error::Invalid("tenant account version is invalid"));
        }
        let previous = account(context, input.account)?;
        let version = previous.as_ref().map_or(0, |account| account.version);
        if input.expected_version != version {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        if let Some(previous) = &previous {
            if previous.active == input.active && previous.administrator == input.administrator {
                return Ok(MutationResult::Success(Change::Applied(previous.clone())));
            }
            if previous.active && previous.administrator && !(input.active && input.administrator) {
                let rows = context.query(
                    "SELECT count(*) FROM tenant_accounts WHERE active = 1 AND administrator = 1",
                    &[],
                )?;
                let Some([count]) = rows.rows.first().map(Vec::as_slice) else {
                    return Err(Error::Invalid("tenant administrator count is missing"));
                };
                if number(count)? <= 1 {
                    return Ok(MutationResult::Rejected(Change::LastAdministrator));
                }
            }
        }
        let incarnation = previous.as_ref().map_or(1, |account| {
            account.incarnation + u64::from(!account.active && input.active)
        });
        if version == MAX_VERSION || incarnation > MAX_VERSION {
            return Err(Error::Invalid("tenant account revision limit reached"));
        }
        let current = Account {
            actor: input.account,
            active: input.active,
            administrator: input.administrator,
            version: version + 1,
            incarnation,
        };
        context.query("INSERT INTO tenant_accounts(actor, active, administrator, version, incarnation) VALUES (?, ?, ?, ?, ?) ON CONFLICT(actor) DO UPDATE SET active=excluded.active, administrator=excluded.administrator, version=excluded.version, incarnation=excluded.incarnation", &[
            SqlValue::Blob(current.actor.as_bytes().to_vec()), SqlValue::Integer(i64::from(current.active)),
            SqlValue::Integer(i64::from(current.administrator)), SqlValue::Integer(current.version as i64),
            SqlValue::Integer(current.incarnation as i64),
        ])?;
        advance(
            context,
            input.actor,
            Action::AccountChanged {
                account: current.clone(),
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(current)))
    }
}

pub(crate) struct Get;
impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = Caller;
    type Output = Option<Tenant>;

    fn execute(context: &mut Transaction<'_>, _: Self::Input) -> Result<Self::Output> {
        record(context)
    }
}

pub(crate) struct GetAccount;
impl Read for GetAccount {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 2;
    type Input = AccountKey;
    type Output = Option<Account>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        account(context, input.account)
    }
}

pub(crate) struct GetEligibility;
impl Read for GetEligibility {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 5;
    type Input = Caller;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: Caller) -> Result<Self::Output> {
        Ok(availability::required(context)?.enabled
            && account(context, input.actor)?.is_some_and(|account| account.active))
    }
}

pub(crate) struct ListAudit;
impl Read for ListAudit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 3;
    type Input = AuditQuery;
    type Output = AuditPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        if input.after.is_some_and(|revision| revision > MAX_VERSION) {
            return Err(Error::Invalid("tenant audit cursor is invalid"));
        }
        let after = input
            .after
            .map(|revision| format!("{EVENTS}{revision:016x}"));
        let mut items: Vec<Event> = context
            .documents_after(EVENTS, after.as_deref(), 51)?
            .into_iter()
            .map(|(_, event)| event)
            .collect();
        let more = items.len() > 50;
        items.truncate(50);
        let next = if more {
            items.last().map(|event| event.revision)
        } else {
            None
        };
        Ok(AuditPage { items, next })
    }
}

pub(in crate::cells) fn initialize(
    context: &Transaction<'_>,
    id: Uuid,
    create: bool,
) -> Result<()> {
    valid_actor(id)?;
    let exists = context.query(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='tenant_identity'",
        &[],
    )?;
    if exists.rows.is_empty() {
        if !create {
            return Err(Error::NotInitialized);
        }
        context.install_schema(include_str!("schema.sql"))?;
        context.query(
            "INSERT INTO tenant_identity(singleton, id, format) VALUES (1, ?, 1)",
            &[SqlValue::Blob(id.as_bytes().to_vec())],
        )?;
    }
    let rows = context.query(
        "SELECT id, format FROM tenant_identity WHERE singleton=1",
        &[],
    )?;
    let Some([SqlValue::Blob(stored), format]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("tenant identity is missing"));
    };
    if Uuid::from_slice(stored).map_err(Error::sdk)? != id {
        return Err(Error::Invalid(
            "tenant identity does not match its native target",
        ));
    }
    if number(format)? != 1 {
        return Err(Error::SchemaUnavailable);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
