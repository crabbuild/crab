use super::*;

pub(super) fn require(context: &Transaction<'_>, account: Uuid) -> Result<()> {
    if account.is_nil() {
        return Err(Error::Invalid("Account UUID is invalid"));
    }
    let rows = context.query(
        "SELECT 1 FROM accounts WHERE id = ?",
        &[SqlValue::Blob(account.as_bytes().to_vec())],
    )?;
    if rows.rows.is_empty() {
        return Err(Error::Invalid("Account does not exist"));
    }
    Ok(())
}

pub(super) fn ensure(context: &Transaction<'_>, identity: &IdentityKey) -> Result<(Uuid, bool)> {
    identity.validate()?;
    let rows = context.query(
        "SELECT account_id FROM account_origins WHERE issuer = ? AND subject = ?",
        &[
            SqlValue::Text(identity.issuer.clone()),
            SqlValue::Text(identity.subject.clone()),
        ],
    )?;
    if let Some(row) = rows.rows.first() {
        let [SqlValue::Blob(id)] = row.as_slice() else {
            return Err(Error::Invalid("account identity record is invalid"));
        };
        return Ok((Uuid::from_slice(id).map_err(Error::sdk)?, false));
    }
    if identities::preparation::fences_origin(context, &identity.issuer)? {
        return Err(Error::Invalid(
            "New source accounts are disabled during identity preparation; finish the explicit identity cutover",
        ));
    }
    let id = Uuid::now_v7();
    context.query(
        "INSERT INTO accounts(id, created_at_ms) VALUES (?, ?)",
        &[
            SqlValue::Blob(id.as_bytes().to_vec()),
            SqlValue::Integer(context.now_ms()),
        ],
    )?;
    // Retained enrollment fixes the origin when the account is created. Linking
    // never rewrites or adds one to an existing UUID: profile submission replay
    // and retained namespace ownership depend on that invariant.
    context.query(
        "INSERT INTO account_origins(account_id, issuer, subject) VALUES (?, ?, ?)",
        &[
            SqlValue::Blob(id.as_bytes().to_vec()),
            SqlValue::Text(identity.issuer.clone()),
            SqlValue::Text(identity.subject.clone()),
        ],
    )?;
    Ok((id, true))
}

pub(crate) struct RegisterAccounts;
impl Mutation for RegisterAccounts {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 11;
    type Input = Vec<IdentityKey>;
    type Output = Vec<Uuid>;
    fn execute(
        context: &mut Transaction<'_>,
        identities: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if identities.is_empty() || identities.len() > 100 {
            return Err(Error::Invalid(
                "Account registration requires 1–100 qualified identities",
            ));
        }
        let mut created = false;
        let mut ids = Vec::with_capacity(identities.len());
        for identity in identities {
            let (id, inserted) = ensure(context, &identity)?;
            created |= inserted;
            ids.push(id);
        }
        if created {
            advance(context)?;
        }
        Ok(MutationResult::Success(ids))
    }
}

#[cfg(test)]
mod tests;
