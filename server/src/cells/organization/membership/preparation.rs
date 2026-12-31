use super::*;

const STATE: &str = "organization/membership/v1/state";
const BATCH: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum OrganizationMembershipState {
    Missing,
    Building {
        phase: Phase,
        after: Option<Uuid>,
        processed: u64,
        version: u64,
    },
    Ready,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Phase {
    Members,
    Bindings,
}

fn state(context: &Transaction<'_>) -> Result<OrganizationMembershipState> {
    Ok(context
        .document(STATE)?
        .unwrap_or(OrganizationMembershipState::Missing))
}

pub(in crate::cells::organization) fn ensure_ready(context: &Transaction<'_>) -> Result<()> {
    if state(context)? != OrganizationMembershipState::Ready {
        return Err(Error::SchemaUnavailable);
    }
    Ok(())
}

pub(in crate::cells::organization) fn initialize(context: &Transaction<'_>) -> Result<()> {
    context.install_schema(include_str!("schema.sql"))?;
    context.put_document(STATE, &OrganizationMembershipState::Ready)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    Begin,
    Step { version: u64 },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrepareInput {
    pub actor: Uuid,
    pub step: Step,
}

pub(crate) struct GetPreparation;

impl Read for GetPreparation {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 110;
    type Input = Caller;
    type Output = OrganizationMembershipState;

    fn execute(context: &mut Transaction<'_>, _: Caller) -> Result<OrganizationMembershipState> {
        state(context)
    }
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 110;
    type Input = PrepareInput;
    type Output = OrganizationMembershipState;

    fn execute(
        context: &mut Transaction<'_>,
        input: PrepareInput,
    ) -> Result<MutationResult<OrganizationMembershipState>> {
        teams::ensure_ready(context)?;
        let old = state(context)?;
        let (phase, after, processed, version) = match (&old, input.step) {
            (OrganizationMembershipState::Missing, Step::Begin) => {
                context.install_schema(include_str!("schema.sql"))?;
                let value = OrganizationMembershipState::Building {
                    phase: Phase::Members,
                    after: None,
                    processed: 0,
                    version: 1,
                };
                context.put_document(STATE, &value)?;
                return Ok(MutationResult::Success(value));
            }
            (
                OrganizationMembershipState::Building {
                    phase,
                    after,
                    processed,
                    version,
                },
                Step::Step { version: expected },
            ) if expected == *version => (*phase, *after, *processed, *version),
            _ => return Ok(MutationResult::Success(old)),
        };
        let ids = match phase {
            Phase::Members => {
                let rows = context.query("SELECT actor,active,version FROM organization_members WHERE actor>? ORDER BY actor LIMIT 8", &[blob(after.unwrap_or(Uuid::nil()))])?;
                let mut ids = Vec::new();
                for row in rows.rows {
                    let [person, active, version] = row.as_slice() else {
                        return Err(Error::Invalid("membership preparation source is invalid"));
                    };
                    let person = uuid(person)?;
                    let epoch = if uint(active)? == 1 {
                        integer(teams::membership_epoch(context, person)?)?
                    } else {
                        SqlValue::Null
                    };
                    let removed = if uint(active)? == 0 {
                        integer(uint(version)?)?
                    } else {
                        SqlValue::Null
                    };
                    context.query("INSERT INTO organization_membership_control(actor,manual_epoch,removed_version) VALUES (?,?,?)", &[blob(person), epoch, removed])?;
                    ids.push(person);
                }
                ids
            }
            Phase::Bindings => {
                let rows = context.query(
                    "SELECT id FROM organization_teams WHERE id>? ORDER BY id LIMIT 8",
                    &[blob(after.unwrap_or(Uuid::nil()))],
                )?;
                let mut ids = Vec::new();
                for row in rows.rows {
                    let [id] = row.as_slice() else {
                        return Err(Error::Invalid(
                            "membership binding preparation source is invalid",
                        ));
                    };
                    let id = uuid(id)?;
                    if let Some(binding) = teams::sync::legacy_binding(context, id)? {
                        projection::prepare_binding(context, id, &binding)?;
                        teams::sync::clear_legacy_binding(context, id)?;
                    }
                    ids.push(id);
                }
                ids
            }
        };
        let version = version
            .checked_add(1)
            .filter(|value| *value <= MAX_VERSION)
            .ok_or(Error::Invalid(
                "membership preparation version limit reached",
            ))?;
        let processed = processed
            .checked_add(ids.len() as u64)
            .ok_or(Error::Invalid("membership preparation count overflowed"))?;
        let value = if ids.len() < BATCH {
            match phase {
                Phase::Members => OrganizationMembershipState::Building {
                    phase: Phase::Bindings,
                    after: None,
                    processed,
                    version,
                },
                Phase::Bindings => OrganizationMembershipState::Ready,
            }
        } else {
            OrganizationMembershipState::Building {
                phase,
                after: ids.last().copied(),
                processed,
                version,
            }
        };
        context.put_document(STATE, &value)?;
        Ok(MutationResult::Success(value))
    }
}

pub(crate) struct RequireReady;

impl Read for RequireReady {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 114;
    type Input = ();
    type Output = ();

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<()> {
        ensure_ready(context)
    }
}
