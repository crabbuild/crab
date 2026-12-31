use super::*;
use crate::cells::{Error, Result};

const POLICY: &str = "releases/v1/policy";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Policy {
    pub version: u64,
    pub lock_future_releases: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Change {
    pub request_id: [u8; 16],
    pub expected_version: u64,
    pub lock_future_releases: bool,
    pub actor: RepositoryAuthor,
}

#[derive(Deserialize, Serialize)]
struct Audit {
    change: Change,
    previous: Policy,
    at_ms: u64,
}

pub(crate) struct GetPolicy;

impl Read for GetPolicy {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 620;
    type Input = ();
    type Output = Policy;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Policy> {
        Ok(ctx.document(POLICY)?.unwrap_or_default())
    }
}

pub(crate) struct SetPolicy;

impl Mutation for SetPolicy {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 620;
    type Input = Change;
    type Output = Option<Policy>;

    fn execute(ctx: &mut Transaction<'_>, change: Change) -> Result<MutationResult<Self::Output>> {
        validate_author(&change.actor)?;
        let id = uuid::Uuid::from_bytes(change.request_id);
        if id.is_nil() {
            return Err(Error::Invalid("invalid release policy request"));
        }
        let key = format!("releases/v1/changes/{id}");
        let policy = Policy {
            version: next_version(change.expected_version)?,
            lock_future_releases: change.lock_future_releases,
        };
        if let Some(saved) = ctx.document::<Audit>(&key)? {
            return Ok(if saved.change == change {
                MutationResult::Success(Some(policy))
            } else {
                MutationResult::Rejected(None)
            });
        }
        let previous = GetPolicy::execute(ctx, ())?;
        if previous.version != change.expected_version {
            return Ok(MutationResult::Rejected(None));
        }
        if policy.lock_future_releases {
            asset_state::ensure_ready(ctx)?;
        }
        let at_ms = timestamp(ctx.now_ms())?;
        ctx.put_document(
            &key,
            &Audit {
                change,
                previous,
                at_ms,
            },
        )?;
        ctx.put_document(POLICY, &policy)?;
        advance_revision(ctx)?;
        Ok(MutationResult::Success(Some(policy)))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub number: u64,
    pub expected_version: u64,
}

#[derive(Deserialize, Serialize)]
struct Claim {
    attempt: Attempt,
    accepted: bool,
    policy_version: u64,
    target: String,
    publisher: Option<RepositoryAuthor>,
}

fn key(tag: &str) -> String {
    format!("releases/v1/claims/{tag}")
}

pub(super) fn locked(ctx: &Transaction<'_>, tag: &str, number: u64) -> Result<bool> {
    let Some(claim) = ctx.document::<Claim>(&key(tag))? else {
        return Ok(false);
    };
    // Deleted releases can share a name with a later publication.
    Ok(claim.attempt.number == number && claim.publisher.is_some())
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Refusal {
    Busy,
    AssetsPending,
    PolicyChanged,
}

pub(super) fn reserve(
    ctx: &mut Transaction<'_>,
    release: &mut ReleaseRecord,
    expected: Option<u64>,
) -> Result<Option<Refusal>> {
    let policy = GetPolicy::execute(ctx, ())?;
    if expected.is_some_and(|version| version != policy.version) {
        return Ok(Some(Refusal::PolicyChanged));
    }
    if !policy.lock_future_releases {
        return Ok(None);
    }
    asset_state::ensure_ready(ctx)?;
    let pending = ctx.query(
        "SELECT 1 FROM repository_release_asset_submissions WHERE release_number = ? AND attached = 0 LIMIT 1",
        &[integer(release.number)?],
    )?;
    if !pending.rows.is_empty() {
        return Ok(Some(Refusal::AssetsPending));
    }
    // A previously accepted write must reach the origin before we seal.
    // Both later Append and Decide check the claim in this same Cell.
    if git_publication::undecided(ctx)? || !git_log::settle(ctx)? {
        return Ok(Some(Refusal::Busy));
    }
    let key = key(&release.tag_name);
    if ctx.document::<Claim>(&key)?.is_some() {
        return Err(Error::RequestConflict);
    }
    let attempt = release
        .publication_pending
        .as_mut()
        .ok_or(Error::RequestConflict)?;
    attempt.sealing = true;
    ctx.put_document(
        &key,
        &Claim {
            attempt: Attempt {
                number: release.number,
                expected_version: attempt.expected_version,
            },
            accepted: false,
            policy_version: policy.version,
            target: release.target_oid.clone(),
            publisher: None,
        },
    )?;
    Ok(None)
}

pub(super) fn finish(
    ctx: &Transaction<'_>,
    release: &ReleaseRecord,
    publisher: &RepositoryAuthor,
) -> Result<bool> {
    let key = key(&release.tag_name);
    let attempt = release
        .publication_pending
        .as_ref()
        .ok_or(Error::RequestConflict)?;
    let Some(mut claim) = ctx.document::<Claim>(&key)? else {
        return if attempt.sealing {
            Err(Error::RequestConflict)
        } else {
            Ok(false)
        };
    };
    if !attempt.sealing
        || attempt.expected_version != claim.attempt.expected_version
        || claim.attempt.number != release.number
        || claim.target != release.target_oid
        || claim.publisher.is_some()
    {
        return Err(Error::RequestConflict);
    }
    claim.publisher = Some(publisher.clone());
    ctx.put_document(&key, &claim)?;
    Ok(true)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct TagEdit {
    pub tag: String,
    // Only the internal release publisher can supply this proof for a creation.
    pub publication: Option<(Attempt, String)>,
}

pub(crate) fn permits(
    ctx: &Transaction<'_>,
    tag: &str,
    publication: Option<&(Attempt, String)>,
    deciding: bool,
) -> Result<bool> {
    if tag.len() > 255 {
        return Ok(true);
    }
    let Some(mut claim) = ctx.document::<Claim>(&key(tag))? else {
        return Ok(publication.is_none());
    };
    let allowed = claim.publisher.is_none()
        && publication
            .is_some_and(|(attempt, target)| claim.attempt == *attempt && claim.target == *target);
    if allowed && deciding {
        // The Git decision and the evidence preventing an abort commit together.
        claim.accepted = true;
        ctx.put_document(&key(tag), &claim)?;
    }
    Ok(allowed)
}

pub(crate) struct Abort;

impl Mutation for Abort {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 622;
    type Input = Attempt;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, attempt: Attempt) -> Result<MutationResult<()>> {
        let Some(mut release) = load_release(ctx, attempt.number)? else {
            return Ok(MutationResult::Rejected(()));
        };
        let key = key(&release.tag_name);
        let Some(claim) = ctx.document::<Claim>(&key)? else {
            return Ok(MutationResult::Rejected(()));
        };
        if claim.attempt != attempt
            || claim.accepted
            || claim.publisher.is_some()
            || !release.publication_pending.as_ref().is_some_and(|pending| {
                pending.sealing && pending.expected_version == attempt.expected_version
            })
        {
            return Ok(MutationResult::Rejected(()));
        }
        let old = release.version;
        release.version = next_version(old)?;
        release.updated_at_ms = timestamp(ctx.now_ms())?;
        release.publication_pending = None;
        release.draft = true;
        update_release_row(ctx, &release, old)?;
        ctx.delete_document(&key)?;
        advance_revision(ctx)?;
        if attempt.expected_version == 0 {
            webhooks::release(ctx, &release, webhooks::ReleaseAction::Created)?;
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct CheckTags;

impl Read for CheckTags {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 621;
    type Input = Vec<TagEdit>;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, edits: Self::Input) -> Result<bool> {
        for edit in edits {
            if !permits(ctx, &edit.tag, edit.publication.as_ref(), false)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
