use super::*;
use crate::auth::connections::RuntimeSnapshot;

const STATES: &str = "tenant/v1/sso-connection-runtime/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Runtime {
    format: u32,
    tenant: Uuid,
    connection: Uuid,
    generation: u64,
    active: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lifecycle {
    pub version: u64,
    pub generation: u64,
    pub tested: Option<Uuid>,
    pub active: Option<Uuid>,
}

fn load(context: &Transaction<'_>, connection: Uuid) -> Result<Runtime> {
    valid_actor(connection)?;
    let tenant = record(context)?.ok_or(Error::NotInitialized)?.id;
    let saved: Option<Runtime> = context.document(&format!("{STATES}{connection}"))?;
    match saved {
        Some(value)
            if value.format == 1
                && value.tenant == tenant
                && value.connection == connection
                && (1..=MAX_VERSION).contains(&value.generation)
                && value.active.is_none_or(|id| !id.is_nil()) =>
        {
            Ok(value)
        }
        Some(_) => Err(Error::Invalid("Tenant SSO runtime is malformed")),
        None => Ok(Runtime {
            format: 1,
            tenant,
            connection,
            generation: 0,
            active: None,
        }),
    }
}
fn lifecycle(context: &Transaction<'_>, connection: Uuid) -> Result<Lifecycle> {
    let runtime = load(context, connection)?;
    let qualification = qualification::load(context, connection)?;
    Ok(Lifecycle {
        version: qualification.version,
        generation: runtime.generation,
        tested: qualification.tested,
        active: runtime.active,
    })
}
fn changed(context: &Transaction<'_>, mut runtime: Runtime) -> Result<()> {
    if runtime.generation == MAX_VERSION {
        return Err(Error::Invalid("Tenant SSO generation limit reached"));
    }
    runtime.generation += 1;
    context.put_document(&format!("{STATES}{}", runtime.connection), &runtime)
}
pub(super) fn configuration_changed(context: &Transaction<'_>, connection: Uuid) -> Result<()> {
    let mut runtime = load(context, connection)?;
    if runtime.generation == 0 {
        return Ok(());
    }
    runtime.active = None;
    changed(context, runtime)
}
pub(in crate::cells::tenant) fn approved_test(
    context: &Transaction<'_>,
    connection: Uuid,
    test: Uuid,
) -> Result<bool> {
    let Some(draft) = draft(context, connection)? else {
        return Ok(false);
    };
    let current = qualification::load(context, connection)?;
    let runtime = load(context, connection)?;
    let Some(receipt) = qualification::receipt(context, connection, test)? else {
        return Ok(false);
    };
    Ok(
        (current.tested == Some(test) || runtime.active == Some(test))
            && receipt.draft.client == draft.client,
    )
}
pub(in crate::cells::tenant) fn snapshot(
    context: &Transaction<'_>,
    connection: Uuid,
) -> Result<Option<RuntimeSnapshot>> {
    let runtime = load(context, connection)?;
    let Some(active) = runtime.active else {
        return Ok(None);
    };
    let draft = draft(context, connection)?
        .ok_or(Error::Invalid("Active Tenant connection draft is missing"))?;
    let receipt = qualification::receipt(context, connection, active)?
        .ok_or(Error::Invalid("Active Tenant SSO receipt is missing"))?;
    let qualification = qualification::load(context, connection)?;
    if qualification.version == 0 || receipt.status.version > qualification.version {
        return Err(Error::Invalid("Active Tenant SSO qualification is missing"));
    }
    if receipt.draft.client != draft.client {
        return Err(Error::Invalid("Active Tenant SSO registration differs"));
    }
    let snapshot = RuntimeSnapshot {
        connection,
        owner: crate::cells::directory::connections::Owner::Tenant {
            tenant: runtime.tenant,
        },
        generation: runtime.generation,
        draft_version: receipt.draft.version,
        test: active,
        evidence: receipt.evidence,
    };
    snapshot.validate().map_err(Error::Invalid)?;
    Ok(Some(snapshot))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApproveInput {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub expected_draft_version: u64,
    pub expected_operator_version: u64,
    pub expected_operator_incarnation: u64,
    pub test: Uuid,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DisableInput {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub expected_operator_version: u64,
    pub expected_operator_incarnation: u64,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Lifecycle),
    Conflict,
    UnknownConnection,
    TestRequired,
}

pub(crate) struct ApproveConnection;
impl Mutation for ApproveConnection {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 7;
    type Input = ApproveInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        super::super::sso::reason(&input.reason)?;
        let Some(draft) = draft(context, input.connection)? else {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        };
        let qualification = qualification::load(context, input.connection)?;
        if qualification.version != input.expected_version
            || draft.version != input.expected_draft_version
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if qualification.tested != Some(input.test)
            || !approved_test(context, input.connection, input.test)?
        {
            return Ok(MutationResult::Rejected(Outcome::TestRequired));
        }
        let mut runtime = load(context, input.connection)?;
        if runtime.active != Some(input.test) {
            qualification::advance_version(context, input.connection)?;
            runtime.active = Some(input.test);
            changed(context, runtime)?;
            advance(
                context,
                input.actor,
                Action::SsoConnectionApproved {
                    connection: input.connection,
                    test: input.test,
                    reason: input.reason,
                },
            )?;
        }
        Ok(MutationResult::Success(Outcome::Applied(lifecycle(
            context,
            input.connection,
        )?)))
    }
}
pub(crate) struct DisableConnection;
impl Mutation for DisableConnection {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 8;
    type Input = DisableInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        super::super::sso::reason(&input.reason)?;
        if draft(context, input.connection)?.is_none() {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        }
        if qualification::load(context, input.connection)?.version != input.expected_version {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        qualification::advance_version(context, input.connection)?;
        let mut runtime = load(context, input.connection)?;
        runtime.active = None;
        changed(context, runtime)?;
        advance(
            context,
            input.actor,
            Action::SsoConnectionDisabled {
                connection: input.connection,
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(lifecycle(
            context,
            input.connection,
        )?)))
    }
}
pub(crate) struct GetConnectionLifecycle;
impl Read for GetConnectionLifecycle {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 11;
    type Input = DraftKey;
    type Output = Option<Lifecycle>;
    fn execute(context: &mut Transaction<'_>, input: DraftKey) -> Result<Self::Output> {
        draft(context, input.connection)?
            .map(|_| lifecycle(context, input.connection))
            .transpose()
    }
}
pub(crate) struct GetRuntime;
impl Read for GetRuntime {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 12;
    type Input = Uuid;
    type Output = Option<RuntimeSnapshot>;
    fn execute(context: &mut Transaction<'_>, input: Uuid) -> Result<Self::Output> {
        snapshot(context, input)
    }
}
