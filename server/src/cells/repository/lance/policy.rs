//! Grants follow a logical table within one catalog placement.
use super::*;

#[derive(Clone, Copy, Deserialize, Serialize, Eq, Ord, PartialOrd, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Right {
    Select,
    Insert,
    Update,
    Delete,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    identity: IdentityKey,
    rights: std::collections::BTreeSet<Right>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    pub scope: Scope,
    pub table: Uuid,
    pub revision: u64,
    pub grants: Vec<Grant>,
}

impl Policy {
    fn key(scope: Scope, table: Uuid) -> String {
        format!(
            "lance/grants/{}/{}/{table}",
            scope.ownership_epoch, scope.placement_generation
        )
    }

    pub(crate) fn allows(&self, identity: &IdentityKey, right: Right) -> bool {
        self.grants
            .iter()
            .any(|g| &g.identity == identity && g.rights.contains(&right))
    }
}

pub(crate) struct Permissions;

impl Read for Permissions {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 546;
    type Input = (Scope, Uuid);
    type Output = Option<Policy>;

    fn execute(cx: &mut Transaction<'_>, (scope, table): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        if !ledger::registered(cx, table)? {
            return Ok(None);
        }
        Ok(Some(cx.document(&Policy::key(scope, table))?.unwrap_or(
            Policy {
                scope,
                table,
                revision: 0,
                grants: Vec::new(),
            },
        )))
    }
}

pub(crate) struct ReplaceGrants;

impl Mutation for ReplaceGrants {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 547;
    type Input = (IdentityKey, Policy);
    type Output = Option<Policy>;

    fn execute(
        cx: &mut Transaction<'_>,
        (actor, mut policy): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        actor.validate()?;
        let Some(current) = Permissions::execute(cx, (policy.scope, policy.table))? else {
            return Ok(MutationResult::Rejected(None));
        };
        if current.revision != policy.revision
            || policy.grants.len() > 64
            || policy.grants.iter().enumerate().any(|(i, grant)| {
                grant.identity.validate().is_err()
                    || grant.rights.is_empty()
                    || policy.grants[..i]
                        .iter()
                        .any(|other| other.identity == grant.identity)
            })
        {
            return Ok(MutationResult::Rejected(None));
        }
        ledger::migrate(cx)?;
        let key = Policy::key(policy.scope, policy.table);
        policy.revision = current
            .revision
            .checked_add(1)
            .ok_or(crate::cells::Error::Invalid(
                "Lance grant revision exhausted",
            ))?;
        cx.put_document(
            &format!("{key}/changes/{}", policy.revision),
            &(cx.now_ms(), actor, &policy),
        )?;
        cx.put_document(&key, &policy)?;
        Ok(MutationResult::Success(Some(policy)))
    }
}
