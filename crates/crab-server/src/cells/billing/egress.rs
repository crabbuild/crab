use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) struct SetEgress;

impl Mutation for SetEgress {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = (Uuid, i64);
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        (payer, rate): Self::Input,
    ) -> Result<MutationResult<()>> {
        if rate <= 0 {
            return Err(Error::Invalid("invalid egress rate"));
        }
        // A policy change must not replenish outstanding grants in this second.
        context.query(
            "INSERT INTO billing_payers(organization,bytes_per_second) VALUES(?,?)
             ON CONFLICT(organization) DO UPDATE SET bytes_per_second=excluded.bytes_per_second",
            &[key(payer)?, SqlValue::Integer(rate)],
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Deserialize, Serialize, Debug, Eq, PartialEq)]
pub(crate) struct Grant {
    pub bytes: Option<i32>,
    pub epoch_second: i64,
    pub valid_micros: i64,
}

pub(crate) struct ReserveEgress;

impl Mutation for ReserveEgress {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 2;
    type Input = (Uuid, i32, i64);
    type Output = Option<Grant>;

    fn execute(
        context: &mut Transaction<'_>,
        (payer, requested, segment_end): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let result = context.query(
            "SELECT bytes_per_second, coalesce(epoch_second,0), coalesce(reserved_bytes,0)
             FROM (SELECT ?1 AS organization) LEFT JOIN billing_payers USING(organization)",
            &[key(payer)?],
        )?;
        let Some([rate, SqlValue::Integer(previous), SqlValue::Integer(used)]) =
            result.rows.first().map(Vec::as_slice)
        else {
            return Err(Error::Invalid("invalid egress state"));
        };
        // Sample after admission. The same deadline applies to a replayed grant.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(Error::sdk)?;
        let tick = i64::try_from(now.as_secs()).map_err(Error::sdk)?;
        if tick >= segment_end {
            return Ok(MutationResult::Success(None));
        }
        let bytes = match rate {
            SqlValue::Null => None,
            SqlValue::Integer(limit) => {
                let reserved = if tick > *previous { 0 } else { *used };
                let grant = if tick < *previous {
                    0
                } else {
                    (limit - reserved).clamp(0, i64::from(requested.max(0)))
                };
                if grant > 0 {
                    context.query(
                        "UPDATE billing_payers SET epoch_second=?, reserved_bytes=?
                         WHERE organization=?",
                        &[
                            SqlValue::Integer(tick),
                            SqlValue::Integer(reserved + grant),
                            key(payer)?,
                        ],
                    )?;
                }
                Some(i32::try_from(grant).map_err(Error::sdk)?)
            }
            _ => return Err(Error::Invalid("invalid egress policy")),
        };
        Ok(MutationResult::Success(Some(Grant {
            bytes,
            epoch_second: tick,
            valid_micros: 1_000_000 - i64::from(now.subsec_micros()),
        })))
    }
}
