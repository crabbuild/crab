use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{Partition, advance, bump_revision, revision};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
};

const HEAD: &str = "catalog/v1/manifest";
pub(crate) const PAGE_BYTES: usize = 16 * 1024;
pub(crate) const SHARD_COUNT: u16 = 64;
pub(crate) const MAX_PAGES: usize = 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub(crate) struct Manifest(pub(crate) BTreeMap<u16, Vec<String>>);

#[derive(Deserialize, Serialize)]
pub(crate) struct PageKey {
    pub(crate) shard: u16,
    pub(crate) digest: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Page {
    pub(crate) key: PageKey,
    pub(crate) text: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Commit {
    pub(crate) expected: u64,
    pub(crate) manifest: Manifest,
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

fn page_path(key: &PageKey) -> Result<String> {
    if key.shard > SHARD_COUNT || !valid_digest(&key.digest) {
        return Err(Error::Invalid("invalid catalog snapshot page address"));
    }
    Ok(format!("catalog/v1/pages/{}", key.digest))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) struct ReadManifest;
impl Read for ReadManifest {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 2;
    type Input = ();
    type Output = Manifest;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Manifest> {
        Ok(context.document(HEAD)?.unwrap_or_default())
    }
}

pub(crate) struct ReadPage;
impl Read for ReadPage {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 3;
    type Input = PageKey;
    type Output = Option<String>;

    fn execute(context: &mut Transaction<'_>, input: PageKey) -> Result<Option<String>> {
        context.document(&page_path(&input)?)
    }
}

pub(crate) struct PutPage;
impl Mutation for PutPage {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 2;
    type Input = Page;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, page: Page) -> Result<MutationResult<()>> {
        let path = page_path(&page.key)?;
        if page.text.len() > PAGE_BYTES
            || blake3::hash(page.text.as_bytes()).to_hex().as_str() != page.key.digest
        {
            return Err(Error::Invalid("invalid catalog snapshot page content"));
        }
        // Equal addresses identify equal immutable data. Reusing pages keeps
        // unchanged shards out of the publication path.
        if context.document::<String>(&path)?.is_none() {
            context.put_document(&path, &page.text)?;
        }
        Ok(MutationResult::Success(()))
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

pub(crate) struct CommitManifest;
impl Mutation for CommitManifest {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 3;
    type Input = Commit;
    type Output = Option<u64>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Commit,
    ) -> Result<MutationResult<Option<u64>>> {
        if revision(context)? != input.expected {
            return Ok(MutationResult::Rejected(None));
        }
        let shards = &input.manifest.0;
        if !shards.contains_key(&0)
            || shards.values().map(Vec::len).sum::<usize>() > MAX_PAGES
            || shards.iter().any(|(&shard, pages)| {
                shard > SHARD_COUNT
                    || pages.is_empty()
                    || !pages.iter().all(|page| valid_digest(page))
            })
        {
            return Err(Error::Invalid("invalid catalog snapshot manifest"));
        }
        context.put_document(HEAD, &input.manifest)?;
        bump_revision(context)?;
        Ok(MutationResult::Success(Some(advance(input.expected)?)))
    }
}

pub(super) fn dispatch_read(
    context: &mut Transaction<'_>,
    partition: Partition,
    operation: u32,
    input: Value,
) -> Result<Value> {
    match (partition, operation) {
        (Partition::Manifest, <ReadManifest as Read>::ID) => {
            crate::cells::application::invoke_read::<ReadManifest>(context, input)
        }
        (Partition::Snapshot(shard), <ReadPage as Read>::ID) => {
            let key: PageKey = serde_json::from_value(input)?;
            if key.shard != shard {
                return Err(Error::Invalid("catalog page belongs to another shard"));
            }
            Ok(serde_json::to_value(ReadPage::execute(context, key)?)?)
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
        (Partition::Manifest, <CommitManifest as Mutation>::ID) => {
            crate::cells::application::invoke_mutation::<CommitManifest>(context, input)
        }
        (Partition::Snapshot(shard), <PutPage as Mutation>::ID) => {
            let page: Page = serde_json::from_value(input)?;
            if page.key.shard != shard {
                return Err(Error::Invalid("catalog page belongs to another shard"));
            }
            PutPage::execute(context, page)?;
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
