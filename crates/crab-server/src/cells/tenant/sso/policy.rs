use super::*;

const KEY: &str = "tenant/v1/sso-policy";
const CHANGES: &str = "tenant/v1/sso-policy-changes/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AssuranceRequirement {
    SignedAuthentication,
    ExactAcr { value: String },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssurancePolicy {
    pub max_auth_age_secs: u64,
    pub requirement: AssuranceRequirement,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SsoEvidence {
    pub auth_time: u64,
    pub acr: Option<String>,
    pub verified_at: u64,
    pub expires_at: u64,
    pub sid: Option<[u8; 32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EvidenceError {
    #[error("Tenant assurance policy is invalid")]
    InvalidPolicy,
    #[error("Tenant signed authentication time is invalid")]
    InvalidTime,
    #[error("Tenant authentication evidence has expired")]
    Expired,
    #[error("Tenant authentication assurance is insufficient")]
    AssuranceRequired,
}

impl AssurancePolicy {
    pub(crate) fn validate(&self) -> std::result::Result<(), EvidenceError> {
        if !(1..=crate::auth::SESSION_LIFETIME.as_secs()).contains(&self.max_auth_age_secs)
            || matches!(&self.requirement, AssuranceRequirement::ExactAcr { value }
                if value.is_empty() || value.chars().count() > 512 || value.chars().any(char::is_whitespace) || value.chars().any(char::is_control))
        {
            return Err(EvidenceError::InvalidPolicy);
        }
        Ok(())
    }

    pub(crate) fn validate_evidence(
        &self,
        evidence: &SsoEvidence,
        requested_at: u64,
        now: u64,
    ) -> std::result::Result<(), EvidenceError> {
        self.validate()?;
        if requested_at == 0
            || requested_at > now.saturating_add(60)
            || evidence.auth_time == 0
            || evidence.verified_at == 0
            || evidence.verified_at > now.saturating_add(60)
            || evidence.verified_at.saturating_add(60) < requested_at
            || evidence.auth_time > evidence.verified_at.saturating_add(60)
            || evidence.auth_time > now.saturating_add(60)
            || evidence.acr.as_ref().is_some_and(|value| {
                value.is_empty()
                    || value.chars().count() > 512
                    || value.chars().any(char::is_control)
            })
        {
            return Err(EvidenceError::InvalidTime);
        }
        if evidence.expires_at <= now
            || evidence
                .auth_time
                .checked_add(self.max_auth_age_secs)
                .is_none_or(|expiry| expiry <= now)
        {
            return Err(EvidenceError::Expired);
        }
        if let AssuranceRequirement::ExactAcr { value } = &self.requirement
            && evidence.acr.as_ref() != Some(value)
        {
            return Err(EvidenceError::AssuranceRequired);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectionRule {
    pub connection: Uuid,
    pub test: Uuid,
    pub requirement: AssuranceRequirement,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    pub tenant: Uuid,
    pub revision: u64,
    pub max_auth_age_secs: u64,
    pub connections: Vec<ConnectionRule>,
}

impl Policy {
    pub(crate) fn digest(&self) -> std::result::Result<[u8; 32], serde_json::Error> {
        Ok(blake3::derive_key(
            "crab tenant SSO policy v1",
            &serde_json::to_vec(self)?,
        ))
    }
    fn valid(&self, tenant: Uuid) -> bool {
        self.tenant == tenant
            && (1..=MAX_VERSION).contains(&self.revision)
            && rules_valid(self.max_auth_age_secs, &self.connections)
    }
}

fn rules_valid(age: u64, rules: &[ConnectionRule]) -> bool {
    rules.len() <= 50
        && AssurancePolicy {
            max_auth_age_secs: age,
            requirement: AssuranceRequirement::SignedAuthentication,
        }
        .validate()
        .is_ok()
        && rules.iter().enumerate().all(|(index, rule)| {
            !rule.connection.is_nil()
                && !rule.test.is_nil()
                && (index == 0 || rules[index - 1].connection < rule.connection)
                && AssurancePolicy {
                    max_auth_age_secs: age,
                    requirement: rule.requirement.clone(),
                }
                .validate()
                .is_ok()
        })
}

pub(in crate::cells::tenant) fn load(context: &Transaction<'_>) -> Result<Option<Policy>> {
    let value: Option<Policy> = context.document(KEY)?;
    let tenant = tenant_id(context)?;
    if value.as_ref().is_some_and(|policy| !policy.valid(tenant)) {
        return Err(Error::Invalid("Tenant SSO policy is malformed"));
    }
    Ok(value)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetPolicyInput {
    pub actor: Uuid,
    pub expected_version: u64,
    pub expected_operator_version: u64,
    pub expected_operator_incarnation: u64,
    pub max_auth_age_secs: u64,
    pub connections: Vec<ConnectionRule>,
    pub reason: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    input: SetPolicyInput,
    policy: Policy,
}

pub(crate) struct SetPolicy;
impl Mutation for SetPolicy {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 6;
    type Input = SetPolicyInput;
    type Output = Change<Policy>;
    fn execute(
        context: &mut Transaction<'_>,
        mut input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        reason(&input.reason)?;
        input.connections.sort_by_key(|rule| rule.connection);
        if input.expected_version >= MAX_VERSION
            || !rules_valid(input.max_auth_age_secs, &input.connections)
        {
            return Err(Error::Invalid("Tenant SSO policy is invalid"));
        }
        let key = format!("{CHANGES}{:016x}", input.expected_version);
        if let Some(saved) = context.document::<Receipt>(&key)? {
            if !saved.policy.valid(tenant_id(context)?)
                || saved.input.expected_version.checked_add(1) != Some(saved.policy.revision)
                || saved.policy.max_auth_age_secs != saved.input.max_auth_age_secs
                || saved.policy.connections != saved.input.connections
            {
                return Err(Error::Invalid("Tenant SSO policy receipt is malformed"));
            }
            return Ok(if saved.input == input {
                MutationResult::Success(Change::Applied(saved.policy))
            } else {
                MutationResult::Rejected(Change::Conflict)
            });
        }
        let previous = load(context)?;
        if previous.as_ref().map_or(0, |policy| policy.revision) != input.expected_version {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        for rule in &input.connections {
            if !connections::runtime::approved_test(context, rule.connection, rule.test)? {
                return Ok(MutationResult::Rejected(Change::Conflict));
            }
        }
        if let Some(previous) = previous.as_ref()
            && previous.max_auth_age_secs == input.max_auth_age_secs
            && previous.connections == input.connections
        {
            return Ok(MutationResult::Success(Change::Applied(previous.clone())));
        }
        let policy = Policy {
            tenant: tenant_id(context)?,
            revision: input.expected_version + 1,
            max_auth_age_secs: input.max_auth_age_secs,
            connections: input.connections.clone(),
        };
        context.put_document(KEY, &policy)?;
        context.put_document(
            &key,
            &Receipt {
                input: input.clone(),
                policy: policy.clone(),
            },
        )?;
        advance(
            context,
            input.actor,
            Action::SsoPolicyChanged {
                previous: previous.map(|policy| policy.revision),
                current: policy.revision,
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(policy)))
    }
}

pub(crate) struct GetPolicy;
impl Read for GetPolicy {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 10;
    type Input = Caller;
    type Output = Option<Policy>;
    fn execute(context: &mut Transaction<'_>, _: Caller) -> Result<Self::Output> {
        load(context)
    }
}
