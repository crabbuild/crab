use super::*;
use crate::auth::connections::TestEvidence;
use serde_json::Value;

const STATES: &str = "tenant/v1/connection-qualification/";
const TESTS: &str = "tenant/v1/connection-tests/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    format: u32,
    tenant: Uuid,
    connection: Uuid,
    pub(super) version: u64,
    pub(super) tested: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Status {
    pub tenant: Uuid,
    pub connection: Uuid,
    pub version: u64,
    pub draft_version: u64,
    pub tested: Option<Uuid>,
    pub tested_draft_version: Option<u64>,
    pub matches_current: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestCandidate {
    pub tenant: Uuid,
    pub draft: Draft,
    pub qualification_version: u64,
    pub operator_version: u64,
    pub operator_incarnation: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordTestInput {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub expected_draft_version: u64,
    pub expected_operator_version: u64,
    pub expected_operator_incarnation: u64,
    pub test: Uuid,
    pub evidence: TestEvidence,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestReceipt {
    pub id: Uuid,
    pub tenant: Uuid,
    pub draft: Draft,
    pub evidence: TestEvidence,
    pub actor: Uuid,
    pub reason: String,
    pub created_at_ms: u64,
    pub expected_version: u64,
    pub expected_operator_version: u64,
    pub expected_operator_incarnation: u64,
    pub status: Status,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Status),
    Conflict,
    UnknownConnection,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestKey {
    pub actor: Uuid,
    pub connection: Uuid,
    pub test: Uuid,
}

fn tenant_id(context: &Transaction<'_>) -> Result<Uuid> {
    Ok(record(context)?.ok_or(Error::NotInitialized)?.id)
}

pub(super) fn load(context: &Transaction<'_>, connection: Uuid) -> Result<State> {
    valid_actor(connection)?;
    let tenant = tenant_id(context)?;
    let saved: Option<State> = context.document(&format!("{STATES}{connection}"))?;
    match saved {
        Some(state)
            if state.format == 1
                && state.tenant == tenant
                && state.connection == connection
                && (1..=MAX_VERSION).contains(&state.version)
                && state.tested.is_none_or(|test| !test.is_nil()) =>
        {
            if let Some(test) = state.tested {
                let tested = receipt(context, connection, test)?.ok_or(Error::Invalid(
                    "Tenant connection qualification test is missing",
                ))?;
                if tested.status.version > state.version {
                    return Err(Error::Invalid(
                        "Tenant connection qualification revision differs",
                    ));
                }
            }
            Ok(state)
        }
        Some(_) => Err(Error::Invalid(
            "Tenant connection qualification is malformed",
        )),
        None => Ok(State {
            format: 1,
            tenant,
            connection,
            version: 0,
            tested: None,
        }),
    }
}

fn reason(value: &str) -> Result<()> {
    if !crate::catalog::identity::valid_reason(value) {
        return Err(Error::Invalid("Tenant connection test reason is invalid"));
    }
    Ok(())
}

fn evidence(value: &TestEvidence, connection: Uuid) -> Result<()> {
    if !matches!(value.client, ClientConfig::Oidc { .. }) {
        return Err(Error::Invalid("Tenant connection tests require OIDC"));
    }
    value.validate(connection).map_err(Error::Invalid)
}

pub(super) fn receipt(
    context: &Transaction<'_>,
    connection: Uuid,
    test: Uuid,
) -> Result<Option<TestReceipt>> {
    valid_actor(connection)?;
    valid_actor(test)?;
    let Some(receipt) = context.document::<TestReceipt>(&format!("{TESTS}{connection}/{test}"))?
    else {
        return Ok(None);
    };
    let status = &receipt.status;
    if receipt.id != test
        || receipt.tenant != tenant_id(context)?
        || receipt.draft.id != connection
        || !(1..=MAX_VERSION).contains(&receipt.draft.version)
        || receipt.actor.is_nil()
        || receipt.expected_version >= MAX_VERSION
        || !(1..=MAX_VERSION).contains(&receipt.expected_operator_version)
        || !(1..=MAX_VERSION).contains(&receipt.expected_operator_incarnation)
        || status.tenant != receipt.tenant
        || status.connection != connection
        || status.version != receipt.expected_version + 1
        || status.draft_version != receipt.draft.version
        || status.tested != Some(test)
        || status.tested_draft_version != Some(receipt.draft.version)
        || !status.matches_current
        || receipt.evidence.client != receipt.draft.client
    {
        return Err(Error::Invalid(
            "Tenant connection test receipt is malformed",
        ));
    }
    validate_draft(&receipt.draft.name, &receipt.draft.client).map_err(Error::Invalid)?;
    reason(&receipt.reason)?;
    evidence(&receipt.evidence, connection)?;
    Ok(Some(receipt))
}

fn status(context: &Transaction<'_>, draft: &Draft, state: &State) -> Result<Status> {
    let tested = state
        .tested
        .map(|test| {
            receipt(context, draft.id, test)?.ok_or(Error::Invalid(
                "Tenant connection qualification test is missing",
            ))
        })
        .transpose()?;
    if tested
        .as_ref()
        .is_some_and(|test| test.status.version > state.version)
    {
        return Err(Error::Invalid(
            "Tenant connection qualification revision differs",
        ));
    }
    Ok(Status {
        tenant: state.tenant,
        connection: draft.id,
        version: state.version,
        draft_version: draft.version,
        tested: state.tested,
        tested_draft_version: tested.as_ref().map(|test| test.draft.version),
        matches_current: tested.is_some_and(|test| test.draft.client == draft.client),
    })
}

pub(super) fn configuration_changed(context: &Transaction<'_>, connection: Uuid) -> Result<()> {
    let mut state = load(context, connection)?;
    if state.version == MAX_VERSION {
        return Err(Error::Invalid(
            "Tenant connection qualification revision limit reached",
        ));
    }
    state.version += 1;
    state.tested = None;
    super::runtime::configuration_changed(context, connection)?;
    context.put_document(&format!("{STATES}{connection}"), &state)
}

pub(super) fn advance_version(context: &Transaction<'_>, connection: Uuid) -> Result<()> {
    let mut state = load(context, connection)?;
    if state.version == MAX_VERSION {
        return Err(Error::Invalid(
            "Tenant qualification revision limit reached",
        ));
    }
    state.version += 1;
    context.put_document(&format!("{STATES}{connection}"), &state)
}

// Called before transport receipt lookup, not only inside the mutation body.
// Removing and reapproving an administrator must not revive a captured test.
pub(in crate::cells::tenant) fn authorize(context: &Transaction<'_>, input: &Value) -> Result<()> {
    let input: RecordTestInput = serde_json::from_value(input.clone())?;
    if !account(context, input.actor)?.is_some_and(|account| {
        account.active
            && account.administrator
            && account.version == input.expected_operator_version
            && account.incarnation == input.expected_operator_incarnation
    }) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}

pub(crate) struct GetTestCandidate;
impl Read for GetTestCandidate {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 7;
    type Input = DraftKey;
    type Output = Option<TestCandidate>;
    fn execute(context: &mut Transaction<'_>, input: DraftKey) -> Result<Self::Output> {
        let Some(draft) = draft(context, input.connection)? else {
            return Ok(None);
        };
        let state = load(context, input.connection)?;
        let operator = account(context, input.actor)?.ok_or(Error::AccessDenied)?;
        Ok(Some(TestCandidate {
            tenant: state.tenant,
            draft,
            qualification_version: state.version,
            operator_version: operator.version,
            operator_incarnation: operator.incarnation,
        }))
    }
}

pub(crate) struct GetStatus;
impl Read for GetStatus {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 8;
    type Input = DraftKey;
    type Output = Option<Status>;
    fn execute(context: &mut Transaction<'_>, input: DraftKey) -> Result<Self::Output> {
        draft(context, input.connection)?
            .map(|draft| status(context, &draft, &load(context, input.connection)?))
            .transpose()
    }
}

pub(crate) struct GetTestReceipt;
impl Read for GetTestReceipt {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 9;
    type Input = TestKey;
    type Output = Option<TestReceipt>;
    fn execute(context: &mut Transaction<'_>, input: TestKey) -> Result<Self::Output> {
        receipt(context, input.connection, input.test)
    }
}

pub(crate) struct RecordTest;
impl Mutation for RecordTest {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 5;
    type Input = RecordTestInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        valid_actor(input.test)?;
        reason(&input.reason)?;
        evidence(&input.evidence, input.connection)?;
        if let Some(saved) = receipt(context, input.connection, input.test)? {
            return Ok(
                if saved.actor == input.actor
                    && saved.reason == input.reason
                    && saved.expected_version == input.expected_version
                    && saved.draft.version == input.expected_draft_version
                    && saved.expected_operator_version == input.expected_operator_version
                    && saved.expected_operator_incarnation == input.expected_operator_incarnation
                    && saved.evidence == input.evidence
                {
                    MutationResult::Success(Outcome::Applied(saved.status))
                } else {
                    MutationResult::Rejected(Outcome::Conflict)
                },
            );
        }
        let Some(draft) = draft(context, input.connection)? else {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        };
        let mut state = load(context, input.connection)?;
        if state.version != input.expected_version
            || draft.version != input.expected_draft_version
            || draft.client != input.evidence.client
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if state.version == MAX_VERSION {
            return Err(Error::Invalid(
                "Tenant connection qualification revision limit reached",
            ));
        }
        state.version += 1;
        state.tested = Some(input.test);
        let status = Status {
            tenant: state.tenant,
            connection: input.connection,
            version: state.version,
            draft_version: draft.version,
            tested: Some(input.test),
            tested_draft_version: Some(draft.version),
            matches_current: true,
        };
        // The trusted private driver earns protocol evidence. This transaction
        // records it without creating an identity binding, login or runtime.
        context.put_document(
            &format!("{TESTS}{}/{}", input.connection, input.test),
            &TestReceipt {
                id: input.test,
                tenant: state.tenant,
                draft,
                evidence: input.evidence,
                actor: input.actor,
                reason: input.reason.clone(),
                created_at_ms: u64::try_from(context.now_ms())
                    .map_err(|_| Error::Invalid("Tenant clock is negative"))?,
                expected_version: input.expected_version,
                expected_operator_version: input.expected_operator_version,
                expected_operator_incarnation: input.expected_operator_incarnation,
                status: status.clone(),
            },
        )?;
        context.put_document(&format!("{STATES}{}", input.connection), &state)?;
        advance(
            context,
            input.actor,
            Action::ConnectionTested {
                connection: input.connection,
                test: input.test,
                version: state.version,
                draft_version: input.expected_draft_version,
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(status)))
    }
}

#[cfg(test)]
mod tests;
