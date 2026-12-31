use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Error, Result,
    application::{
        Mutation, MutationResult, Read, SqlValue, Transaction, invoke_mutation, invoke_read,
    },
};

pub(in crate::cells) const CLASS: &str = "PackageRegistryCatalog";
pub(in crate::cells) const NAMESPACE: &str = "PACKAGE_REGISTRY_CATALOG";
const SCHEMA_FORMAT: i64 = 1;
const MAX_VERSION: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RouteState {
    Reserved,
    Active,
    Retiring,
    Retired,
}

impl RouteState {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "reserved" => Ok(Self::Reserved),
            "active" => Ok(Self::Active),
            "retiring" => Ok(Self::Retiring),
            "retired" => Ok(Self::Retired),
            _ => Err(Error::Invalid("package registry route state is invalid")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryRoute {
    pub owner: String,
    pub slug: String,
    pub registry_id: Uuid,
    pub ecosystem: String,
    pub state: RouteState,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReserveRegistryInput {
    pub owner: String,
    pub slug: String,
    pub registry_id: Uuid,
    pub ecosystem: String,
    pub creation_request_id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum ReserveOutcome {
    Reserved(RegistryRoute),
    Conflict,
}

pub(crate) struct ReserveRegistry;

impl Mutation for ReserveRegistry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = ReserveRegistryInput;
    type Output = ReserveOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.owner.is_empty()
            || input.slug.is_empty()
            || input.ecosystem.is_empty()
            || input.registry_id.is_nil()
            || input.creation_request_id.is_nil()
        {
            return Err(Error::Invalid("invalid package registry reservation input"));
        }
        let existing = load_route_by_owner_slug(context, &input.owner, &input.slug)?;
        if let Some((route, existing_req, _)) = existing {
            if existing_req == input.creation_request_id
                && route.ecosystem == input.ecosystem
                && matches!(route.state, RouteState::Reserved | RouteState::Active)
            {
                return Ok(MutationResult::Success(ReserveOutcome::Reserved(route)));
            }
            if route.state != RouteState::Retired {
                return Ok(MutationResult::Rejected(ReserveOutcome::Conflict));
            }
            let by_id = context.query(
                "SELECT 1 FROM package_registry_routes WHERE registry_id = ?",
                &[SqlValue::Blob(input.registry_id.as_bytes().to_vec())],
            )?;
            if !by_id.rows.is_empty() {
                return Ok(MutationResult::Rejected(ReserveOutcome::Conflict));
            }
            let now = now_u64(context.now_ms())?;
            context.query(
                "UPDATE package_registry_routes
                 SET registry_id = ?, ecosystem = ?, state = 'reserved',
                     creation_request_id = ?, retirement_request_id = NULL,
                     created_at_ms = ?, updated_at_ms = ?
                 WHERE owner = ? AND slug = ?",
                &[
                    SqlValue::Blob(input.registry_id.as_bytes().to_vec()),
                    SqlValue::Text(input.ecosystem.clone()),
                    SqlValue::Blob(input.creation_request_id.as_bytes().to_vec()),
                    SqlValue::Integer(now as i64),
                    SqlValue::Integer(now as i64),
                    SqlValue::Text(input.owner.clone()),
                    SqlValue::Text(input.slug.clone()),
                ],
            )?;
            advance(context)?;
            let route = RegistryRoute {
                owner: input.owner,
                slug: input.slug,
                registry_id: input.registry_id,
                ecosystem: input.ecosystem,
                state: RouteState::Reserved,
                created_at_ms: now,
                updated_at_ms: now,
            };
            return Ok(MutationResult::Success(ReserveOutcome::Reserved(route)));
        }
        let by_id = context.query(
            "SELECT 1 FROM package_registry_routes WHERE registry_id = ?",
            &[SqlValue::Blob(input.registry_id.as_bytes().to_vec())],
        )?;
        if !by_id.rows.is_empty() {
            return Ok(MutationResult::Rejected(ReserveOutcome::Conflict));
        }
        let now = now_u64(context.now_ms())?;
        context.query(
            "INSERT INTO package_registry_routes
             (owner, slug, registry_id, ecosystem, state, creation_request_id, retirement_request_id, created_at_ms, updated_at_ms)
             VALUES (?, ?, ?, ?, 'reserved', ?, NULL, ?, ?)",
            &[
                SqlValue::Text(input.owner.clone()),
                SqlValue::Text(input.slug.clone()),
                SqlValue::Blob(input.registry_id.as_bytes().to_vec()),
                SqlValue::Text(input.ecosystem.clone()),
                SqlValue::Blob(input.creation_request_id.as_bytes().to_vec()),
                SqlValue::Integer(now as i64),
                SqlValue::Integer(now as i64),
            ],
        )?;
        advance(context)?;
        Ok(MutationResult::Success(ReserveOutcome::Reserved(
            RegistryRoute {
                owner: input.owner,
                slug: input.slug,
                registry_id: input.registry_id,
                ecosystem: input.ecosystem,
                state: RouteState::Reserved,
                created_at_ms: now,
                updated_at_ms: now,
            },
        )))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivateRegistryInput {
    pub owner: String,
    pub slug: String,
    pub registry_id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum RouteTransitionOutcome {
    Updated(RegistryRoute),
    NotFound,
    Conflict,
}

pub(crate) struct ActivateRegistry;

impl Mutation for ActivateRegistry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 2;
    type Input = ActivateRegistryInput;
    type Output = RouteTransitionOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let Some((route, _, _)) = load_route_by_owner_slug(context, &input.owner, &input.slug)?
        else {
            return Ok(MutationResult::Rejected(RouteTransitionOutcome::NotFound));
        };
        if route.registry_id != input.registry_id {
            return Ok(MutationResult::Rejected(RouteTransitionOutcome::Conflict));
        }
        if route.state == RouteState::Active {
            return Ok(MutationResult::Success(RouteTransitionOutcome::Updated(
                route,
            )));
        }
        if route.state != RouteState::Reserved {
            return Ok(MutationResult::Rejected(RouteTransitionOutcome::Conflict));
        }
        let now = now_u64(context.now_ms())?;
        context.query(
            "UPDATE package_registry_routes
             SET state = 'active', updated_at_ms = ?
             WHERE owner = ? AND slug = ? AND registry_id = ? AND state = 'reserved'",
            &[
                SqlValue::Integer(now as i64),
                SqlValue::Text(input.owner),
                SqlValue::Text(input.slug),
                SqlValue::Blob(input.registry_id.as_bytes().to_vec()),
            ],
        )?;
        advance(context)?;
        Ok(MutationResult::Success(RouteTransitionOutcome::Updated(
            RegistryRoute {
                state: RouteState::Active,
                updated_at_ms: now,
                ..route
            },
        )))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetireRouteInput {
    pub registry_id: Uuid,
    pub retirement_request_id: Uuid,
}

pub(crate) struct BeginRetireRegistry;

impl Mutation for BeginRetireRegistry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 3;
    type Input = RetireRouteInput;
    type Output = RouteTransitionOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.registry_id.is_nil() || input.retirement_request_id.is_nil() {
            return Err(Error::Invalid("invalid package registry retirement input"));
        }
        let Some((route, _, existing_retire)) = load_route_by_id(context, input.registry_id)?
        else {
            return Ok(MutationResult::Rejected(RouteTransitionOutcome::NotFound));
        };
        match route.state {
            RouteState::Active | RouteState::Reserved => {
                let now = now_u64(context.now_ms())?;
                context.query(
                    "UPDATE package_registry_routes
                     SET state = 'retiring', retirement_request_id = ?, updated_at_ms = ?
                     WHERE registry_id = ?",
                    &[
                        SqlValue::Blob(input.retirement_request_id.as_bytes().to_vec()),
                        SqlValue::Integer(now as i64),
                        SqlValue::Blob(input.registry_id.as_bytes().to_vec()),
                    ],
                )?;
                advance(context)?;
                Ok(MutationResult::Success(RouteTransitionOutcome::Updated(
                    RegistryRoute {
                        state: RouteState::Retiring,
                        updated_at_ms: now,
                        ..route
                    },
                )))
            }
            RouteState::Retiring if existing_retire == Some(input.retirement_request_id) => Ok(
                MutationResult::Success(RouteTransitionOutcome::Updated(route)),
            ),
            RouteState::Retired | RouteState::Retiring => {
                Ok(MutationResult::Rejected(RouteTransitionOutcome::Conflict))
            }
        }
    }
}

pub(crate) struct FinishRetireRegistry;

impl Mutation for FinishRetireRegistry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 4;
    type Input = RetireRouteInput;
    type Output = RouteTransitionOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.registry_id.is_nil() || input.retirement_request_id.is_nil() {
            return Err(Error::Invalid("invalid package registry retirement input"));
        }
        let Some((route, _, existing_retire)) = load_route_by_id(context, input.registry_id)?
        else {
            return Ok(MutationResult::Rejected(RouteTransitionOutcome::NotFound));
        };
        if route.state == RouteState::Retired
            && existing_retire == Some(input.retirement_request_id)
        {
            return Ok(MutationResult::Success(RouteTransitionOutcome::Updated(
                route,
            )));
        }
        if route.state != RouteState::Retiring {
            return Ok(MutationResult::Rejected(RouteTransitionOutcome::Conflict));
        }
        let now = now_u64(context.now_ms())?;
        context.query(
            "UPDATE package_registry_routes
             SET state = 'retired', updated_at_ms = ?
             WHERE registry_id = ? AND state = 'retiring'",
            &[
                SqlValue::Integer(now as i64),
                SqlValue::Blob(input.registry_id.as_bytes().to_vec()),
            ],
        )?;
        context.query(
            "DELETE FROM package_registry_retention WHERE registry_id = ?",
            &[SqlValue::Blob(input.registry_id.as_bytes().to_vec())],
        )?;
        advance(context)?;
        Ok(MutationResult::Success(RouteTransitionOutcome::Updated(
            RegistryRoute {
                state: RouteState::Retired,
                updated_at_ms: now,
                ..route
            },
        )))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolveRegistryInput {
    pub owner: String,
    pub slug: String,
}

pub(crate) struct ResolveRegistry;

impl Read for ResolveRegistry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 5;
    type Input = ResolveRegistryInput;
    type Output = Option<RegistryRoute>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some((route, _, _)) = load_route_by_owner_slug(context, &input.owner, &input.slug)?
        else {
            return Ok(None);
        };
        Ok((route.state == RouteState::Active).then_some(route))
    }
}

pub(crate) struct GetRegistryRoute;

impl Read for GetRegistryRoute {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6;
    type Input = Uuid;
    type Output = Option<RegistryRoute>;

    fn execute(context: &mut Transaction<'_>, registry_id: Uuid) -> Result<Self::Output> {
        if registry_id.is_nil() {
            return Err(Error::Invalid("registry ID is invalid"));
        }
        let Some((route, _, _)) = load_route_by_id(context, registry_id)? else {
            return Ok(None);
        };
        Ok((route.state == RouteState::Active).then_some(route))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListOwnerRegistriesInput {
    pub owner: String,
    pub after_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecosystem: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    pub limit: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListOwnerRegistriesOutput {
    pub items: Vec<RegistryRoute>,
    pub next_slug: Option<String>,
}

pub(crate) struct ListOwnerRegistries;

impl Read for ListOwnerRegistries {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 7;
    type Input = ListOwnerRegistriesInput;
    type Output = ListOwnerRegistriesOutput;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let limit = input.limit.clamp(1, 100);
        let fetch = limit + 1;
        // Slugs contain only lowercase ASCII, digits, hyphens and underscores.
        // A binary range keeps '_' literal and lets both indexes seek directly.
        let upper = format!("{}~", input.prefix);
        let (operator, lower) = match input.after_slug {
            Some(after) if after >= input.prefix => (">", after),
            _ => (">=", input.prefix),
        };
        let mut params = vec![
            SqlValue::Text(input.owner),
            SqlValue::Text(lower),
            SqlValue::Text(upper),
        ];
        let filter = if let Some(ecosystem) = input.ecosystem {
            params.push(SqlValue::Text(ecosystem));
            "AND ecosystem = ?"
        } else {
            ""
        };
        params.push(SqlValue::Integer(fetch as i64));
        let rows = context.query(
            &format!(
                "SELECT owner, slug, registry_id, ecosystem, state, created_at_ms, updated_at_ms
                 FROM package_registry_routes
                 WHERE owner = ? AND state = 'active'
                   AND slug {operator} ? AND slug < ? {filter}
                 ORDER BY slug LIMIT ?"
            ),
            &params,
        )?;
        let mut items = Vec::with_capacity(rows.rows.len().min(limit));
        let mut has_more = false;
        for (idx, row) in rows.rows.into_iter().enumerate() {
            if idx == limit {
                has_more = true;
                break;
            }
            items.push(decode_route_row(&row)?);
        }
        let next_slug = if has_more {
            items.last().map(|route| route.slug.clone())
        } else {
            None
        };
        Ok(ListOwnerRegistriesOutput { items, next_slug })
    }
}

// Enroll existing and new OCI registries once. Waiting for another push
// to schedule cleanup would strand the last abandoned upload indefinitely.
const OCI_CLEANUP_SQL: &str = "
INSERT OR IGNORE INTO package_registry_retention(registry_id, due_at_ms)
SELECT registry_id, 0 FROM package_registry_routes WHERE ecosystem = 'oci' AND state = 'active';

CREATE TRIGGER enroll_oci_cleanup AFTER UPDATE OF state ON package_registry_routes
WHEN NEW.ecosystem = 'oci' AND NEW.state = 'active' BEGIN
    INSERT OR IGNORE INTO package_registry_retention VALUES (NEW.registry_id, 0);
END;
";

/// Registries with retention rules and when the sweep next applies them.
/// Saving rules enrolls a registry before storing them, so every registry
/// with rules is enrolled; enrollment ends only when the registry retires.
const RETENTION_TABLE_SQL: &str = "
CREATE TABLE IF NOT EXISTS package_registry_retention (
    registry_id BLOB PRIMARY KEY CHECK (length(registry_id) = 16),
    due_at_ms INTEGER NOT NULL CHECK (due_at_ms >= 0)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS package_registry_retention_due
ON package_registry_retention(due_at_ms);
";
const RETENTION_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

/// Enrolls a registry for retention, due at the next sweep.
pub(crate) struct ScheduleRetention;

impl Mutation for ScheduleRetention {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 8;
    type Input = Uuid;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, registry_id: Uuid) -> Result<MutationResult<()>> {
        if registry_id.is_nil() {
            return Err(Error::Invalid("package registry ID is invalid"));
        }
        let now = now_u64(context.now_ms())?;
        context.query(
            "INSERT INTO package_registry_retention(registry_id, due_at_ms) VALUES (?, ?)
             ON CONFLICT(registry_id) DO UPDATE SET due_at_ms = excluded.due_at_ms",
            &[
                SqlValue::Blob(registry_id.as_bytes().to_vec()),
                SqlValue::Integer(now as i64),
            ],
        )?;
        advance(context)?;
        Ok(MutationResult::Success(()))
    }
}

/// Hands out registries whose retention is due and moves each one's next
/// run a day ahead, so replicas sweeping together never repeat a registry.
pub(crate) struct ClaimDueRetention;

impl Mutation for ClaimDueRetention {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 9;
    type Input = usize;
    type Output = Vec<Uuid>;

    fn execute(context: &mut Transaction<'_>, limit: usize) -> Result<MutationResult<Vec<Uuid>>> {
        let now = now_u64(context.now_ms())?;
        let rows = context.query(
            "SELECT registry_id FROM package_registry_retention
             WHERE due_at_ms <= ?
             ORDER BY due_at_ms ASC, registry_id ASC
             LIMIT ?",
            &[
                SqlValue::Integer(now as i64),
                SqlValue::Integer(limit.clamp(1, 100) as i64),
            ],
        )?;
        let mut claimed = Vec::with_capacity(rows.rows.len());
        for row in rows.rows {
            let [SqlValue::Blob(id)] = row.as_slice() else {
                return Err(Error::Invalid("package registry retention row is invalid"));
            };
            context.query(
                "UPDATE package_registry_retention SET due_at_ms = ? WHERE registry_id = ?",
                &[
                    SqlValue::Integer((now + RETENTION_INTERVAL_MS) as i64),
                    SqlValue::Blob(id.clone()),
                ],
            )?;
            claimed.push(
                Uuid::from_slice(id)
                    .map_err(|_| Error::Invalid("package registry retention row is invalid"))?,
            );
        }
        if !claimed.is_empty() {
            advance(context)?;
        }
        Ok(MutationResult::Success(claimed))
    }
}

/// When the earliest enrolled registry falls due, if any is enrolled.
pub(crate) struct NextRetentionDue;

impl Read for NextRetentionDue {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 10;
    type Input = ();
    type Output = Option<u64>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Option<u64>> {
        let rows = context.query("SELECT MIN(due_at_ms) FROM package_registry_retention", &[])?;
        match rows.rows.first().map(Vec::as_slice) {
            Some([SqlValue::Integer(due)]) => Ok(Some(now_u64(*due)?)),
            _ => Ok(None),
        }
    }
}

pub(in crate::cells) fn initialize(context: &Transaction<'_>, create: bool) -> Result<()> {
    let tables = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'package_registry_catalog_identity'",
        &[],
    )?;
    if tables.rows.is_empty() {
        if !create {
            return Err(Error::NotInitialized);
        }
        context.install_schema(include_str!("package_registry_catalog/schema.sql"))?;
        context.install_schema(OCI_CLEANUP_SQL)?;
        context.query(
            "INSERT INTO package_registry_catalog_identity(singleton, format, app_revision) VALUES (1, ?, 0)",
            &[SqlValue::Integer(SCHEMA_FORMAT)],
        )?;
        return Ok(());
    }
    let rows = context.query(
        "SELECT format FROM package_registry_catalog_identity WHERE singleton = 1",
        &[],
    )?;
    match rows.rows.first().map(Vec::as_slice) {
        Some([SqlValue::Integer(format)]) if *format == SCHEMA_FORMAT => {}
        _ => {
            return Err(Error::Invalid(
                "package registry catalog identity disagrees with expected schema",
            ));
        }
    }
    let ecosystem_index = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'package_registry_routes_by_ecosystem'",
        &[],
    )?;
    if ecosystem_index.rows.is_empty() {
        context.install_schema(
            "CREATE INDEX IF NOT EXISTS package_registry_routes_by_ecosystem
ON package_registry_routes(owner, state, ecosystem, slug);",
        )?;
    }
    let retention_table = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'package_registry_retention'",
        &[],
    )?;
    if retention_table.rows.is_empty() {
        context.install_schema(RETENTION_TABLE_SQL)?;
    }
    if context
        .query(
            "SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = 'enroll_oci_cleanup'",
            &[],
        )?
        .rows
        .is_empty()
    {
        context.install_schema(OCI_CLEANUP_SQL)?;
    }
    Ok(())
}

pub(in crate::cells) fn dispatch_read(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<Value> {
    match operation {
        ResolveRegistry::ID => invoke_read::<ResolveRegistry>(context, input),
        GetRegistryRoute::ID => invoke_read::<GetRegistryRoute>(context, input),
        ListOwnerRegistries::ID => invoke_read::<ListOwnerRegistries>(context, input),
        NextRetentionDue::ID => invoke_read::<NextRetentionDue>(context, input),
        _ => Err(Error::Invalid("unknown package registry catalog query")),
    }
}

pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    match operation {
        ReserveRegistry::ID => invoke_mutation::<ReserveRegistry>(context, input),
        ActivateRegistry::ID => invoke_mutation::<ActivateRegistry>(context, input),
        BeginRetireRegistry::ID => invoke_mutation::<BeginRetireRegistry>(context, input),
        FinishRetireRegistry::ID => invoke_mutation::<FinishRetireRegistry>(context, input),
        ScheduleRetention::ID => invoke_mutation::<ScheduleRetention>(context, input),
        ClaimDueRetention::ID => invoke_mutation::<ClaimDueRetention>(context, input),
        _ => Err(Error::Invalid("unknown package registry catalog command")),
    }
}

fn load_route_by_owner_slug(
    context: &Transaction<'_>,
    owner: &str,
    slug: &str,
) -> Result<Option<(RegistryRoute, Uuid, Option<Uuid>)>> {
    let rows = context.query(
        "SELECT owner, slug, registry_id, ecosystem, state, created_at_ms, updated_at_ms, creation_request_id, retirement_request_id
         FROM package_registry_routes
         WHERE owner = ? AND slug = ?",
        &[
            SqlValue::Text(owner.to_owned()),
            SqlValue::Text(slug.to_owned()),
        ],
    )?;
    rows.rows
        .first()
        .map(|row| decode_full_route_row(row))
        .transpose()
}

fn load_route_by_id(
    context: &Transaction<'_>,
    registry_id: Uuid,
) -> Result<Option<(RegistryRoute, Uuid, Option<Uuid>)>> {
    let rows = context.query(
        "SELECT owner, slug, registry_id, ecosystem, state, created_at_ms, updated_at_ms, creation_request_id, retirement_request_id
         FROM package_registry_routes
         WHERE registry_id = ?",
        &[SqlValue::Blob(registry_id.as_bytes().to_vec())],
    )?;
    rows.rows
        .first()
        .map(|row| decode_full_route_row(row))
        .transpose()
}

fn decode_route_row(row: &[SqlValue]) -> Result<RegistryRoute> {
    let [
        SqlValue::Text(owner),
        SqlValue::Text(slug),
        SqlValue::Blob(registry_id),
        SqlValue::Text(ecosystem),
        SqlValue::Text(state),
        SqlValue::Integer(created_at_ms),
        SqlValue::Integer(updated_at_ms),
    ] = row
    else {
        return Err(Error::Invalid("package registry route row is invalid"));
    };
    Ok(RegistryRoute {
        owner: owner.clone(),
        slug: slug.clone(),
        registry_id: Uuid::from_slice(registry_id).map_err(Error::sdk)?,
        ecosystem: ecosystem.clone(),
        state: RouteState::parse(state)?,
        created_at_ms: u64::try_from(*created_at_ms)
            .map_err(|_| Error::Invalid("route timestamp is negative"))?,
        updated_at_ms: u64::try_from(*updated_at_ms)
            .map_err(|_| Error::Invalid("route timestamp is negative"))?,
    })
}

fn decode_full_route_row(row: &[SqlValue]) -> Result<(RegistryRoute, Uuid, Option<Uuid>)> {
    let [
        owner,
        slug,
        registry_id,
        ecosystem,
        state,
        created_at_ms,
        updated_at_ms,
        SqlValue::Blob(creation_request_id),
        retirement_request_id,
    ] = row
    else {
        return Err(Error::Invalid("package registry route row is invalid"));
    };
    let route = decode_route_row(&[
        owner.clone(),
        slug.clone(),
        registry_id.clone(),
        ecosystem.clone(),
        state.clone(),
        created_at_ms.clone(),
        updated_at_ms.clone(),
    ])?;
    let creation_req = Uuid::from_slice(creation_request_id).map_err(Error::sdk)?;
    let retirement_req = match retirement_request_id {
        SqlValue::Null => None,
        SqlValue::Blob(bytes) => Some(Uuid::from_slice(bytes).map_err(Error::sdk)?),
        _ => return Err(Error::Invalid("retirement request ID is invalid")),
    };
    Ok((route, creation_req, retirement_req))
}

fn advance(context: &Transaction<'_>) -> Result<()> {
    let rows = context.query(
        "SELECT app_revision FROM package_registry_catalog_identity WHERE singleton = 1",
        &[],
    )?;
    let Some([SqlValue::Integer(current)]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("package registry catalog revision missing"));
    };
    let next = u64::try_from(*current)
        .ok()
        .and_then(|v| v.checked_add(1))
        .filter(|v| *v <= MAX_VERSION)
        .ok_or(Error::Invalid(
            "package registry catalog revision exhausted",
        ))?;
    context.query(
        "UPDATE package_registry_catalog_identity SET app_revision = ? WHERE singleton = 1",
        &[SqlValue::Integer(next as i64)],
    )?;
    Ok(())
}

fn now_u64(now_ms: i64) -> Result<u64> {
    u64::try_from(now_ms).map_err(|_| Error::Invalid("system clock is negative"))
}
