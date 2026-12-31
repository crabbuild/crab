use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::Partition;
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
};

const PAGE_PINS: &str = "catalog/v1/page-pins/";
const SWEEP_REVISION: &str = "catalog/v1/snapshot-sweep-revision";
const SWEEP_BATCH: usize = 32;
pub(crate) const PAGE_BYTES: usize = 16 * 1024;
// A fully escaped page can expand by six bytes per input byte. This batch
// stays within the 2 MiB reply envelope even at that bound.
pub(crate) const PAGE_BATCH: usize = 16;
pub(crate) const SHARD_COUNT: u16 = 64;
pub(crate) const MAX_PAGES: usize = 1024;

#[derive(Deserialize, Serialize)]
pub(crate) struct PageSelection {
    pub(crate) shard: u16,
    pub(crate) digests: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Page {
    pub(crate) digest: String,
    pub(crate) text: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct StagedPages {
    pub(crate) shard: u16,
    pub(crate) staged_from: Option<u64>,
    pub(crate) pages: Vec<Page>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Sweep {
    pub(crate) shard: u16,
    pub(crate) revision: u64,
    pub(crate) retained: Vec<String>,
    pub(crate) after: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct AuditKey {
    pub(crate) shard: u16,
    pub(crate) revision: u64,
    pub(crate) id: Uuid,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct AuditIndex {
    pub(crate) key: AuditKey,
    pub(crate) pages: Vec<String>,
}

fn audit_path(key: AuditKey) -> Result<String> {
    if key.shard == 0 || key.shard > SHARD_COUNT || key.revision == 0 || key.id.is_nil() {
        return Err(Error::Invalid("invalid catalog audit address"));
    }
    Ok(format!("catalog/v1/audit/{}-{}", key.revision, key.id))
}

pub(super) fn page_path(digest: &str) -> Result<String> {
    if !valid_digest(digest) {
        return Err(Error::Invalid("invalid catalog snapshot page address"));
    }
    Ok(format!("catalog/v1/pages/{digest}"))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) struct ReadPages;

impl Read for ReadPages {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 3;
    type Input = PageSelection;
    type Output = Option<Vec<String>>;

    fn execute(context: &mut Transaction<'_>, input: PageSelection) -> Result<Self::Output> {
        validate_batch(input.shard, input.digests.len())?;
        let mut pages = Vec::with_capacity(input.digests.len());
        for digest in input.digests {
            let Some(page) = context.document(&page_path(&digest)?)? else {
                return Ok(None);
            };
            pages.push(page);
        }
        Ok(Some(pages))
    }
}

fn validate_batch(shard: u16, size: usize) -> Result<()> {
    if shard > SHARD_COUNT || !(1..=PAGE_BATCH).contains(&size) {
        return Err(Error::Invalid("invalid catalog snapshot page batch"));
    }
    Ok(())
}

pub(crate) struct PutPages;

impl Mutation for PutPages {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 2;
    type Input = StagedPages;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: StagedPages) -> Result<MutationResult<()>> {
        validate_batch(input.shard, input.pages.len())?;
        if let Some(base) = input.staged_from
            && base < context.document::<u64>(SWEEP_REVISION)?.unwrap_or(0)
        {
            // This generation can no longer commit. A delayed writer
            // cannot recreate pages behind the collector's cursor.
            return Ok(MutationResult::Success(()));
        }
        for page in input.pages {
            let path = page_path(&page.digest)?;
            if page.text.len() > PAGE_BYTES
                || blake3::hash(page.text.as_bytes()).to_hex().as_str() != page.digest
            {
                return Err(Error::Invalid("invalid catalog snapshot page content"));
            }
            let pin = format!("{PAGE_PINS}{}", page.digest);
            let already_present = context.document::<String>(&path)?.is_some();
            match input.staged_from {
                // An audit page is retained before its index is sealed. Once its
                // pin is absent a snapshot writer cannot make it collectible again.
                None => {
                    context.delete_document(&pin)?;
                }
                Some(revision) => {
                    if let Some(previous) = context.document::<u64>(&pin)? {
                        context.put_document(&pin, &revision.max(previous))?;
                    } else if !already_present {
                        context.put_document(&pin, &revision)?;
                    }
                }
            }
            if !already_present {
                context.put_document(&path, &page.text)?;
            }
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct SweepPages;

impl Mutation for SweepPages {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 5;
    type Input = Sweep;
    type Output = Option<String>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Sweep,
    ) -> Result<MutationResult<Option<String>>> {
        if input.shard > SHARD_COUNT
            || input.revision == 0
            || input.retained.len() > MAX_PAGES
            || input.retained.iter().any(|digest| !valid_digest(digest))
            || input
                .after
                .as_deref()
                .is_some_and(|digest| !valid_digest(digest))
        {
            return Err(Error::Invalid("invalid catalog page sweep"));
        }
        let previous = context.document::<u64>(SWEEP_REVISION)?.unwrap_or(0);
        if input.revision < previous {
            return Ok(MutationResult::Success(None));
        }
        if input.revision > previous {
            context.put_document(SWEEP_REVISION, &input.revision)?;
        }
        let after = input.after.map(|digest| format!("{PAGE_PINS}{digest}"));
        let batch = context.documents_after::<u64>(PAGE_PINS, after.as_deref(), SWEEP_BATCH)?;
        let retained: std::collections::BTreeSet<_> =
            input.retained.iter().map(String::as_str).collect();
        // A retired generation cannot commit. Current writers pin their
        // pages here before attempting to prepare or install the new head.
        for (pin, staged_from) in &batch {
            let digest = &pin[PAGE_PINS.len()..];
            if *staged_from < input.revision && !retained.contains(digest) {
                context.delete_document(&page_path(digest)?)?;
                context.delete_document(pin)?;
            }
        }
        let next = batch
            .last()
            .filter(|_| batch.len() == SWEEP_BATCH)
            .map(|(pin, _)| pin[PAGE_PINS.len()..].to_owned());
        Ok(MutationResult::Success(next))
    }
}

pub(crate) struct ReadAudit;

impl Read for ReadAudit {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 4;
    type Input = AuditKey;
    type Output = Option<Vec<String>>;

    fn execute(context: &mut Transaction<'_>, key: AuditKey) -> Result<Self::Output> {
        context.document(&audit_path(key)?)
    }
}

pub(crate) struct SealAudit;

impl Mutation for SealAudit {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 4;
    type Input = AuditIndex;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: AuditIndex) -> Result<MutationResult<bool>> {
        if input.pages.is_empty()
            || input.pages.len() > MAX_PAGES
            || !input.pages.iter().all(|page| valid_digest(page))
        {
            return Err(Error::Invalid("invalid catalog audit pages"));
        }
        let path = audit_path(input.key)?;
        if let Some(previous) = context.document::<Vec<String>>(&path)? {
            return Ok(if previous == input.pages {
                MutationResult::Success(true)
            } else {
                MutationResult::Rejected(false)
            });
        }
        context.put_document(&path, &input.pages)?;
        Ok(MutationResult::Success(true))
    }
}

pub(super) fn dispatch_read(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<Value> {
    match (partition, operation) {
        (Partition::Snapshot(shard), <ReadPages as Read>::ID) => {
            let selection: PageSelection = serde_json::from_value(input)?;
            if selection.shard != shard {
                return Err(Error::Invalid("catalog page belongs to another shard"));
            }
            Ok(serde_json::to_value(ReadPages::execute(
                context, selection,
            )?)?)
        }
        (Partition::Snapshot(shard), <ReadAudit as Read>::ID) => {
            let key: AuditKey = serde_json::from_value(input)?;
            if key.shard != shard {
                return Err(Error::Invalid(
                    "catalog audit record belongs to another shard",
                ));
            }
            Ok(serde_json::to_value(ReadAudit::execute(context, key)?)?)
        }
        _ => Err(Error::Invalid(
            "catalog snapshot read belongs to another partition",
        )),
    }
}

pub(super) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    match (partition, operation) {
        (Partition::Snapshot(shard), <PutPages as Mutation>::ID) => {
            let batch: StagedPages = serde_json::from_value(input)?;
            if batch.shard != shard || batch.staged_from.is_some() {
                return Err(Error::Invalid("catalog page belongs to another shard"));
            }
            PutPages::execute(context, batch)?;
            Ok(MutationResult::Success(Value::Null))
        }
        (Partition::Snapshot(shard), <SealAudit as Mutation>::ID) => {
            let index: AuditIndex = serde_json::from_value(input)?;
            if index.key.shard != shard {
                return Err(Error::Invalid(
                    "catalog audit record belongs to another shard",
                ));
            }
            Ok(match SealAudit::execute(context, index)? {
                MutationResult::Success(true) => MutationResult::Success(Value::Bool(true)),
                _ => MutationResult::Rejected(Value::Bool(false)),
            })
        }
        _ => Err(Error::Invalid(
            "catalog snapshot write belongs to another partition",
        )),
    }
}
