//! Historical native source-preparation fixture shared by recovery tests.

use crate::cells::{
    Result,
    application::{Mutation, MutationResult, Transaction},
    organization::{Bootstrap, Caller},
};

pub(crate) struct WithoutMembershipSources;

impl Mutation for WithoutMembershipSources {
    const CLASS: &'static str = <Bootstrap as Mutation>::CLASS;
    const ID: u32 = 65_506;
    type Input = Caller;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, _: Caller) -> Result<MutationResult<()>> {
        let bindings = context.query(
            "SELECT 1 FROM organization_membership_bindings LIMIT 1",
            &[],
        )?;
        if !bindings.rows.is_empty() {
            return Err(crate::cells::Error::Invalid(
                "historical fixture requires no source bindings",
            ));
        }
        context.install_schema("DROP TABLE organization_membership_sources; DROP TABLE organization_membership_projection_receipts; DROP TABLE organization_membership_bindings; DROP TABLE organization_membership_control;")?;
        context.delete_document("organization/membership/v1/state")?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct InvitationDeadline {
    pub actor: uuid::Uuid,
    pub recipient: uuid::Uuid,
    pub expires_at_ms: u64,
}

pub(crate) struct SetInvitationDeadline;

impl Mutation for SetInvitationDeadline {
    const CLASS: &'static str = <Bootstrap as Mutation>::CLASS;
    const ID: u32 = 65_490;
    type Input = InvitationDeadline;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<MutationResult<()>> {
        context.query(
            "UPDATE organization_invitations SET created_at_ms = min(created_at_ms, ? - 1), expires_at_ms = ? WHERE recipient = ?",
            &[
                crate::cells::application::SqlValue::Integer(
                    i64::try_from(input.expires_at_ms).unwrap(),
                ),
                crate::cells::application::SqlValue::Integer(
                    i64::try_from(input.expires_at_ms).unwrap(),
                ),
                crate::cells::application::SqlValue::Blob(input.recipient.as_bytes().to_vec()),
            ],
        )?;
        Ok(MutationResult::Success(()))
    }
}
