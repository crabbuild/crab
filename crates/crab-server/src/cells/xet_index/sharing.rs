use serde::{Deserialize, Serialize};

use super::*;

const GLOBAL_PREFIX_BITS: u8 = 6;
pub(crate) const XORB_REUSE_SECONDS: i64 = 22 * 24 * 60 * 60;
pub(crate) const CANDIDATE_PAGE: usize = 16;

impl Partition {
    pub(crate) fn candidates(hash: &Hash) -> Self {
        Self {
            repository: Uuid::nil(),
            bits: GLOBAL_PREFIX_BITS,
            prefix: prefix(hash, GLOBAL_PREFIX_BITS),
        }
    }

    pub(super) fn shared(self) -> bool {
        self.repository.is_nil() && self.bits == GLOBAL_PREFIX_BITS
    }
}

fn candidate_partition(context: &Transaction<'_>) -> Result<Partition> {
    context
        .document::<Partition>(IDENTITY)?
        .filter(|partition| partition.shared())
        .ok_or(Error::Invalid(
            "Xet candidates require a shared index partition",
        ))
}

const CANDIDATE_POSITION: &str = "candidates";

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum CandidatePlan {
    Skip,
    Build { after: Option<Position> },
}

pub(crate) struct PlanCandidates;

pub(crate) struct PublishCandidates;

impl Read for PlanCandidates {
    const CLASS: &str = CLASS;
    const ID: u32 = 16;
    type Input = Ticket;
    type Output = CandidatePlan;

    fn execute(context: &mut Transaction<'_>, ticket: Ticket) -> Result<Self::Output> {
        directory(context)?;
        let Some(ready) = snapshot(context, "ready")?.filter(|ready| ready.ticket == ticket) else {
            return Ok(CandidatePlan::Skip);
        };
        let completed = snapshot(context, CANDIDATE_POSITION)?;
        if completed
            .as_ref()
            .is_some_and(|completed| completed.position == ready.position)
        {
            return Ok(CandidatePlan::Skip);
        }
        let after = completed
            .filter(|completed| ready.position.extends(&completed.position))
            .map(|completed| completed.position);
        Ok(CandidatePlan::Build { after })
    }
}

impl Mutation for PublishCandidates {
    const CLASS: &str = CLASS;
    const ID: u32 = 17;
    type Input = Ticket;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, ticket: Ticket) -> Result<MutationResult<bool>> {
        directory(context)?;
        // An older builder can finish late. A newer projection must be replayed
        // from the last candidate checkpoint until every prefix acknowledges it.
        let Some(ready) = snapshot(context, "ready")?.filter(|ready| ready.ticket == ticket) else {
            return Ok(MutationResult::Rejected(false));
        };
        save(context, CANDIDATE_POSITION, &ready)?;
        advance(context)?;
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct RecordCandidates;

pub(crate) struct Candidates;

impl Mutation for RecordCandidates {
    const CLASS: &str = CLASS;
    const ID: u32 = 12;
    type Input = (Uuid, Vec<Hash>);
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        (repository, hashes): Self::Input,
    ) -> Result<MutationResult<()>> {
        let partition = candidate_partition(context)?;
        if repository.is_nil()
            || !(1..=CHUNK_BATCH).contains(&hashes.len())
            || hashes.iter().any(|hash| !partition.contains(hash))
        {
            return Err(Error::Invalid(
                "Xet candidates exceed the partition or batch bounds",
            ));
        }
        for hash in hashes {
            context.query(
                "INSERT INTO xet_chunk_sources (hash, repository) VALUES (?, ?) ON CONFLICT DO NOTHING",
                &[
                    SqlValue::Blob(hash.into()),
                    SqlValue::Blob(repository.as_bytes().to_vec()),
                ],
            )?;
        }
        advance(context)?;
        Ok(MutationResult::Success(()))
    }
}

impl Read for Candidates {
    const CLASS: &str = CLASS;
    const ID: u32 = 13;
    type Input = (Hash, Uuid);
    type Output = Vec<Uuid>;

    fn execute(context: &mut Transaction<'_>, (hash, after): Self::Input) -> Result<Self::Output> {
        if !candidate_partition(context)?.contains(&hash) {
            return Err(Error::Invalid(
                "Xet lookup is outside this candidate partition",
            ));
        }
        let result = context.query(
            "SELECT repository FROM xet_chunk_sources WHERE hash = ? AND repository > ? ORDER BY repository LIMIT ?",
            &[
                SqlValue::Blob(hash.into()),
                SqlValue::Blob(after.as_bytes().to_vec()),
                SqlValue::Integer(CANDIDATE_PAGE as i64),
            ],
        )?;
        result
            .rows
            .iter()
            .map(|row| match row.as_slice() {
                [SqlValue::Blob(bytes)] => Uuid::from_slice(bytes)
                    .map_err(|_| Error::Invalid("stored Xet candidate identity is invalid")),
                _ => Err(Error::Invalid("stored Xet candidate is invalid")),
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct XorbOffer {
    pub source: Uuid,
    pub source_epoch: u32,
    pub target_epoch: u32,
}

pub(crate) struct OfferXorb;

pub(crate) struct ReusedXorb;

impl Mutation for OfferXorb {
    const CLASS: &str = CLASS;
    const ID: u32 = 14;
    type Input = (Uuid, Hash, XorbOffer);
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        (credential, hash, offer): Self::Input,
    ) -> Result<MutationResult<()>> {
        let partition = partition(context)?;
        if credential.is_nil()
            || offer.source.is_nil()
            || offer.source == partition.repository
            || !partition.contains(&hash)
        {
            return Err(Error::Invalid("Xet reuse offer authority is invalid"));
        }
        let now = context.now_ms();
        context.query(
            "DELETE FROM xet_xorb_offers WHERE (credential, hash) IN (SELECT credential, hash FROM xet_xorb_offers WHERE expires_at_ms <= ? ORDER BY expires_at_ms LIMIT 128)",
            &[SqlValue::Integer(now)],
        )?;
        context.query(
            "INSERT INTO xet_xorb_offers (credential, hash, source, expires_at_ms) VALUES (?, ?, ?, ?) ON CONFLICT (credential, hash) DO UPDATE SET source = excluded.source, expires_at_ms = excluded.expires_at_ms",
            &[
                SqlValue::Blob(credential.as_bytes().to_vec()), SqlValue::Blob(hash.into()),
                SqlValue::Blob(serde_json::to_vec(&offer)?),
                SqlValue::Integer(now.saturating_add(XORB_REUSE_SECONDS * 1000)),
            ],
        )?;
        advance(context)?;
        Ok(MutationResult::Success(()))
    }
}

impl Read for ReusedXorb {
    const CLASS: &str = CLASS;
    const ID: u32 = 15;
    type Input = (Uuid, Hash);
    type Output = Option<XorbOffer>;

    fn execute(
        context: &mut Transaction<'_>,
        (credential, hash): Self::Input,
    ) -> Result<Self::Output> {
        if !partition(context)?.contains(&hash) {
            return Err(Error::Invalid("Xet reuse lookup is outside this partition"));
        }
        let result = context.query(
            "SELECT source FROM xet_xorb_offers WHERE credential = ? AND hash = ? AND expires_at_ms > ?",
            &[
                SqlValue::Blob(credential.as_bytes().to_vec()),
                SqlValue::Blob(hash.into()),
                SqlValue::Integer(context.now_ms()),
            ],
        )?;
        match result.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([SqlValue::Blob(bytes)]) => Ok(Some(serde_json::from_slice(bytes)?)),
            _ => Err(Error::Invalid("stored Xet reuse offer is invalid")),
        }
    }
}
