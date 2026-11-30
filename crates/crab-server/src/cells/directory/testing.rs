use super::*;

pub(crate) struct RemoveAccountRow;
impl Mutation for RemoveAccountRow {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 66630;
    type Input = Uuid;
    type Output = identities::Binding;
    fn execute(
        context: &mut Transaction<'_>,
        binding: Uuid,
    ) -> Result<MutationResult<Self::Output>> {
        let retained = identities::GetBinding::execute(context, binding)?
            .ok_or(Error::Invalid("Recovery fixture binding is missing"))?;
        // Model an incomplete restore without rewriting identity evidence. The
        // live auth path must detect the absent account behind a valid binding.
        context.query(
            "DELETE FROM accounts WHERE id = ?",
            &[SqlValue::Blob(retained.account.as_bytes().to_vec())],
        )?;
        Ok(MutationResult::Success(retained))
    }
}
