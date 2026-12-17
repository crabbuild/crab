//! Freeze source use before removing a terminal run's exact pair of Git roots.
use super::*;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    Retained,
    Deleting,
    Expired { transaction: String },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Expire {
    pub run: Run,
    pub transaction: Option<String>,
}

impl Mutation for Expire {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6106;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<MutationResult<bool>> {
        let run = request.run;
        let id = run.key.run;
        let mut row = Lookup::execute(ctx, id)?
            .filter(|entry| entry.run == run)
            .ok_or(Error::RequestConflict)?;
        if !row.finished
            || row.pending
            || !row.permitted.is_empty()
            || !row.executing.is_empty()
            || ctx.now_ms() < run.source_expires_ms
        {
            return Ok(MutationResult::Rejected(false));
        }
        // Each manual event has one attempt. Until reruns and checkout grants
        // exist, its terminal receipt closes the last reference to both roots.
        match (&row.source, request.transaction) {
            (Source::Retained, None) => row.source = Source::Deleting,
            (Source::Deleting, None) | (Source::Expired { .. }, None) => {
                return Ok(MutationResult::Success(true));
            }
            (Source::Deleting, Some(transaction))
                if blake3::Hash::from_hex(&transaction).is_ok() =>
            {
                row.source = Source::Expired { transaction };
            }
            (Source::Expired { transaction }, Some(id)) if transaction == &id => {
                return Ok(MutationResult::Success(true));
            }
            _ => return Err(Error::RequestConflict),
        }
        ctx.put_document(&index(id), &row)?;
        super::super::advance_revision(ctx)?;
        Ok(MutationResult::Success(true))
    }
}
