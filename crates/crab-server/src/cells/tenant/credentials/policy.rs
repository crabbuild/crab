use super::*;
const KEY: &str = "tenant/v1/personal-credential-policy";
const CHANGES: &str = "tenant/v1/personal-credential-policy-changes/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub max_lifetime_secs: u64,
    pub ceiling: RepositoryAccess,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    pub tenant: Uuid,
    pub revision: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub personal_tokens: Option<Rule>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub s3_keys: Option<Rule>,
}
impl Policy {
    pub(super) fn rule(&self, credential: PersonalCredential) -> Option<&Rule> {
        match credential {
            PersonalCredential::PersonalToken { .. } => self.personal_tokens.as_ref(),
            PersonalCredential::S3Key { .. } => self.s3_keys.as_ref(),
        }
    }
    pub(super) fn valid(&self, tenant: Uuid) -> bool {
        self.tenant == tenant
            && (1..=MAX_VERSION).contains(&self.revision)
            && self
                .personal_tokens
                .iter()
                .chain(self.s3_keys.iter())
                .all(|rule| rule.max_lifetime_secs > 0)
    }
}
pub(super) fn load(context: &Transaction<'_>) -> Result<Option<Policy>> {
    let saved: Option<Policy> = context.document(KEY)?;
    let tenant = tenant_id(context)?;
    if saved.as_ref().is_some_and(|value| !value.valid(tenant)) {
        return Err(Error::Invalid(
            "Tenant personal credential policy is malformed",
        ));
    }
    Ok(saved)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetPolicyInput {
    pub actor: Uuid,
    pub expected_version: u64,
    pub expected_operator_version: u64,
    pub expected_operator_incarnation: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub personal_tokens: Option<Rule>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub s3_keys: Option<Rule>,
    pub reason: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    input: SetPolicyInput,
    output: Policy,
}

pub(crate) struct SetPersonalPolicy;
impl Mutation for SetPersonalPolicy {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 12;
    type Input = SetPolicyInput;
    type Output = Change<Policy>;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        reason(&input.reason)?;
        let proposed = Policy {
            tenant: tenant_id(context)?,
            revision: input
                .expected_version
                .checked_add(1)
                .ok_or(Error::Invalid("Tenant credential policy revision overflow"))?,
            personal_tokens: input.personal_tokens.clone(),
            s3_keys: input.s3_keys.clone(),
        };
        if input.expected_version >= MAX_VERSION || !proposed.valid(proposed.tenant) {
            return Err(Error::Invalid(
                "Tenant personal credential policy is invalid",
            ));
        }
        let key = format!("{CHANGES}{:016x}", input.expected_version);
        if let Some(receipt) = context.document::<Receipt>(&key)? {
            if receipt.input != input {
                return Err(Error::RequestConflict);
            }
            return Ok(MutationResult::Success(Change::Applied(receipt.output)));
        }
        let previous = load(context)?;
        if previous.as_ref().map_or(0, |policy| policy.revision) != input.expected_version {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        if let Some(previous) = previous
            && previous.personal_tokens == proposed.personal_tokens
            && previous.s3_keys == proposed.s3_keys
        {
            return Ok(MutationResult::Success(Change::Applied(previous)));
        }
        context.put_document(KEY, &proposed)?;
        context.put_document(
            &key,
            &Receipt {
                input: input.clone(),
                output: proposed.clone(),
            },
        )?;
        advance(
            context,
            input.actor,
            Action::PersonalCredentialPolicyChanged {
                revision: proposed.revision,
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(proposed)))
    }
}

pub(crate) struct GetPersonalPolicy;
impl Read for GetPersonalPolicy {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 20;
    type Input = Caller;
    type Output = Option<Policy>;
    fn execute(context: &mut Transaction<'_>, _: Caller) -> Result<Self::Output> {
        load(context)
    }
}
