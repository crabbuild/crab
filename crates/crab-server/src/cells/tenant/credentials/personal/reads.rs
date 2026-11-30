use super::*;
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct UseInput {
    pub actor: Uuid,
    pub credential: CredentialCapture,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExactCheck {
    pub actor: Uuid,
    pub credential: CredentialCapture,
    pub authorization: Uuid,
}

fn selected(
    context: &Transaction<'_>,
    input: &UseInput,
    authorization: Uuid,
) -> Result<Option<Reference>> {
    capture_shape(&input.credential)?;
    if input.actor != input.credential.account {
        return Err(Error::AccessDenied);
    }
    if !availability::required(context)?.enabled
        || !account(context, input.actor)?.is_some_and(|value| value.active)
    {
        return Ok(None);
    }
    let Some(saved) = record(context, authorization)? else {
        return Ok(None);
    };
    let captured = &saved.input.candidate;
    // Browser/ID-token freshness and source SID are creation authority only.
    // Durable use retains its own expiry, native policy and fresh record pins.
    if saved.input.actor != input.actor
        || captured.credential != input.credential
        || !usable(context, captured)?
        || revocation(context, authorization)?.revoked
        || !pointer(context, input.actor, input.credential.credential)?
            .is_some_and(|p| p.current == authorization && p.revision == saved.revision)
    {
        return Ok(None);
    }
    Ok(Some(Reference {
        application: captured.sso.application,
        authorization,
        revision: saved.revision,
        expires_at: captured.expires_at,
        repository_ceiling: captured
            .credential
            .repository_ceiling
            .map(|scope| scope.min(captured.ceiling)),
        organization_read: captured.credential.organization_read,
        binding: captured.sso.binding.clone(),
    }))
}
pub(crate) struct GetCredentialAuthorization;
impl Read for GetCredentialAuthorization {
    const CLASS: &'static str = super::super::super::CLASS;
    const ID: u32 = 22;
    type Input = UseInput;
    type Output = Option<Reference>;
    fn execute(context: &mut Transaction<'_>, input: UseInput) -> Result<Self::Output> {
        capture_shape(&input.credential)?;
        if input.actor != input.credential.account {
            return Err(Error::AccessDenied);
        }
        let Some(pointer) = pointer(context, input.actor, input.credential.credential)? else {
            return Ok(None);
        };
        selected(context, &input, pointer.current)
    }
}
pub(crate) struct CheckCredentialAuthorization;
impl Read for CheckCredentialAuthorization {
    const CLASS: &'static str = super::super::super::CLASS;
    const ID: u32 = 23;
    type Input = ExactCheck;
    type Output = Option<Reference>;
    fn execute(context: &mut Transaction<'_>, input: ExactCheck) -> Result<Self::Output> {
        selected(
            context,
            &UseInput {
                actor: input.actor,
                credential: input.credential,
            },
            input.authorization,
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResultQuery {
    pub actor: Uuid,
    pub account: Uuid,
    pub request: Uuid,
}
pub(in crate::cells::tenant) fn admit_account(
    context: &Transaction<'_>,
    actor: Uuid,
    owner: Uuid,
) -> Result<()> {
    let current = account(context, actor)?.ok_or(Error::AccessDenied)?;
    if actor != owner && !(current.active && current.administrator) {
        return Err(Error::AccessDenied);
    }
    Ok(())
}
pub(crate) struct GetCredentialAuthorizationResult;
impl Read for GetCredentialAuthorizationResult {
    const CLASS: &'static str = super::super::super::CLASS;
    const ID: u32 = 24;
    type Input = ResultQuery;
    type Output = Option<Summary>;
    fn execute(context: &mut Transaction<'_>, input: ResultQuery) -> Result<Self::Output> {
        admit_account(context, input.actor, input.account)?;
        valid_actor(input.request)?;
        let Some(receipt) = receipt(context, input.account, input.request)? else {
            return Ok(None);
        };
        let saved = record(context, receipt.authorization)?.ok_or(Error::Invalid(
            "Requested personal credential approval is missing",
        ))?;
        summary(context, &saved).map(Some)
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    pub actor: Uuid,
    pub account: Uuid,
    pub after: Option<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TenantCredentialAuthorizations"))]
pub(crate) struct Page {
    pub items: Vec<Summary>,
    pub next: Option<Uuid>,
}
pub(crate) struct ListCredentialAuthorizations;
impl Read for ListCredentialAuthorizations {
    const CLASS: &'static str = super::super::super::CLASS;
    const ID: u32 = 25;
    type Input = ListQuery;
    type Output = Page;
    fn execute(context: &mut Transaction<'_>, input: ListQuery) -> Result<Page> {
        admit_account(context, input.actor, input.account)?;
        if let Some(after) = input.after {
            valid_actor(after)?;
        }
        let prefix = format!("{ACCOUNTS}{}/", input.account);
        let after = input.after.map(|id| format!("{prefix}{id}"));
        let mut rows = context.documents_after::<Uuid>(&prefix, after.as_deref(), 51)?;
        let more = rows.len() > 50;
        rows.truncate(50);
        let mut items = Vec::with_capacity(rows.len());
        for (key, id) in rows {
            let saved = record(context, id)?.ok_or(Error::Invalid(
                "Indexed personal credential approval is missing",
            ))?;
            if saved.input.actor != input.account || key != format!("{prefix}{id}") {
                return Err(Error::Invalid("Personal credential approval index differs"));
            }
            items.push(summary(context, &saved)?);
        }
        let next = more.then(|| items.last().map(|v| v.id)).flatten();
        Ok(Page { items, next })
    }
}
