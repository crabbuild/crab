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
