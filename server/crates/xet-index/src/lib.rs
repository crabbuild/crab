//! Durable, repository-scoped placement projections of verified Xet catalogs.

pub use crab_server_cell_protocol::xet_index::{Hash, Partition};
use std::collections::BTreeSet;

use crab_metadata::capsule_protocol::XorbCatalogEntry;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use cellule_native::sql::Value as SqlValue;
use crab_server_cell_application::{
    Mutation, MutationResult, OperationId, Read, Registered, invoke_mutation, invoke_read,
};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid Xet index request: {0}")]
    Invalid(&'static str),
    #[error("Xet index requires initialization")]
    NotInitialized,
    #[error("Xet index JSON encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("Xet index storage failed")]
    Storage(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Operations on the caller's existing transaction. Counters and partition
/// identity share its commit boundary with SQL placements and command receipts.
pub trait Store {
    fn query(&self, sql: &str, parameters: &[SqlValue]) -> Result<Vec<Vec<SqlValue>>>;

    fn install_schema(&self, schema: &str) -> Result<()>;

    fn partition(&self, key: &str) -> Result<Option<Partition>>;

    fn put_partition(&self, key: &str, value: &Partition) -> Result<()>;

    fn counter(&self, key: &str) -> Result<Option<u64>>;

    fn put_counter(&self, key: &str, value: &u64) -> Result<()>;

    fn now_ms(&self) -> i64;
}

pub use crab_server_cell_protocol::bindings::{
    XET_INDEX_CLASS as CLASS, XET_INDEX_NAMESPACE as NAMESPACE,
};
pub const INDEX_BYTES: u64 = 5_000_000_000;
pub const CHUNK_BATCH: usize = 2048;
const IDENTITY: &str = "xet-index/v1/partition";
const REVISION: &str = "xet-index/v1/revision";
const EPOCH: &str = "xet-index/v1/epoch";
const MAX_MEMBERS: usize = 8192;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub root: String,
    pub members: BTreeSet<String>,
}

impl Position {
    fn extends(&self, previous: &Self) -> bool {
        self.root == previous.root && previous.members.is_subset(&self.members)
    }

    fn validate(&self) -> Result<()> {
        let is_hash = |key: &str| {
            key.len() == 64
                && key
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        };
        if self.members.len() > MAX_MEMBERS
            || !is_hash(&self.root)
            || self.members.iter().any(|key| !is_hash(key))
        {
            return Err(Error::Invalid("invalid Xet index catalog position"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Ticket {
    epoch: u64,
    revision: u64,
}

impl Ticket {
    pub fn epoch(self) -> u64 {
        self.epoch
    }

    fn validate(self) -> Result<()> {
        if self.epoch == 0 || self.revision < self.epoch {
            return Err(Error::Invalid("invalid Xet index publication ticket"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Snapshot {
    position: Position,
    ticket: Ticket,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum Plan {
    Ready(Ticket),
    Build {
        ticket: Ticket,
        after: Option<Position>,
    },
}

pub struct Current;

pub struct Begin;

pub struct Publish;

impl Read for Current {
    const CLASS: &str = CLASS;
    type Input = Position;
    type Output = Option<Ticket>;

    fn execute(context: &mut Self::Context<'_>, position: Position) -> Result<Self::Output> {
        directory(context)?;
        let ready = snapshot(context, "ready")?;
        let working = snapshot(context, "working")?;
        Ok(ready
            .filter(|ready| {
                ready.position == position
                    && working
                        .as_ref()
                        .is_some_and(|work| work.ticket.epoch == ready.ticket.epoch)
            })
            .map(|ready| ready.ticket))
    }
}

impl Mutation for Begin {
    const CLASS: &str = CLASS;
    type Input = Position;
    type Output = Plan;

    fn execute(
        context: &mut Self::Context<'_>,
        position: Position,
    ) -> Result<MutationResult<Plan>> {
        directory(context)?;
        position.validate()?;
        let ready = snapshot(context, "ready")?;
        let working = snapshot(context, "working")?;
        if let Some(ready) = &ready
            && ready.position == position
            && working
                .as_ref()
                .is_some_and(|work| work.ticket.epoch == ready.ticket.epoch)
        {
            return Ok(MutationResult::Success(Plan::Ready(ready.ticket)));
        }
        let ticket = match working {
            Some(work) if work.position == position => work.ticket,
            previous => {
                let revision = advance(context)?;
                // An incompatible abandoned build may have written rows that
                // were never published. Start a new epoch to fence them out.
                let epoch = previous
                    .filter(|work| position.extends(&work.position))
                    .map_or(revision, |work| work.ticket.epoch);
                let ticket = Ticket { epoch, revision };
                save(context, "working", &Snapshot { position, ticket })?;
                ticket
            }
        };
        let after = ready
            .filter(|ready| ready.ticket.epoch == ticket.epoch)
            .map(|ready| ready.position);
        Ok(MutationResult::Success(Plan::Build { ticket, after }))
    }
}

impl Mutation for Publish {
    const CLASS: &str = CLASS;
    type Input = Ticket;
    type Output = bool;

    fn execute(context: &mut Self::Context<'_>, ticket: Ticket) -> Result<MutationResult<bool>> {
        directory(context)?;
        let Some(work) = snapshot(context, "working")?.filter(|work| work.ticket == ticket) else {
            return Ok(MutationResult::Rejected(false));
        };
        save(context, "ready", &work)?;
        advance(context)?;
        Ok(MutationResult::Success(true))
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub enum Rows {
    Chunks(Vec<(Hash, Hash)>),
    Xorb(Hash, XorbCatalogEntry),
}

#[derive(Clone, Deserialize, Serialize)]
pub struct WriteBatch {
    pub ticket: Ticket,
    pub rows: Rows,
}

pub struct Write;

impl Mutation for Write {
    const CLASS: &str = CLASS;
    type Input = WriteBatch;
    type Output = bool;

    fn execute(context: &mut Self::Context<'_>, batch: WriteBatch) -> Result<MutationResult<bool>> {
        let partition = partition(context)?;
        batch.ticket.validate()?;
        let epoch = context.counter(EPOCH)?.unwrap_or_default();
        if batch.ticket.epoch < epoch {
            return Ok(MutationResult::Rejected(false));
        }
        if batch.ticket.epoch > epoch {
            context.query("DELETE FROM xet_chunks", &[])?;
            context.query("DELETE FROM xet_xorbs", &[])?;
            context.put_counter(EPOCH, &batch.ticket.epoch)?;
        }
        let revision = sql_revision(batch.ticket.revision)?;
        match batch.rows {
            Rows::Chunks(chunks) => {
                if chunks.is_empty()
                    || chunks.len() > CHUNK_BATCH
                    || chunks.iter().any(|(hash, _)| !partition.contains(hash))
                {
                    return Err(Error::Invalid(
                        "Xet chunk placements exceed the batch or partition bounds",
                    ));
                }
                for (hash, xorb) in chunks {
                    context.query(
                        "INSERT INTO xet_chunks (hash, xorb, first_revision) VALUES (?, ?, ?) ON CONFLICT (hash) DO NOTHING",
                        &[SqlValue::Blob(hash.into()), SqlValue::Blob(xorb.into()), SqlValue::Integer(revision)],
                    )?;
                }
            }
            Rows::Xorb(hash, entry) => {
                if !partition.contains(&hash) {
                    return Err(Error::Invalid(
                        "Xet descriptor belongs to another partition",
                    ));
                }
                context.query(
                    "INSERT INTO xet_xorbs (hash, descriptor, first_revision) VALUES (?, ?, ?) ON CONFLICT (hash) DO NOTHING",
                    &[SqlValue::Blob(hash.into()), SqlValue::Blob(serde_json::to_vec(&entry)?), SqlValue::Integer(revision)],
                )?;
            }
        }
        advance(context)?;
        Ok(MutationResult::Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub struct PlacementQuery {
    pub ticket: Ticket,
    pub hash: Hash,
}

pub struct Chunk;

pub struct Xorb;

impl Read for Chunk {
    const CLASS: &str = CLASS;
    type Input = PlacementQuery;
    type Output = Option<Hash>;

    fn execute(context: &mut Self::Context<'_>, query: PlacementQuery) -> Result<Self::Output> {
        lookup(
            context,
            query,
            "SELECT xorb FROM xet_chunks WHERE hash = ? AND first_revision <= ?",
        )?
        .map(|bytes| {
            bytes
                .try_into()
                .map_err(|_| Error::Invalid("invalid stored Xet placement"))
        })
        .transpose()
    }
}

impl Read for Xorb {
    const CLASS: &str = CLASS;
    type Input = PlacementQuery;
    type Output = Option<XorbCatalogEntry>;

    fn execute(context: &mut Self::Context<'_>, query: PlacementQuery) -> Result<Self::Output> {
        lookup(
            context,
            query,
            "SELECT descriptor FROM xet_xorbs WHERE hash = ? AND first_revision <= ?",
        )?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(Error::from))
        .transpose()
    }
}

// File identities record verified bytes. A catalog rebuild clears placements,
// but cannot change the identity of a file selected by its immutable hash.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FileIdentity {
    pub hash: Hash,
    pub sha256: Hash,
    pub size: u64,
}

pub struct RecordFileIdentities;

pub struct FileIdentities;

pub struct FilesBySha;

impl Read for FilesBySha {
    const CLASS: &str = CLASS;
    type Input = Vec<Hash>;
    type Output = Vec<FileIdentity>;

    fn execute(context: &mut Self::Context<'_>, hashes: Self::Input) -> Result<Self::Output> {
        if partition(context)?.is_directory() || !(1..=CHUNK_BATCH).contains(&hashes.len()) {
            return Err(Error::Invalid(
                "Xet file lookup exceeds the batch or partition bounds",
            ));
        }
        let mut found = Vec::new();
        for sha256 in hashes {
            let result = context.query(
                "SELECT hash, size FROM xet_file_identities WHERE sha256 = ? ORDER BY hash LIMIT 1",
                &[SqlValue::Blob(sha256.into())],
            )?;
            match result.first().map(Vec::as_slice) {
                None => {}
                Some([SqlValue::Blob(hash), SqlValue::Integer(size)]) => {
                    let invalid = || Error::Invalid("stored Xet file identity is invalid");
                    found.push(FileIdentity {
                        hash: hash.as_slice().try_into().map_err(|_| invalid())?,
                        sha256,
                        size: u64::try_from(*size).map_err(|_| invalid())?,
                    });
                }
                _ => return Err(Error::Invalid("stored Xet file identity is invalid")),
            }
        }
        Ok(found)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct CopySource {
    pub repository: Uuid,
    pub source_epoch: u32,
    pub target_epoch: u32,
    pub identity: FileIdentity,
}

pub struct RecordCopies;

pub struct StagedCopies;

impl Mutation for RecordCopies {
    const CLASS: &str = CLASS;
    type Input = (Uuid, Vec<CopySource>);
    type Output = ();

    fn execute(
        context: &mut Self::Context<'_>,
        (credential, copies): Self::Input,
    ) -> Result<MutationResult<()>> {
        check_identity_batch(
            context,
            copies.len(),
            copies.iter().map(|copy| &copy.identity.sha256),
        )?;
        if credential.is_nil() || copies.iter().any(|copy| copy.repository.is_nil()) {
            return Err(Error::Invalid("Xet copy authority is invalid"));
        }
        let now = context.now_ms();
        context.query(
            "DELETE FROM xet_copies WHERE (credential, sha256) IN (SELECT credential, sha256 FROM xet_copies WHERE expires_at_ms <= ? ORDER BY expires_at_ms LIMIT 256)",
            &[SqlValue::Integer(now)],
        )?;
        for source in copies {
            context.query(
                "INSERT INTO xet_copies (credential, sha256, source, expires_at_ms) VALUES (?, ?, ?, ?) ON CONFLICT (credential, sha256) DO UPDATE SET source = excluded.source, expires_at_ms = excluded.expires_at_ms",
                &[
                    SqlValue::Blob(credential.as_bytes().to_vec()),
                    SqlValue::Blob(source.identity.sha256.into()),
                    SqlValue::Blob(serde_json::to_vec(&source)?),
                    SqlValue::Integer(now.saturating_add(24 * 60 * 60 * 1000)),
                ],
            )?;
        }
        advance(context)?;
        Ok(MutationResult::Success(()))
    }
}

impl Read for StagedCopies {
    const CLASS: &str = CLASS;
    type Input = (Uuid, Vec<Hash>);
    type Output = Vec<CopySource>;

    fn execute(
        context: &mut Self::Context<'_>,
        (credential, hashes): Self::Input,
    ) -> Result<Self::Output> {
        check_identity_batch(context, hashes.len(), hashes.iter())?;
        let mut found = Vec::new();
        for hash in hashes {
            let result = context.query(
                "SELECT source FROM xet_copies WHERE credential = ? AND sha256 = ? AND expires_at_ms > ?",
                &[
                    SqlValue::Blob(credential.as_bytes().to_vec()),
                    SqlValue::Blob(hash.into()),
                    SqlValue::Integer(context.now_ms()),
                ],
            )?;
            match result.first().map(Vec::as_slice) {
                None => {}
                Some([SqlValue::Blob(bytes)]) => found.push(serde_json::from_slice(bytes)?),
                _ => return Err(Error::Invalid("stored Xet copy authority is invalid")),
            }
        }
        Ok(found)
    }
}

impl Mutation for RecordFileIdentities {
    const CLASS: &str = CLASS;
    type Input = Vec<FileIdentity>;
    type Output = ();

    fn execute(
        context: &mut Self::Context<'_>,
        entries: Self::Input,
    ) -> Result<MutationResult<()>> {
        check_identity_batch(
            context,
            entries.len(),
            entries.iter().map(|entry| &entry.hash),
        )?;
        for entry in entries {
            let size = i64::try_from(entry.size)
                .map_err(|_| Error::Invalid("Xet file size exceeds its bound"))?;
            context.query(
                "INSERT INTO xet_file_identities (hash, sha256, size) VALUES (?, ?, ?) ON CONFLICT (hash) DO NOTHING",
                &[
                    SqlValue::Blob(entry.hash.into()),
                    SqlValue::Blob(entry.sha256.into()),
                    SqlValue::Integer(size),
                ],
            )?;
            if file_identity(context, entry.hash)? != Some(entry) {
                return Err(Error::Invalid(
                    "verified identities conflict for a Xet file",
                ));
            }
        }
        advance(context)?;
        Ok(MutationResult::Success(()))
    }
}

impl Read for FileIdentities {
    const CLASS: &str = CLASS;
    type Input = Vec<Hash>;
    type Output = Vec<FileIdentity>;

    fn execute(context: &mut Self::Context<'_>, hashes: Self::Input) -> Result<Self::Output> {
        check_identity_batch(context, hashes.len(), hashes.iter())?;
        hashes
            .into_iter()
            .filter_map(|hash| file_identity(context, hash).transpose())
            .collect()
    }
}

fn check_identity_batch<'a>(
    context: &dyn Store,
    count: usize,
    mut keys: impl Iterator<Item = &'a Hash>,
) -> Result<()> {
    let partition = partition(context)?;
    if !(1..=CHUNK_BATCH).contains(&count) || keys.any(|hash| !partition.contains(hash)) {
        return Err(Error::Invalid(
            "Xet file identities exceed the batch or partition bounds",
        ));
    }
    Ok(())
}

fn file_identity(context: &dyn Store, hash: Hash) -> Result<Option<FileIdentity>> {
    let result = context.query(
        "SELECT sha256, size FROM xet_file_identities WHERE hash = ?",
        &[SqlValue::Blob(hash.into())],
    )?;
    let invalid = || Error::Invalid("stored Xet file identity is invalid");
    match result.into_iter().next().as_deref() {
        None => Ok(None),
        Some([SqlValue::Blob(sha256), SqlValue::Integer(size)]) => {
            let sha256 = sha256.as_slice().try_into().map_err(|_| invalid())?;
            let size = u64::try_from(*size).map_err(|_| invalid())?;
            Ok(Some(FileIdentity { hash, sha256, size }))
        }
        Some(_) => Err(invalid()),
    }
}

fn lookup(context: &dyn Store, query: PlacementQuery, sql: &str) -> Result<Option<Vec<u8>>> {
    if !partition(context)?.contains(&query.hash) {
        return Err(Error::Invalid("Xet lookup belongs to another partition"));
    }
    query.ticket.validate()?;
    if context.counter(EPOCH)? != Some(query.ticket.epoch) {
        return Ok(None);
    }
    let result = context.query(
        sql,
        &[
            SqlValue::Blob(query.hash.into()),
            SqlValue::Integer(sql_revision(query.ticket.revision)?),
        ],
    )?;
    match result
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next())
    {
        None => Ok(None),
        Some(SqlValue::Blob(bytes)) => Ok(Some(bytes)),
        Some(_) => Err(Error::Invalid("stored Xet lookup row is invalid")),
    }
}

fn partition(context: &dyn Store) -> Result<Partition> {
    context
        .partition(IDENTITY)?
        .filter(|partition| !partition.shared())
        .ok_or(Error::NotInitialized)
}

fn directory(context: &dyn Store) -> Result<()> {
    if !partition(context)?.is_directory() {
        return Err(Error::Invalid(
            "Xet index publication belongs to the directory partition",
        ));
    }
    Ok(())
}

fn snapshot(context: &dyn Store, slot: &str) -> Result<Option<Snapshot>> {
    let result = context.query(
        "SELECT snapshot FROM xet_catalog_positions WHERE slot = ?",
        &[SqlValue::Text(slot.to_owned())],
    )?;
    match result.first().map(Vec::as_slice) {
        None => Ok(None),
        Some([SqlValue::Blob(bytes)]) => Ok(Some(serde_json::from_slice(bytes)?)),
        _ => Err(Error::Invalid("stored Xet catalog position is invalid")),
    }
}

fn save(context: &dyn Store, slot: &str, snapshot: &Snapshot) -> Result<()> {
    context.query(
        "INSERT INTO xet_catalog_positions (slot, snapshot) VALUES (?, ?) ON CONFLICT(slot) DO UPDATE SET snapshot = excluded.snapshot",
        &[SqlValue::Text(slot.to_owned()), SqlValue::Blob(serde_json::to_vec(snapshot)?)],
    )?;
    Ok(())
}

fn sql_revision(revision: u64) -> Result<i64> {
    i64::try_from(revision).map_err(|_| Error::Invalid("Xet index revision exceeds its bound"))
}

pub fn initialize(context: &dyn Store, address: Partition, create: bool) -> Result<()> {
    if !address.valid() {
        return Err(Error::Invalid("invalid Xet index partition"));
    }
    match context.partition(IDENTITY)? {
        Some(actual) if actual == address => Ok(()),
        Some(_) => Err(Error::Invalid(
            "Xet index Cell does not own the requested prefix",
        )),
        None if create => {
            context.install_schema(include_str!("schema.sql"))?;
            context.put_partition(IDENTITY, &address)
        }
        None => Err(Error::NotInitialized),
    }
}

pub fn revision(context: &dyn Store) -> Result<u64> {
    Ok(context.counter(REVISION)?.unwrap_or_default())
}

fn advance(context: &dyn Store) -> Result<u64> {
    let next = revision(context)?
        .checked_add(1)
        .ok_or(Error::Invalid("Xet index revision is exhausted"))?;
    context.put_counter(REVISION, &next)?;
    Ok(next)
}

// Keep each wire name next to its dispatch arm. Reads and mutations
// have independent ID spaces, with collisions rejected by the compiler.
macro_rules! dispatch {
    (Read $function:ident, $unknown:literal; $($entries:tt)*) => {
        dispatch!(@impl false, $function, invoke_read, Value, $unknown, $($entries)*);
    };
    (Mutation $function:ident, $unknown:literal; $($entries:tt)*) => {
        dispatch!(@impl true, $function, invoke_mutation, MutationResult<Value>, $unknown, $($entries)*);
    };
    (@impl $write:literal, $function:ident, $invoke:ident, $output:ty, $unknown:literal, $($handler:ty => $name:literal),+ $(,)?) => {
        $(
            impl Registered<$write> for $handler {
                type Context<'a> = dyn Store + 'a;
                type Error = Error;
                const NAME: &'static str = $name;
            }
        )+
        pub fn $function(context: &mut dyn Store, operation: u32, input: Value) -> Result<$output> {
            #[deny(unreachable_patterns)]
            match operation {
                $(<$handler as OperationId<$write>>::ID => $invoke::<$handler>(context, input),)+
                _ => Err(Error::Invalid($unknown)),
            }
        }
    }
}

dispatch! {
    Read dispatch_read, "unknown Xet index read";
    Current => "xet_index.current",
    Chunk => "xet_index.chunk",
    Xorb => "xet_index.xorb",
    FileIdentities => "xet_index.file_identities",
    FilesBySha => "xet_index.files_by_sha",
    StagedCopies => "xet_index.staged_copies",
    Candidates => "xet_index.candidates",
    ReusedXorb => "xet_index.reused_xorb",
    PlanCandidates => "xet_index.plan_candidates",
}

dispatch! {
    Mutation dispatch_mutation, "unknown Xet index mutation";
    Begin => "xet_index.begin",
    Publish => "xet_index.publish",
    Write => "xet_index.write",
    RecordFileIdentities => "xet_index.record_file_identities",
    RecordCopies => "xet_index.record_copies",
    RecordCandidates => "xet_index.record_candidates",
    OfferXorb => "xet_index.offer_xorb",
    PublishCandidates => "xet_index.publish_candidates",
}

#[cfg(test)]
mod tests;

mod sharing;
pub use sharing::{
    CANDIDATE_PAGE, CandidatePlan, Candidates, OfferXorb, PlanCandidates, PublishCandidates,
    RecordCandidates, ReusedXorb, XORB_REUSE_SECONDS, XorbOffer,
};
