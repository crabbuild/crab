use super::*;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Credential {
    Pat { id: Uuid },
    S3 { access_key_id: String },
}

impl Credential {
    fn key(&self, actor: Uuid) -> Result<String> {
        let (family, id) = match self {
            Self::Pat { id } if !id.is_nil() => ("pat", *id),
            Self::S3 { access_key_id } => (
                "s3",
                crate::auth::s3_keys::parse_access_key_id(access_key_id)
                    .ok_or(Error::Invalid("Invalid access key identifier"))?,
            ),
            _ => return Err(Error::Invalid("Invalid credential identifier")),
        };
        Ok(format!("tenant/v1/approvals/{actor}/{family}/{id}"))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    account: Uuid,
    credential: Credential,
    incarnation: u64,
    approved: bool,
    revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    actor: Uuid,
    account: Uuid,
    credential: Credential,
    expected_revision: u64,
    approved: bool,
    reason: String,
}

pub(crate) struct Set;

impl Mutation for Set {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 20;
    type Input = Input;
    type Output = Change<Approval>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.reason.trim() != input.reason
            || input.reason.is_empty()
            || input.reason.chars().count() > 512
            || input.reason.chars().any(char::is_control)
        {
            return Err(Error::Invalid("Invalid approval reason"));
        }
        let tenant = record(context)?.ok_or(Error::NotInitialized)?;
        if tenant.revision != input.expected_revision {
            return Ok(MutationResult::Rejected(Change::Conflict));
        }
        let Some(member) = account(context, input.account)? else {
            return Err(Error::AccessDenied);
        };
        if input.approved && (!member.active || !availability::required(context)?.enabled) {
            return Err(Error::AccessDenied);
        }
        let key = input.credential.key(input.account)?;
        let approval = Approval {
            account: input.account,
            credential: input.credential,
            incarnation: member.incarnation,
            approved: input.approved,
            revision: tenant.revision + 1,
        };
        context.put_document(&key, &approval)?;
        advance(
            context,
            input.actor,
            Action::CredentialChanged {
                approval: approval.clone(),
                reason: input.reason,
            },
        )?;
        Ok(MutationResult::Success(Change::Applied(approval)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct CheckInput {
    pub actor: Uuid,
    pub credential: Credential,
}

pub(crate) struct Check;

impl Read for Check {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 20;
    type Input = CheckInput;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: CheckInput) -> Result<bool> {
        let Some(member) = account(context, input.actor)? else {
            return Ok(false);
        };
        if !member.active || !availability::required(context)?.enabled {
            return Ok(false);
        }
        // Never restore approvals from an earlier enrollment after reactivation.
        Ok(context
            .document::<Approval>(&input.credential.key(input.actor)?)?
            .is_some_and(|approval| {
                approval.approved
                    && approval.incarnation == member.incarnation
                    && approval.account == member.actor
                    && approval.credential == input.credential
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::mutation_identity,
        cells::{Address, runtime},
    };

    #[tokio::test(flavor = "multi_thread")]
    async fn credential_approvals_are_scoped_revocable_and_fenced_by_reenrollment() {
        let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
        let client = &runtime.client;
        let actor = Uuid::now_v7();
        let member = Uuid::now_v7();
        let tenant = Uuid::now_v7();
        super::super::tests::bootstrap(client, tenant, actor).await;
        let target = Address::Tenant(tenant);
        let enroll = |expected_version, active| {
            client.command::<SetAccount>(
                target,
                mutation_identity().unwrap(),
                AccountChange {
                    actor,
                    account: member,
                    expected_version,
                    active,
                    administrator: false,
                },
            )
        };
        assert!(matches!(
            enroll(0, true).await.unwrap().output,
            Change::Applied(_)
        ));
        let id = Uuid::now_v7();
        let pat = Credential::Pat { id };
        let s3 = Credential::S3 {
            access_key_id: format!("CRAB{}", id.simple()).to_ascii_uppercase(),
        };
        let set = |credential, expected_revision, approved| {
            client.command::<Set>(
                target,
                mutation_identity().unwrap(),
                Input {
                    actor,
                    account: member,
                    credential,
                    expected_revision,
                    approved,
                    reason: "Scheduled maintenance".into(),
                },
            )
        };
        let check = |actor, credential| {
            client.query::<Check>(target, None, CheckInput { actor, credential })
        };
        assert!(!check(member, pat.clone()).await.unwrap().output);
        assert!(matches!(
            set(pat.clone(), 2, true).await.unwrap().output,
            Change::Applied(_)
        ));
        assert!(check(member, pat.clone()).await.unwrap().output);
        assert!(!check(actor, pat.clone()).await.unwrap().output);
        assert!(!check(member, s3.clone()).await.unwrap().output);
        assert_eq!(
            set(pat.clone(), 2, false).await.unwrap().output,
            Change::Conflict
        );
        assert!(matches!(
            set(pat.clone(), 3, false).await.unwrap().output,
            Change::Applied(_)
        ));
        assert!(!check(member, pat).await.unwrap().output);
        assert!(matches!(
            set(s3.clone(), 4, true).await.unwrap().output,
            Change::Applied(_)
        ));
        assert!(check(member, s3.clone()).await.unwrap().output);
        assert!(matches!(
            enroll(1, false).await.unwrap().output,
            Change::Applied(_)
        ));
        assert!(matches!(
            enroll(2, true).await.unwrap().output,
            Change::Applied(_)
        ));
        assert!(!check(member, s3).await.unwrap().output);
        runtime.shutdown().await.unwrap();
    }
}
