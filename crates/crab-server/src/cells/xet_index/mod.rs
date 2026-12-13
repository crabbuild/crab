//! Durable, repository-scoped placement projections of verified Xet catalogs.

use std::{collections::BTreeSet, fmt};

use crab_metadata::capsule_protocol::XorbCatalogEntry;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Error, Result,
    application::{
        Mutation, MutationResult, Read, SqlValue, Transaction, invoke_mutation, invoke_read,
    },
};

pub(super) const CLASS: &str = "XetIndex";
pub(super) const NAMESPACE: &str = "XET_INDEXES";
pub(super) const INDEX_BYTES: u64 = 5_000_000_000;
pub(crate) const CHUNK_BATCH: usize = 2048;
const IDENTITY: &str = "xet-index/v1/partition";
const REVISION: &str = "xet-index/v1/revision";
const EPOCH: &str = "xet-index/v1/epoch";
const PREFIX_BITS: u8 = 4;
const MAX_MEMBERS: usize = 8192;

pub(crate) type Hash = [u8; 32];

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(deny_unknown_fields)]
pub(crate) struct Partition {
    repository: Uuid,
    bits: u8,
    prefix: u32,
}

impl Partition {
    pub(crate) fn directory(repository: Uuid) -> Self {
        Self {
            repository,
            bits: 0,
            prefix: 0,
        }
    }

    pub(crate) fn for_key(repository: Uuid, key: &Hash) -> Self {
        Self {
            repository,
            bits: PREFIX_BITS,
            prefix: prefix(key, PREFIX_BITS),
        }
    }

    pub(crate) fn data_partitions(repository: Uuid) -> impl Iterator<Item = Self> {
        (0..(1 << PREFIX_BITS)).map(move |prefix| Self {
            repository,
            bits: PREFIX_BITS,
            prefix,
        })
    }

    pub(super) fn parse(path: &str) -> Result<Self> {
        let invalid = || Error::Invalid("invalid Xet index partition");
        let mut parts = path.split('/');
        let repository = parts
            .next()
            .and_then(|value| Uuid::try_parse(value).ok())
            .ok_or_else(invalid)?;
        let bits = parts
            .next()
            .and_then(|value| value.parse::<u8>().ok())
            .ok_or_else(invalid)?;
        let prefix = parts
            .next()
            .and_then(|value| u32::from_str_radix(value, 16).ok())
            .ok_or_else(invalid)?;
        let partition = Self {
            repository,
            bits,
            prefix,
        };
        if !partition.valid() || partition.to_string() != path {
            return Err(invalid());
        }
        Ok(partition)
    }

    fn valid(self) -> bool {
        (!self.repository.is_nil() || self.shared())
            && self.bits <= 32
            && u64::from(self.prefix) < (1_u64 << self.bits)
    }

    fn contains(self, key: &Hash) -> bool {
        self.bits != 0 && self.prefix == prefix(key, self.bits)
    }
}

fn prefix(hash: &Hash, bits: u8) -> u32 {
    let [first, second, third, fourth, ..] = *hash;
    u32::from_be_bytes([first, second, third, fourth]) >> (32 - bits)
}

impl fmt::Display for Partition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{:08x}", self.repository, self.bits, self.prefix)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Position {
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
pub(crate) struct Ticket {
    epoch: u64,
    revision: u64,
}

impl Ticket {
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
pub(crate) enum Plan {
    Ready(Ticket),
    Build {
        ticket: Ticket,
        after: Option<Position>,
    },
}

pub(crate) struct Current;

pub(crate) struct Begin;

pub(crate) struct Publish;

impl Read for Current {
    const CLASS: &str = CLASS;
    const ID: u32 = 1;
    type Input = Position;
    type Output = Option<Ticket>;

    fn execute(context: &mut Transaction<'_>, position: Position) -> Result<Self::Output> {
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
    const ID: u32 = 2;
    type Input = Position;
    type Output = Plan;

    fn execute(context: &mut Transaction<'_>, position: Position) -> Result<MutationResult<Plan>> {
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
    const ID: u32 = 3;
    type Input = Ticket;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, ticket: Ticket) -> Result<MutationResult<bool>> {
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
pub(crate) enum Rows {
    Chunks(Vec<(Hash, Hash)>),
    Xorb(Hash, XorbCatalogEntry),
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct WriteBatch {
    pub ticket: Ticket,
    pub rows: Rows,
}

pub(crate) struct Write;

impl Mutation for Write {
    const CLASS: &str = CLASS;
    const ID: u32 = 4;
    type Input = WriteBatch;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, batch: WriteBatch) -> Result<MutationResult<bool>> {
        let partition = partition(context)?;
        batch.ticket.validate()?;
        let epoch = context.document::<u64>(EPOCH)?.unwrap_or_default();
        if batch.ticket.epoch < epoch {
            return Ok(MutationResult::Rejected(false));
        }
        if batch.ticket.epoch > epoch {
            context.query("DELETE FROM xet_chunks", &[])?;
            context.query("DELETE FROM xet_xorbs", &[])?;
            context.put_document(EPOCH, &batch.ticket.epoch)?;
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
pub(crate) struct PlacementQuery {
    pub ticket: Ticket,
    pub hash: Hash,
}

pub(crate) struct Chunk;

pub(crate) struct Xorb;

impl Read for Chunk {
    const CLASS: &str = CLASS;
    const ID: u32 = 5;
    type Input = PlacementQuery;
    type Output = Option<Hash>;

    fn execute(context: &mut Transaction<'_>, query: PlacementQuery) -> Result<Self::Output> {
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
    const ID: u32 = 6;
    type Input = PlacementQuery;
    type Output = Option<XorbCatalogEntry>;

    fn execute(context: &mut Transaction<'_>, query: PlacementQuery) -> Result<Self::Output> {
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
pub(crate) struct FileIdentity {
    pub hash: Hash,
    pub sha256: Hash,
    pub size: u64,
}

pub(crate) struct RecordFileIdentities;

pub(crate) struct FileIdentities;

pub(crate) struct FilesBySha;

impl Read for FilesBySha {
    const CLASS: &str = CLASS;
    const ID: u32 = 9;
    type Input = Vec<Hash>;
    type Output = Vec<FileIdentity>;

    fn execute(context: &mut Transaction<'_>, hashes: Self::Input) -> Result<Self::Output> {
        if partition(context)?.bits == 0 || !(1..=CHUNK_BATCH).contains(&hashes.len()) {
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
            match result.rows.first().map(Vec::as_slice) {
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
pub(crate) struct CopySource {
    pub repository: Uuid,
    pub source_epoch: u32,
    pub target_epoch: u32,
    pub identity: FileIdentity,
}

pub(crate) struct RecordCopies;

pub(crate) struct StagedCopies;

impl Mutation for RecordCopies {
    const CLASS: &str = CLASS;
    const ID: u32 = 10;
    type Input = (Uuid, Vec<CopySource>);
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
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
    const ID: u32 = 11;
    type Input = (Uuid, Vec<Hash>);
    type Output = Vec<CopySource>;

    fn execute(
        context: &mut Transaction<'_>,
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
            match result.rows.first().map(Vec::as_slice) {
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
    const ID: u32 = 7;
    type Input = Vec<FileIdentity>;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, entries: Self::Input) -> Result<MutationResult<()>> {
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
    const ID: u32 = 8;
    type Input = Vec<Hash>;
    type Output = Vec<FileIdentity>;

    fn execute(context: &mut Transaction<'_>, hashes: Self::Input) -> Result<Self::Output> {
        check_identity_batch(context, hashes.len(), hashes.iter())?;
        hashes
            .into_iter()
            .filter_map(|hash| file_identity(context, hash).transpose())
            .collect()
    }
}

fn check_identity_batch<'a>(
    context: &Transaction<'_>,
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

fn file_identity(context: &Transaction<'_>, hash: Hash) -> Result<Option<FileIdentity>> {
    let result = context.query(
        "SELECT sha256, size FROM xet_file_identities WHERE hash = ?",
        &[SqlValue::Blob(hash.into())],
    )?;
    let invalid = || Error::Invalid("stored Xet file identity is invalid");
    match result.rows.into_iter().next().as_deref() {
        None => Ok(None),
        Some([SqlValue::Blob(sha256), SqlValue::Integer(size)]) => {
            let sha256 = sha256.as_slice().try_into().map_err(|_| invalid())?;
            let size = u64::try_from(*size).map_err(|_| invalid())?;
            Ok(Some(FileIdentity { hash, sha256, size }))
        }
        Some(_) => Err(invalid()),
    }
}

fn lookup(context: &Transaction<'_>, query: PlacementQuery, sql: &str) -> Result<Option<Vec<u8>>> {
    if !partition(context)?.contains(&query.hash) {
        return Err(Error::Invalid("Xet lookup belongs to another partition"));
    }
    query.ticket.validate()?;
    if context.document::<u64>(EPOCH)? != Some(query.ticket.epoch) {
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
        .rows
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next())
    {
        None => Ok(None),
        Some(SqlValue::Blob(bytes)) => Ok(Some(bytes)),
        Some(_) => Err(Error::Invalid("stored Xet lookup row is invalid")),
    }
}

fn partition(context: &Transaction<'_>) -> Result<Partition> {
    context
        .document::<Partition>(IDENTITY)?
        .filter(|partition| !partition.shared())
        .ok_or(Error::NotInitialized)
}

fn directory(context: &Transaction<'_>) -> Result<()> {
    if partition(context)?.bits != 0 {
        return Err(Error::Invalid(
            "Xet index publication belongs to the directory partition",
        ));
    }
    Ok(())
}

fn snapshot(context: &Transaction<'_>, slot: &str) -> Result<Option<Snapshot>> {
    let result = context.query(
        "SELECT snapshot FROM xet_catalog_positions WHERE slot = ?",
        &[SqlValue::Text(slot.to_owned())],
    )?;
    match result.rows.first().map(Vec::as_slice) {
        None => Ok(None),
        Some([SqlValue::Blob(bytes)]) => Ok(Some(serde_json::from_slice(bytes)?)),
        _ => Err(Error::Invalid("stored Xet catalog position is invalid")),
    }
}

fn save(context: &Transaction<'_>, slot: &str, snapshot: &Snapshot) -> Result<()> {
    context.query(
        "INSERT INTO xet_catalog_positions (slot, snapshot) VALUES (?, ?) ON CONFLICT(slot) DO UPDATE SET snapshot = excluded.snapshot",
        &[SqlValue::Text(slot.to_owned()), SqlValue::Blob(serde_json::to_vec(snapshot)?)],
    )?;
    Ok(())
}

fn sql_revision(revision: u64) -> Result<i64> {
    i64::try_from(revision).map_err(|_| Error::Invalid("Xet index revision exceeds its bound"))
}

pub(super) fn initialize(
    context: &Transaction<'_>,
    address: Partition,
    create: bool,
) -> Result<()> {
    if !address.valid() {
        return Err(Error::Invalid("invalid Xet index partition"));
    }
    match context.document::<Partition>(IDENTITY)? {
        Some(actual) if actual == address => Ok(()),
        Some(_) => Err(Error::Invalid(
            "Xet index Cell does not own the requested prefix",
        )),
        None if create => {
            context.install_schema(include_str!("schema.sql"))?;
            context.put_document(IDENTITY, &address)
        }
        None => Err(Error::NotInitialized),
    }
}

pub(super) fn revision(context: &Transaction<'_>) -> Result<u64> {
    Ok(context.document(REVISION)?.unwrap_or_default())
}

fn advance(context: &Transaction<'_>) -> Result<u64> {
    let next = revision(context)?
        .checked_add(1)
        .ok_or(Error::Invalid("Xet index revision is exhausted"))?;
    context.put_document(REVISION, &next)?;
    Ok(next)
}

pub(super) fn dispatch_read(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<Value> {
    match operation {
        Current::ID => invoke_read::<Current>(context, input),
        Chunk::ID => invoke_read::<Chunk>(context, input),
        Xorb::ID => invoke_read::<Xorb>(context, input),
        FileIdentities::ID => invoke_read::<FileIdentities>(context, input),
        FilesBySha::ID => invoke_read::<FilesBySha>(context, input),
        StagedCopies::ID => invoke_read::<StagedCopies>(context, input),
        Candidates::ID => invoke_read::<Candidates>(context, input),
        ReusedXorb::ID => invoke_read::<ReusedXorb>(context, input),
        PlanCandidates::ID => invoke_read::<PlanCandidates>(context, input),
        _ => Err(Error::Invalid("unknown Xet index read")),
    }
}

pub(super) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    match operation {
        Begin::ID => invoke_mutation::<Begin>(context, input),
        Publish::ID => invoke_mutation::<Publish>(context, input),
        Write::ID => invoke_mutation::<Write>(context, input),
        RecordFileIdentities::ID => invoke_mutation::<RecordFileIdentities>(context, input),
        RecordCopies::ID => invoke_mutation::<RecordCopies>(context, input),
        RecordCandidates::ID => invoke_mutation::<RecordCandidates>(context, input),
        OfferXorb::ID => invoke_mutation::<OfferXorb>(context, input),
        PublishCandidates::ID => invoke_mutation::<PublishCandidates>(context, input),
        _ => Err(Error::Invalid("unknown Xet index mutation")),
    }
}

#[cfg(test)]
mod tests;

mod sharing;
pub(crate) use sharing::{
    CANDIDATE_PAGE, CandidatePlan, Candidates, OfferXorb, PlanCandidates, PublishCandidates,
    RecordCandidates, ReusedXorb, XORB_REUSE_SECONDS, XorbOffer,
};
