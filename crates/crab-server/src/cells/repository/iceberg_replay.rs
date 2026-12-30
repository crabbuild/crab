//! Keep the expiry index in the same transaction as the reservation. A lost
//! uploader can leave several candidates, including one the Cell never saw.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, Mutation, MutationResult, Transaction, file_commands as commands,
    iceberg_maintenance::Scope,
};
use crate::cells::{Error, Result};

const MINUTE: i64 = 60_000;
const WINDOW: i64 = 30 * MINUTE;
const PAGE: usize = 50;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Source {
    Rest(u64),
    Browser,
    Maintenance,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Bucket {
    Minute(u32, u64, i64),
    Job(Uuid),
}

impl Bucket {
    pub(crate) fn path(self) -> String {
        match self {
            Self::Minute(epoch, placement, at) => format!("minute/{epoch}/{placement}/{at}"),
            Self::Job(id) => format!("job/{id}"),
        }
    }

    fn entries(self) -> String {
        format!("iceberg-replay/entries/{}/", self.path())
    }
}

fn expired(id: Uuid) -> String {
    format!("iceberg-replay/expired/{id}")
}

fn queue(scope: Scope) -> String {
    format!(
        "iceberg-replay/due/{}/{}/",
        scope.ownership, scope.placement
    )
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Sweep {
    pub bucket: Bucket,
    pub due_ms: i64,
    pub objects_removed: bool,
}

impl Sweep {
    fn key(self, scope: Scope) -> String {
        format!("{}{:020}/{}", queue(scope), self.due_ms, self.bucket.path())
    }
}

fn schedule(cx: &Transaction<'_>, scope: Scope, bucket: Bucket, at: i64) -> Result<()> {
    // The window starts at reservation. Drain in-flight requests and allow
    // clock skew before reclaiming any immutable results for that minute.
    let sweep = Sweep {
        bucket,
        due_ms: at.saturating_add(WINDOW + 10 * MINUTE),
        objects_removed: false,
    };
    cx.put_document(&sweep.key(scope), &sweep)
}

pub(super) fn finish(cx: &Transaction<'_>, scope: Scope, id: Uuid) -> Result<()> {
    let bucket = Bucket::Job(id);
    if !cx
        .documents_after::<bool>(&bucket.entries(), None, 1)?
        .is_empty()
    {
        schedule(cx, scope, bucket, cx.now_ms())?;
    }
    Ok(())
}

pub(super) fn oldest(cx: &Transaction<'_>, scope: Scope) -> Result<Option<Sweep>> {
    Ok(cx
        .documents_after::<Sweep>(&queue(scope), None, 1)?
        .into_iter()
        .next()
        .map(|(_, sweep)| sweep))
}

pub(crate) fn job_id(id: Uuid) -> (Uuid, [u8; 32]) {
    let digest = blake3::derive_key("Crab Iceberg snapshot expiration job v1", id.as_bytes());
    let mut key = [0; 16];
    key.copy_from_slice(&digest[..16]);
    (Uuid::from_bytes(key), digest)
}

pub(crate) struct Reserve;

impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 705;
    type Input = (commands::Reservation, Source);
    type Output = Option<commands::Outcome>;

    fn execute(
        cx: &mut Transaction<'_>,
        (input, source): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let binding = &input.binding;
        if binding.kind != commands::Kind::Iceberg {
            return Err(Error::Invalid("Expected an Iceberg reservation"));
        }
        let scope = Scope {
            ownership: binding.target.ownership_epoch,
            placement: binding.target.placement_generation,
        };
        let id = binding.id;
        let now = cx.now_ms();
        let bucket = match source {
            Source::Maintenance => Bucket::Job(id),
            Source::Rest(_) | Source::Browser => {
                Bucket::Minute(scope.ownership, scope.placement, now / MINUTE)
            }
        };
        let fresh = match source {
            Source::Rest(seconds) => {
                let issued = i64::try_from(seconds)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(1000);
                issued >= now.saturating_sub(WINDOW) && issued <= now.saturating_add(5 * MINUTE)
            }
            // Random browser IDs carry no issuance time. Retain only a bit
            // after expiry so a delayed retry cannot become a new command.
            Source::Browser => cx.document::<bool>(&expired(id))?.is_none(),
            Source::Maintenance => super::iceberg_maintenance::active(cx, scope)? == Some(id),
        };
        if !fresh
            && cx
                .document::<commands::Record>(&commands::key(id))?
                .is_none()
        {
            return Ok(MutationResult::Rejected(None));
        }
        let record = match commands::reserve(cx, input, Some(bucket))? {
            MutationResult::Rejected(commands::Outcome::Saved(record))
                if matches!(record.replay_bucket, Some(Bucket::Minute(..)))
                    && now.saturating_sub((record.seconds as i64).saturating_mul(1000))
                        > WINDOW + 1000 =>
            {
                return Ok(MutationResult::Rejected(None));
            }
            MutationResult::Rejected(result) => return Ok(MutationResult::Rejected(Some(result))),
            MutationResult::Success(commands::Outcome::Saved(record)) => record,
            MutationResult::Success(_) => return Err(Error::Invalid("Missing replay reservation")),
        };
        if let Bucket::Minute(_, _, minute) = bucket {
            schedule(cx, scope, bucket, (minute + 1) * MINUTE)?;
        }
        cx.put_document(
            &format!("{}{id}", bucket.entries()),
            &matches!(source, Source::Browser),
        )?;
        Ok(MutationResult::Success(Some(commands::Outcome::Saved(
            record,
        ))))
    }
}

fn retired_key(scope: Scope) -> String {
    format!(
        "iceberg-replay/retired/{}/{}",
        scope.ownership, scope.placement
    )
}

pub(super) fn retired(cx: &Transaction<'_>, scope: Scope) -> Result<u64> {
    Ok(cx.document(&retired_key(scope))?.unwrap_or_default())
}

pub(crate) struct Reclaim;

impl Mutation for Reclaim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 706;
    type Input = (Scope, Sweep);
    type Output = ();

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, mut sweep): Self::Input,
    ) -> Result<MutationResult<()>> {
        let key = sweep.key(scope);
        if cx.now_ms() < sweep.due_ms || cx.document::<Sweep>(&key)?.is_none() {
            return Ok(MutationResult::Rejected(()));
        }
        let prefix = sweep.bucket.entries();
        let entries = cx.documents_after::<bool>(&prefix, None, PAGE + 1)?;
        if entries.len() > PAGE {
            sweep.objects_removed = true;
            cx.put_document(&key, &sweep)?;
        } else {
            cx.delete_document(&key)?;
        }
        // Count only reservations removed in this transaction. A retried
        // object deletion cannot establish how many physical bytes were freed.
        let count = entries.len().min(PAGE) as u64;
        let total = retired(cx, scope)?.saturating_add(count);
        cx.put_document(&retired_key(scope), &total)?;
        for (entry, opaque) in entries.into_iter().take(PAGE) {
            let id = Uuid::parse_str(&entry[prefix.len()..])
                .map_err(|_| Error::Invalid("Invalid replay entry"))?;
            if opaque {
                cx.put_document(&expired(id), &true)?;
            }
            cx.delete_document(&commands::key(id))?;
            cx.delete_document(&entry)?;
        }
        cx.put_document(&last_key(scope), &cx.now_ms())?;
        Ok(MutationResult::Success(()))
    }
}

pub(super) fn last_key(scope: Scope) -> String {
    format!(
        "iceberg-replay/last/{}/{}",
        scope.ownership, scope.placement
    )
}
