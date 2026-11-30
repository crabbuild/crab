use super::super::*;
use super::{AuditQuery, GetDraft};
use crate::auth::connections::{Draft, RuntimeSnapshot, TestEvidence};

const STATES: &str = "directory/v1/platform-connection-lifecycle/";
const TESTS: &str = "directory/v1/platform-connection-tests/";
const AUDIT: &str = "directory/v1/platform-connection-lifecycle-audit/";

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub version: u64,
    pub generation: u64,
    pub tested: Option<Uuid>,
    pub active: Option<Uuid>,
}

impl State {
    fn valid(&self) -> bool {
        (1..=MAX_VERSION).contains(&self.version)
            && self.generation <= MAX_VERSION
            && self.tested.is_none_or(|id| !id.is_nil())
            && self.active.is_none_or(|id| !id.is_nil())
            && (self.active.is_none() || (self.generation > 0 && self.tested.is_some()))
    }

    fn changed(&mut self, generation: bool) -> Result<()> {
        if self.version >= MAX_VERSION || generation && self.generation >= MAX_VERSION {
            return Err(Error::Invalid(
                "Connection lifecycle revision limit reached",
            ));
        }
        self.version += 1;
        self.generation += u64::from(generation);
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestReceipt {
    pub id: Uuid,
    pub draft: Draft,
    pub evidence: TestEvidence,
    pub actor: Uuid,
    pub reason: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Tested { test: Uuid },
    Activated { test: Uuid },
    Disabled,
    ConfigurationChanged,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub revision: u64,
    pub connection: Uuid,
    pub actor: Uuid,
    pub reason: String,
    pub action: Action,
    pub state: State,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(State),
    Conflict,
    UnknownConnection,
    TestRequired,
}

fn load(context: &Transaction<'_>, connection: Uuid) -> Result<Option<State>> {
    valid_id(connection)?;
    let state: Option<State> = context.document(&format!("{STATES}{connection}"))?;
    if state.as_ref().is_some_and(|value| !value.valid()) {
        return Err(Error::Invalid("Connection lifecycle state is malformed"));
    }
    Ok(state)
}

fn test(context: &Transaction<'_>, connection: Uuid, id: Uuid) -> Result<TestReceipt> {
    valid_id(id)?;
    let receipt: TestReceipt = context
        .document(&format!("{TESTS}{connection}/{id}"))?
        .ok_or(Error::Invalid(
            "Connection lifecycle test receipt is missing",
        ))?;
    if receipt.id != id
        || receipt.draft.id != connection
        || receipt.actor.is_nil()
        || !(1..=MAX_VERSION).contains(&receipt.draft.version)
    {
        return Err(Error::Invalid(
            "Connection lifecycle test receipt is malformed",
        ));
    }
    receipt
        .evidence
        .validate(connection)
        .map_err(Error::Invalid)?;
    if receipt.evidence.client != receipt.draft.client {
        return Err(Error::Invalid(
            "Connection lifecycle test registration differs",
        ));
    }
    Ok(receipt)
}

fn append(
    context: &mut Transaction<'_>,
    connection: Uuid,
    actor: Uuid,
    reason: &str,
    state: &State,
    action: Action,
) -> Result<()> {
    let revision = GetDirectoryRevision::execute(context, ())?;
    context.put_document(
        &format!("{AUDIT}{connection}/{revision:016x}"),
        &Event {
            revision,
            connection,
            actor,
            reason: reason.into(),
            action,
            state: state.clone(),
            created_at_ms: u64::try_from(context.now_ms())
                .map_err(|_| Error::Invalid("Directory clock is negative"))?,
        },
    )
}

fn save(
    context: &mut Transaction<'_>,
    connection: Uuid,
    actor: Uuid,
    reason: &str,
    state: &State,
    action: Action,
) -> Result<()> {
    context.put_document(&format!("{STATES}{connection}"), state)?;
    advance(context)?;
    append(context, connection, actor, reason, state, action)
}

pub(super) fn configuration_changed(
    context: &mut Transaction<'_>,
    connection: Uuid,
    actor: Uuid,
    reason: &str,
) -> Result<()> {
    let Some(mut state) = load(context, connection)? else {
        return Ok(());
    };
    state.changed(true)?;
    state.tested = None;
    state.active = None;
    context.put_document(&format!("{STATES}{connection}"), &state)?;
    // SetDraft already advances the Directory. Its revision commits this fence
    // with the replacement draft and both audit records in the same transaction.
    append(
        context,
        connection,
        actor,
        reason,
        &state,
        Action::ConfigurationChanged,
    )
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordTestInput {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub expected_draft_version: u64,
    pub test: Uuid,
    pub evidence: TestEvidence,
    pub reason: String,
}

pub(crate) struct RecordTest;
impl Mutation for RecordTest {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 44;
    type Input = RecordTestInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        validate_operator_attribution(context, input.actor, &input.reason)?;
        valid_id(input.test)?;
        input
            .evidence
            .validate(input.connection)
            .map_err(Error::Invalid)?;
        let Some(draft) = GetDraft::execute(context, input.connection)? else {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        };
        let mut state = load(context, input.connection)?.unwrap_or_default();
        if state.version != input.expected_version
            || draft.version != input.expected_draft_version
            || draft.client != input.evidence.client
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let key = format!("{TESTS}{}/{}", input.connection, input.test);
        if context.document::<TestReceipt>(&key)?.is_some() {
            let current = test(context, input.connection, input.test)?;
            return Ok(
                if current.draft == draft
                    && current.evidence == input.evidence
                    && current.actor == input.actor
                    && current.reason == input.reason
                    && state.tested == Some(input.test)
                {
                    MutationResult::Success(Outcome::Applied(state))
                } else {
                    MutationResult::Rejected(Outcome::Conflict)
                },
            );
        }
        // Only the trusted protocol test driver calls this mutation. Native
        // storage binds its result; it cannot attest that network/file IO ran.
        context.put_document(
            &key,
            &TestReceipt {
                id: input.test,
                draft,
                evidence: input.evidence,
                actor: input.actor,
                reason: input.reason.clone(),
                created_at_ms: u64::try_from(context.now_ms())
                    .map_err(|_| Error::Invalid("Directory clock is negative"))?,
            },
        )?;
        state.changed(false)?;
        state.tested = Some(input.test);
        save(
            context,
            input.connection,
            input.actor,
            &input.reason,
            &state,
            Action::Tested { test: input.test },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(state)))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivateInput {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub test: Uuid,
    pub reason: String,
}

pub(crate) struct Activate;
impl Mutation for Activate {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 45;
    type Input = ActivateInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        validate_operator_attribution(context, input.actor, &input.reason)?;
        valid_id(input.test)?;
        let Some(draft) = GetDraft::execute(context, input.connection)? else {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        };
        let mut state = load(context, input.connection)?.unwrap_or_default();
        if state.version != input.expected_version {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if state.tested != Some(input.test) {
            return Ok(MutationResult::Rejected(Outcome::TestRequired));
        }
        let tested = test(context, input.connection, input.test)?;
        if tested.draft != draft {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if let Some(application) =
            super::super::oidc_applications::Application::from_client(&draft.client)?
        {
            let reservation = super::super::oidc_applications::reserve(
                context,
                super::super::oidc_applications::Input {
                    actor: input.actor,
                    connection: input.connection,
                    owner: Owner::Platform,
                    application,
                    reason: input.reason.clone(),
                },
            )?;
            if matches!(reservation, MutationResult::Rejected(_)) {
                return Ok(MutationResult::Rejected(Outcome::Conflict));
            }
        }
        if state.active != Some(input.test) {
            state.changed(true)?;
            state.active = Some(input.test);
            save(
                context,
                input.connection,
                input.actor,
                &input.reason,
                &state,
                Action::Activated { test: input.test },
            )?;
        }
        Ok(MutationResult::Success(Outcome::Applied(state)))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DisableInput {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub reason: String,
}

pub(crate) struct Disable;
impl Mutation for Disable {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 46;
    type Input = DisableInput;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        validate_operator_attribution(context, input.actor, &input.reason)?;
        if GetDraft::execute(context, input.connection)?.is_none() {
            return Ok(MutationResult::Rejected(Outcome::UnknownConnection));
        }
        let mut state = load(context, input.connection)?.unwrap_or_default();
        if state.version != input.expected_version {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        // An explicit stop also fences a pending test when no login snapshot
        // is active. Exact command replay remains idempotent in native receipts.
        state.changed(true)?;
        state.active = None;
        save(
            context,
            input.connection,
            input.actor,
            &input.reason,
            &state,
            Action::Disabled,
        )?;
        Ok(MutationResult::Success(Outcome::Applied(state)))
    }
}

pub(crate) struct GetRuntime;
impl Read for GetRuntime {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 48;
    type Input = Uuid;
    type Output = Option<RuntimeSnapshot>;
    fn execute(context: &mut Transaction<'_>, connection: Uuid) -> Result<Self::Output> {
        let Some(draft) = GetDraft::execute(context, connection)? else {
            return Ok(None);
        };
        let Some(state) = load(context, connection)? else {
            return Ok(None);
        };
        let Some(active) = state.active else {
            return Ok(None);
        };
        let receipt = test(context, connection, active)?;
        if receipt.draft != draft {
            return Err(Error::Invalid(
                "Active connection and tested draft disagree",
            ));
        }
        let snapshot = RuntimeSnapshot {
            connection,
            owner: Owner::Platform,
            generation: state.generation,
            draft_version: draft.version,
            test: active,
            evidence: receipt.evidence,
        };
        snapshot.validate().map_err(Error::Invalid)?;
        super::super::oidc_applications::require(
            context,
            &snapshot.evidence.client,
            connection,
            Owner::Platform,
        )?;
        Ok(Some(snapshot))
    }
}

pub(crate) struct GetLifecycle;
impl Read for GetLifecycle {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 49;
    type Input = Uuid;
    type Output = Option<State>;
    fn execute(context: &mut Transaction<'_>, connection: Uuid) -> Result<Self::Output> {
        if GetDraft::execute(context, connection)?.is_none() {
            return Ok(None);
        }
        load(context, connection)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestCandidate {
    pub draft: Draft,
    pub lifecycle_version: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestKey {
    pub connection: Uuid,
    pub test: Uuid,
}

pub(crate) struct GetTestReceipt;
impl Read for GetTestReceipt {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 53;
    type Input = TestKey;
    type Output = TestReceipt;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        if GetDraft::execute(context, input.connection)?.is_none() {
            return Err(Error::Invalid("Platform connection is unavailable"));
        }
        // Historical tests remain immutable evidence after disable/replacement.
        // Activation separately checks the current draft, tested ID and CAS.
        test(context, input.connection, input.test)
    }
}

pub(crate) struct GetTestCandidate;
impl Read for GetTestCandidate {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 52;
    type Input = Uuid;
    type Output = Option<TestCandidate>;
    fn execute(context: &mut Transaction<'_>, connection: Uuid) -> Result<Self::Output> {
        let Some(draft) = GetDraft::execute(context, connection)? else {
            return Ok(None);
        };
        let lifecycle_version = load(context, connection)?.map_or(0, |state| state.version);
        Ok(Some(TestCandidate {
            draft,
            lifecycle_version,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeQuery {
    pub after: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeChoice {
    pub name: String,
    pub snapshot: RuntimeSnapshot,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimePage {
    pub items: Vec<RuntimeChoice>,
    pub next: Option<Uuid>,
}

pub(crate) struct ListRuntime;
impl Read for ListRuntime {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 51;
    type Input = RuntimeQuery;
    type Output = RuntimePage;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        if let Some(after) = input.after {
            valid_id(after)?;
        }
        let after = input.after.map(|id| format!("{STATES}{id}"));
        let mut records = context.documents_after::<State>(STATES, after.as_deref(), 51)?;
        let more = records.len() > 50;
        records.truncate(50);
        let mut items = Vec::with_capacity(records.len());
        let mut scanned = None;
        for (key, state) in records {
            let connection = key
                .strip_prefix(STATES)
                .and_then(|id| Uuid::parse_str(id).ok())
                .filter(|id| !id.is_nil() && key == format!("{STATES}{id}"))
                .ok_or(Error::Invalid(
                    "Connection lifecycle index key is malformed",
                ))?;
            if !state.valid() {
                return Err(Error::Invalid(
                    "Connection lifecycle index state is malformed",
                ));
            }
            let draft = GetDraft::execute(context, connection)?.ok_or(Error::Invalid(
                "Connection lifecycle index is missing its platform draft",
            ))?;
            if let Some(snapshot) = GetRuntime::execute(context, connection)? {
                items.push(RuntimeChoice {
                    name: draft.name,
                    snapshot,
                });
            }
            // Bound work by scanned native records, including disabled entries.
            // Their absence from choices must not trigger an unbounded skip scan.
            scanned = Some(connection);
        }
        Ok(RuntimePage {
            items,
            next: more.then_some(scanned).flatten(),
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditPage {
    pub items: Vec<Event>,
    pub next: Option<u64>,
}

pub(crate) struct ReadLifecycleAudit;
impl Read for ReadLifecycleAudit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 50;
    type Input = AuditQuery;
    type Output = AuditPage;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        valid_id(input.connection)?;
        if input.after.is_some_and(|revision| revision > MAX_VERSION) {
            return Err(Error::Invalid("Connection audit cursor is invalid"));
        }
        let prefix = format!("{AUDIT}{}/", input.connection);
        let after = input
            .after
            .map(|revision| format!("{prefix}{revision:016x}"));
        let mut records = context.documents_after::<Event>(&prefix, after.as_deref(), 51)?;
        let more = records.len() > 50;
        records.truncate(50);
        let items = records
            .into_iter()
            .map(|(key, event)| {
                if event.connection != input.connection
                    || key != format!("{prefix}{:016x}", event.revision)
                    || !event.state.valid()
                {
                    return Err(Error::Invalid(
                        "Connection lifecycle audit differs from its index",
                    ));
                }
                Ok(event)
            })
            .collect::<Result<Vec<_>>>()?;
        let next = more
            .then(|| items.last().map(|event| event.revision))
            .flatten();
        Ok(AuditPage { items, next })
    }
}

#[cfg(test)]
mod tests;
