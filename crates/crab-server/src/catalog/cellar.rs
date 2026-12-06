use std::{collections::BTreeMap, sync::Arc};

use crab_storage::ETag;
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cells::{
    Address, CellClient, MutationIdentity,
    catalog::{
        Partition,
        snapshot::{
            AuditIndex, AuditKey, Commit, CommitManifest, Manifest, PAGE_BYTES, Page, PageKey,
            PutPage, ReadAudit, ReadManifest, ReadPage, SHARD_COUNT, SealAudit,
        },
    },
};

use super::{
    CatalogDocument, CatalogError, CatalogRecord, CatalogStore, MAX_CATALOG_BYTES, SCHEMA_VERSION,
    audit, deletion, import_recovery, membership_changes,
};

#[derive(Clone)]
pub(super) struct Loaded {
    pub(super) revision: u64,
    pub(super) document: Arc<CatalogDocument>,
    manifest: Arc<Manifest>,
    shards: Arc<BTreeMap<u16, Arc<str>>>,
}

// The top-level snapshot keeps the existing cross-record commit boundary for
// audit, namespace ownership, and authorization. Stable UUID shards keep
// unrelated entity bytes outside a write's durability path.
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Shard {
    repositories: Vec<CatalogRecord>,
    deleted: Vec<deletion::DeletedRepository>,
    retired: Vec<import_recovery::RetiredImport>,
    organization_audit: BTreeMap<Uuid, audit::Position>,
    pending_membership: BTreeMap<Uuid, membership_changes::Pending>,
    former_grants: BTreeMap<Uuid, BTreeMap<Uuid, membership_changes::FormerGrants>>,
}

fn shard(id: Uuid) -> u16 {
    let hash = blake3::hash(id.as_bytes());
    1 + u16::from(hash.as_bytes()[0]) % SHARD_COUNT
}

fn encode(document: &CatalogDocument) -> Result<BTreeMap<u16, Arc<str>>, CatalogError> {
    let mut head = document.clone();
    let mut shards = BTreeMap::<u16, Shard>::new();
    for record in std::mem::take(&mut head.repositories) {
        shards
            .entry(shard(record.id))
            .or_default()
            .repositories
            .push(record);
    }
    for record in std::mem::take(&mut head.deleted_repositories) {
        shards
            .entry(shard(record.repository.id))
            .or_default()
            .deleted
            .push(record);
    }
    for record in std::mem::take(&mut head.retired_imports) {
        shards
            .entry(shard(record.repository.id))
            .or_default()
            .retired
            .push(record);
    }
    for (id, position) in std::mem::take(&mut head.organization_audit_heads) {
        shards
            .entry(shard(id))
            .or_default()
            .organization_audit
            .insert(id, position);
    }
    for (id, pending) in std::mem::take(&mut head.pending_membership_changes) {
        shards
            .entry(shard(id))
            .or_default()
            .pending_membership
            .insert(id, pending);
    }
    for (id, grants) in std::mem::take(&mut head.former_repository_grants) {
        shards
            .entry(shard(id))
            .or_default()
            .former_grants
            .insert(id, grants);
    }
    let mut encoded = BTreeMap::from([(0, Arc::<str>::from(serde_json::to_string(&head)?))]);
    for (shard, contents) in shards {
        encoded.insert(shard, Arc::from(serde_json::to_string(&contents)?));
    }
    if encoded.values().map(|shard| shard.len()).sum::<usize>() as u64 > MAX_CATALOG_BYTES {
        return Err(CatalogError::Invalid("catalog exceeds its byte limit"));
    }
    Ok(encoded)
}

fn decode(shards: &BTreeMap<u16, Arc<str>>) -> Result<CatalogDocument, CatalogError> {
    let head = shards
        .get(&0)
        .ok_or(CatalogError::Invalid("catalog snapshot header is missing"))?;
    let mut document: CatalogDocument = serde_json::from_str(head)?;
    if document.schema_version != SCHEMA_VERSION {
        return Err(CatalogError::Invalid("unsupported catalog schema"));
    }
    for (_, encoded) in shards.range(1..) {
        let state: Shard = serde_json::from_str(encoded)?;
        document.repositories.extend(state.repositories);
        document.deleted_repositories.extend(state.deleted);
        document.retired_imports.extend(state.retired);
        document
            .organization_audit_heads
            .extend(state.organization_audit);
        document
            .pending_membership_changes
            .extend(state.pending_membership);
        document
            .former_repository_grants
            .extend(state.former_grants);
    }
    document.normalize();
    Ok(document)
}

fn revision_token(revision: u64) -> Option<ETag> {
    (revision != 0).then(|| ETag {
        e_tag: None,
        version: Some(revision.to_string()),
    })
}

fn mutation() -> Result<MutationIdentity, CatalogError> {
    let now = crate::cells::unix_now_ms()?;
    Ok(MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now.saturating_add(60_000),
    })
}

async fn load_pages(
    client: &CellClient,
    shard: u16,
    pages: Vec<String>,
    max_bytes: usize,
) -> Result<String, CatalogError> {
    let mut contents = String::new();
    for digest in pages {
        let key = PageKey {
            shard,
            digest: digest.clone(),
        };
        let page = client
            .query::<ReadPage>(Address::Catalog(Partition::Snapshot(shard)), None, key)
            .await?
            .output
            .ok_or(CatalogError::Invalid("committed catalog page is missing"))?;
        if page.len() > PAGE_BYTES
            || contents.len().saturating_add(page.len()) > max_bytes
            || blake3::hash(page.as_bytes()).to_hex().as_str() != digest.as_str()
        {
            return Err(CatalogError::Invalid(
                "committed catalog page failed verification",
            ));
        }
        contents.push_str(&page);
    }
    Ok(contents)
}

async fn stage_pages(
    client: &CellClient,
    shard: u16,
    mut contents: &str,
    previous: Option<Vec<String>>,
) -> Result<Vec<String>, CatalogError> {
    let mut pages = Vec::new();
    let address = Address::Catalog(Partition::Snapshot(shard));
    if previous.is_none() {
        client.initialize(address).await?;
    }
    while !contents.is_empty() {
        let end = contents.floor_char_boundary(PAGE_BYTES.min(contents.len()));
        let (text, remaining) = contents.split_at(end);
        let digest = blake3::hash(text.as_bytes()).to_hex().to_string();
        if previous
            .as_ref()
            .is_none_or(|pages| !pages.contains(&digest))
        {
            client
                .command::<PutPage>(
                    address,
                    mutation()?,
                    Page {
                        key: PageKey {
                            shard,
                            digest: digest.clone(),
                        },
                        text: text.to_owned(),
                    },
                )
                .await?;
        }
        pages.push(digest);
        contents = remaining;
    }
    Ok(pages)
}

fn audit_key(position: audit::Position) -> AuditKey {
    AuditKey {
        shard: shard(position.id),
        revision: position.revision,
        id: position.id,
    }
}

pub(super) async fn store_audit(
    client: &CellClient,
    event: &audit::AccessAudit,
) -> Result<(), CatalogError> {
    let key = audit_key(event.position());
    let contents = serde_json::to_string(event)?;
    if contents.len() > audit::MAX_AUDIT_BYTES {
        return Err(CatalogError::Invalid(
            "catalog audit record exceeds its byte limit",
        ));
    }
    let pages = stage_pages(client, key.shard, &contents, None).await?;
    if client
        .command::<SealAudit>(
            Address::Catalog(Partition::Snapshot(key.shard)),
            mutation()?,
            AuditIndex { key, pages },
        )
        .await?
        .output
    {
        Ok(())
    } else {
        Err(CatalogError::Invalid("immutable membership audit differs"))
    }
}

pub(super) async fn load_audit(
    client: &CellClient,
    position: audit::Position,
) -> Result<audit::AccessAudit, CatalogError> {
    let key = audit_key(position);
    let shard = key.shard;
    let pages = client
        .query::<ReadAudit>(Address::Catalog(Partition::Snapshot(shard)), None, key)
        .await?
        .output
        .ok_or(CatalogError::Invalid("catalog audit record is missing"))?;
    Ok(serde_json::from_str(
        &load_pages(client, shard, pages, audit::MAX_AUDIT_BYTES).await?,
    )?)
}

impl CatalogStore {
    pub(super) async fn load_cellar(
        &self,
        client: &CellClient,
    ) -> Result<(Arc<CatalogDocument>, Option<ETag>), CatalogError> {
        let head = client
            .query::<ReadManifest>(Address::Catalog(Partition::Manifest), None, ())
            .await?;
        let revision = head.receipt.revision;
        if revision == 0 {
            return Ok((Arc::new(CatalogDocument::default()), None));
        }
        let cached = self.cellar_latest.read().await.clone();
        if let Some(cached) = cached.as_ref().filter(|entry| entry.revision == revision) {
            return Ok((cached.document.clone(), revision_token(revision)));
        }
        // Cached shard bytes are usable only when the fresh committed manifest
        // names the exact same ordered pages. A grant change cannot retain the
        // previous contents of the affected shard.
        let manifest = Arc::new(head.output);
        let shards = stream::iter(manifest.0.clone().into_iter().map(|(shard, pages)| {
            let reusable = cached
                .as_ref()
                .filter(|entry| entry.manifest.0.get(&shard) == Some(&pages))
                .and_then(|entry| entry.shards.get(&shard))
                .cloned();
            async move {
                let contents = match reusable {
                    Some(contents) => contents,
                    None => Arc::from(
                        load_pages(client, shard, pages, MAX_CATALOG_BYTES as usize).await?,
                    ),
                };
                Ok::<_, CatalogError>((shard, contents))
            }
        }))
        .buffer_unordered(8)
        .try_collect::<BTreeMap<_, _>>()
        .await?;
        let document = decode(&shards)?;
        document.validate(&self.root)?;
        let document = Arc::new(document);
        self.cache_cellar(Loaded {
            revision,
            document: document.clone(),
            manifest,
            shards: Arc::new(shards),
        })
        .await;
        Ok((document, revision_token(revision)))
    }

    pub(super) async fn write_cellar(
        &self,
        client: &CellClient,
        document: &CatalogDocument,
        tag: Option<ETag>,
    ) -> Result<bool, CatalogError> {
        let head = client
            .query::<ReadManifest>(Address::Catalog(Partition::Manifest), None, ())
            .await?;
        if revision_token(head.receipt.revision) != tag {
            return Ok(false);
        }
        let encoded = encode(document)?;
        let mut previous_shards = head.output.0;
        let manifest = stream::iter(encoded.clone().into_iter().map(|(shard, contents)| {
            let previous = previous_shards.remove(&shard);
            async move {
                let pages = stage_pages(client, shard, &contents, previous).await?;
                Ok::<_, CatalogError>((shard, pages))
            }
        }))
        .buffer_unordered(8)
        .try_collect::<BTreeMap<_, _>>()
        .await?;
        let manifest = Arc::new(Manifest(manifest));
        let address = Address::Catalog(Partition::Manifest);
        if head.receipt.revision == 0 {
            client.initialize(address).await?;
        }
        // The manifest is the only commit point. Every referenced page has
        // crossed its own Cellar output gate before the head can publish it.
        let result = client
            .command::<CommitManifest>(
                address,
                mutation()?,
                Commit {
                    expected: head.receipt.revision,
                    manifest: manifest.as_ref().clone(),
                },
            )
            .await?;
        let Some(revision) = result.output else {
            return Ok(false);
        };
        self.cache_cellar(Loaded {
            revision,
            document: Arc::new(document.clone()),
            manifest,
            shards: Arc::new(encoded),
        })
        .await;
        Ok(true)
    }

    async fn cache_cellar(&self, next: Loaded) {
        let mut latest = self.cellar_latest.write().await;
        if latest
            .as_ref()
            .is_none_or(|entry| entry.revision <= next.revision)
        {
            *latest = Some(next);
        }
    }
}
