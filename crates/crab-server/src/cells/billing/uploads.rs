use super::*;

pub(crate) struct ConfigureUploads;

impl Mutation for ConfigureUploads {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 3;
    type Input = (Uuid, i32, i64);
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        (payer, slots, bytes): Self::Input,
    ) -> Result<MutationResult<()>> {
        if slots <= 0 || bytes <= 0 {
            return Err(Error::Invalid("invalid upload policy"));
        }
        context.query(
            "INSERT INTO billing_payers(organization,max_concurrent,staging_bytes) VALUES(?,?,?)
             ON CONFLICT(organization) DO UPDATE SET max_concurrent=excluded.max_concurrent,
             staging_bytes=excluded.staging_bytes",
            &[
                key(payer)?,
                SqlValue::Integer(i64::from(slots)),
                SqlValue::Integer(bytes),
            ],
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ticket {
    pub payer: Uuid,
    pub repository: Uuid,
    pub worker: Uuid,
    pub attempt: Uuid,
}

impl Ticket {
    pub(super) fn keys(self) -> Result<[SqlValue; 4]> {
        let keys = [self.attempt, self.repository, self.worker, self.payer];
        if keys.iter().any(Uuid::is_nil) {
            return Err(Error::Invalid("invalid upload identity"));
        }
        Ok(keys.map(|id| SqlValue::Blob(id.as_bytes().to_vec())))
    }
}

pub(crate) struct Reserve;

impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 4;
    type Input = (Ticket, i64);
    type Output = Option<bool>;

    fn execute(
        context: &mut Transaction<'_>,
        (ticket, bytes): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let [attempt, repo, worker, payer] = ticket.keys()?;
        if bytes < 0 {
            return Err(Error::Invalid("invalid upload size"));
        }
        // One payer range scan checks both limits. Subtract the request
        // from the limit so an oversized request cannot overflow the sum.
        let write = context.query(
            "INSERT INTO billing_uploads(attempt,repository,worker,organization,started_at_ms,reserved_bytes)
             SELECT ?1,?2,?3,?4,?5,?6 FROM billing_payers p WHERE p.organization=?4 AND
               (SELECT count(*) FILTER (WHERE stored=0) < p.max_concurrent AND coalesce(sum(reserved_bytes),0) <= p.staging_bytes-?6
                FROM billing_uploads WHERE organization=?4)
             ON CONFLICT(organization,attempt) DO NOTHING",
            &[
                attempt,
                repo,
                worker,
                payer.clone(),
                SqlValue::Integer(context.now_ms()),
                SqlValue::Integer(bytes),
            ],
        )?;
        if write.rows_affected != 1 {
            let policy = context.query(
                "SELECT 1 FROM billing_payers WHERE organization=? AND max_concurrent IS NOT NULL",
                &[payer],
            )?;
            if policy.rows.is_empty() {
                return Ok(MutationResult::Success(None));
            }
            return Ok(MutationResult::Rejected(Some(false)));
        }
        Ok(MutationResult::Success(Some(true)))
    }
}

pub(crate) struct Resize;

impl Mutation for Resize {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 5;
    type Input = (Ticket, i64);
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        (ticket, bytes): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let [attempt, repo, worker, payer] = ticket.keys()?;
        if bytes < 0 {
            return Err(Error::Invalid("invalid upload size"));
        }
        // A lowered budget blocks growth but cannot prevent an existing writer shrinking.
        let write = context.query(
            "UPDATE billing_uploads SET reserved_bytes=?1
             WHERE attempt=?2 AND repository=?3 AND worker=?4 AND organization=?5 AND multipart IS NULL AND (reserved_bytes>=?1 OR
              ?1 <= (SELECT staging_bytes FROM billing_payers WHERE organization=?5)
               - (SELECT coalesce(sum(reserved_bytes),0) FROM billing_uploads WHERE organization=?5 AND attempt<>?2))",
            &[SqlValue::Integer(bytes), attempt, repo, worker, payer],
        )?;
        if write.rows_affected != 1 {
            return Ok(MutationResult::Rejected(false));
        }
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Release;

impl Mutation for Release {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6;
    type Input = Ticket;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, ticket: Ticket) -> Result<MutationResult<bool>> {
        let write = context.query(
            "DELETE FROM billing_uploads WHERE attempt=? AND repository=? AND worker=? AND organization=? AND multipart IS NULL",
            &ticket.keys()?,
        )?;
        if write.rows_affected != 1 {
            return Ok(MutationResult::Rejected(false));
        }
        Ok(MutationResult::Success(true))
    }
}
