use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, PoisonError},
};

use crab_storage::ETag;
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cells::{
    Address, CellClient, MutationIdentity,
    catalog::{
        Partition,
        snapshot::{
            AuditIndex, AuditKey, PAGE_BATCH, PAGE_BYTES, Page, PageSelection, PutPages, ReadAudit,
            ReadPages, SHARD_COUNT, SealAudit, StagedPages,
        },
        transaction::{self, Head, ROW_SHARDS, ReadView},
    },
};

use super::{
    CatalogDocument, CatalogError, CatalogRecord, CatalogStore, MembershipSnapshot, SCHEMA_VERSION,
    WriteScope, audit, deletion, import_recovery, membership_changes,
};

type Images = BTreeMap<Partition, Arc<str>>;
type Heads = BTreeMap<Partition, Head>;
/// Repository and whether the name is its current one, by name.
type Bindings = BTreeMap<String, (Uuid, bool)>;
/// Names as last read from each partition, with the pages that hold them. Digests
/// name the pages, so equal ones have equal content.
pub(super) type Names = BTreeMap<Partition, (Vec<String>, Bindings)>;

#[derive(Clone)]
pub(super) struct Loaded {
    document: Arc<CatalogDocument>,
    heads: Arc<Heads>,
    rows: Arc<Images>,
    token: Option<ETag>,
    generation: u64,
}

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

fn audit_shard(id: Uuid) -> u16 {
    let hash = blake3::hash(id.as_bytes());
    1 + u16::from(hash.as_bytes()[0]) % SHARD_COUNT
}

fn encode_rows(document: &CatalogDocument) -> Result<Images, CatalogError> {
    let mut head = document.clone();
    head.version = 0;
    let mut shards = BTreeMap::<Partition, Shard>::new();
    for record in std::mem::take(&mut head.repositories) {
        shards
            .entry(Partition::rows(record.id))
            .or_default()
            .repositories
            .push(record);
    }
    for record in std::mem::take(&mut head.deleted_repositories) {
        shards
            .entry(Partition::rows(record.repository.id))
            .or_default()
            .deleted
            .push(record);
    }
    for record in std::mem::take(&mut head.retired_imports) {
        shards
            .entry(Partition::rows(record.repository.id))
            .or_default()
            .retired
            .push(record);
    }
    for (id, position) in std::mem::take(&mut head.organization_audit_heads) {
        shards
            .entry(Partition::rows(id))
            .or_default()
            .organization_audit
            .insert(id, position);
    }
    for (id, pending) in std::mem::take(&mut head.pending_membership_changes) {
        shards
            .entry(Partition::rows(id))
            .or_default()
            .pending_membership
            .insert(id, pending);
    }
    for (id, grants) in std::mem::take(&mut head.former_repository_grants) {
        shards
            .entry(Partition::rows(id))
            .or_default()
            .former_grants
            .insert(id, grants);
    }
    let mut encoded = Images::new();
    if head != CatalogDocument::default() {
        encoded.insert(Partition::Rows(0), Arc::from(serde_json::to_string(&head)?));
    }
    for (partition, contents) in shards {
        encoded.insert(partition, Arc::from(serde_json::to_string(&contents)?));
    }
    Ok(encoded)
}

fn decode(rows: &Images, version: u64) -> Result<CatalogDocument, CatalogError> {
    let mut document = rows
        .get(&Partition::Rows(0))
        .map(|header| serde_json::from_str::<CatalogDocument>(header))
        .transpose()?
        .unwrap_or_default();
    document.version = version;
    if document.schema_version != SCHEMA_VERSION {
        return Err(CatalogError::Invalid("unsupported catalog schema"));
    }
    for (_, encoded) in rows.range(Partition::Rows(1)..) {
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

fn revision_token(heads: &Heads) -> Result<Option<ETag>, CatalogError> {
    if heads.values().all(|head| head.generation == 0) {
        return Ok(None);
    }
    // Serialize tuples so the structural partition addresses are round-trippable.
    let bytes = serde_json::to_vec(&heads.iter().collect::<Vec<_>>())?;
    Ok(Some(ETag {
        e_tag: None,
        version: Some(blake3::hash(&bytes).to_hex().to_string()),
    }))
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
    partition: Partition,
    pages: &[String],
    max_bytes: usize,
) -> Result<Option<String>, CatalogError> {
    let mut contents = String::new();
    let shard = page_shard(partition);
    for digests in pages.chunks(PAGE_BATCH) {
        let Some(batch) = client
            .query::<ReadPages>(
                Address::Catalog(partition),
                None,
                PageSelection {
                    shard,
                    digests: digests.to_vec(),
                },
            )
            .await?
            .output
        else {
            return Ok(None);
        };
        if batch.len() != digests.len() {
            return Err(CatalogError::Invalid("catalog page batch length differs"));
        }
        for (digest, page) in digests.iter().zip(batch) {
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
    }
    Ok(Some(contents))
}

async fn stage_pages(
    client: &CellClient,
    partition: Partition,
    mut contents: &str,
    previous: Option<Vec<String>>,
    staged_from: Option<u64>,
) -> Result<(Vec<String>, Vec<Page>), CatalogError> {
    let mut pages = Vec::new();
    let address = Address::Catalog(partition);
    let shard = page_shard(partition);
    if previous.is_none() {
        client.initialize(address).await?;
    }
    let mut staged = Vec::with_capacity(PAGE_BATCH);
    while !contents.is_empty() {
        let end = contents.floor_char_boundary(PAGE_BYTES.min(contents.len()));
        let (text, remaining) = contents.split_at(end);
        let digest = blake3::hash(text.as_bytes()).to_hex().to_string();
        if previous
            .as_ref()
            .is_none_or(|pages| !pages.contains(&digest))
        {
            staged.push(Page {
                digest: digest.clone(),
                text: text.to_owned(),
            });
        }
        pages.push(digest);
        contents = remaining;
        // Carry the final bounded batch on Save or Prepare. An audit uses
        // a separate seal command and must stage every page before sealing.
        if contents.is_empty() && staged_from.is_some() {
            break;
        }
        if staged.len() == PAGE_BATCH || (contents.is_empty() && !staged.is_empty()) {
            client
                .command::<PutPages>(
                    address,
                    mutation()?,
                    StagedPages {
                        shard,
                        staged_from,
                        pages: std::mem::take(&mut staged),
                    },
                )
                .await?;
        }
    }
    Ok((pages, staged))
}

fn audit_key(position: audit::Position) -> AuditKey {
    AuditKey {
        shard: audit_shard(position.id),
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
    let (pages, _) = stage_pages(
        client,
        Partition::Snapshot(key.shard),
        &contents,
        None,
        None,
    )
    .await?;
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
        &load_pages(
            client,
            Partition::Snapshot(shard),
            &pages,
            audit::MAX_AUDIT_BYTES,
        )
        .await?
        .ok_or(CatalogError::Invalid(
            "committed catalog audit page is missing",
        ))?,
    )?)
}

fn page_shard(partition: Partition) -> u16 {
    match partition {
        Partition::Snapshot(shard) => shard,
        _ => 0,
    }
}

fn component_names(document: &CatalogDocument) -> Result<Images, CatalogError> {
    let mut names = BTreeMap::<Partition, BTreeMap<String, (Uuid, bool)>>::new();
    let mut prefixes = BTreeMap::<Partition, BTreeMap<&str, Uuid>>::new();
    for record in &document.repositories {
        for (key, canonical) in record.names() {
            names
                .entry(Partition::names(&key))
                .or_default()
                .insert(key, (record.id, canonical));
        }
    }
    for record in document
        .repositories
        .iter()
        .chain(
            document
                .deleted_repositories
                .iter()
                .map(|entry| &entry.repository),
        )
        .chain(
            document
                .retired_imports
                .iter()
                .map(|entry| &entry.repository),
        )
    {
        prefixes
            .entry(Partition::prefixes(&record.prefix))
            .or_default()
            .insert(&record.prefix, record.id);
    }
    let mut images = Images::new();
    for (partition, claims) in names {
        images.insert(partition, Arc::from(serde_json::to_string(&claims)?));
    }
    for (partition, claims) in prefixes {
        images.insert(partition, Arc::from(serde_json::to_string(&claims)?));
    }
    Ok(images)
}

fn state_row(loaded: &Loaded, partition: Partition) -> Option<Arc<str>> {
    loaded.rows.get(&partition).cloned()
}

const READ_CONCURRENCY: usize = 16;
const MAX_PARTITION_BYTES: usize = crate::cells::catalog::snapshot::MAX_PAGES * PAGE_BYTES;

async fn read_head(client: &CellClient, partition: Partition) -> Result<Head, CatalogError> {
    let state = client
        .query::<ReadView>(Address::Catalog(partition), None, ())
        .await?
        .output;
    if let Some(prepared) = state.prepared
        && read_decision(client, prepared.commit).await? == transaction::Outcome::Committed
        && let Some(head) = prepared.write.next
    {
        return Ok(head);
    }
    Ok(state.head)
}

async fn read_decision(
    client: &CellClient,
    commit: transaction::Commit,
) -> Result<transaction::Outcome, CatalogError> {
    client
        .query::<transaction::ReadDecision>(
            Address::Catalog(Partition::decision(commit.id)),
            None,
            commit,
        )
        .await?
        .output
        .ok_or(CatalogError::Invalid(
            "catalog partition has no transaction decision",
        ))
}

async fn read_heads(
    client: &CellClient,
    partitions: impl IntoIterator<Item = Partition>,
) -> Result<Heads, CatalogError> {
    // All three voters load the catalog on boot. Their first reads enroll
    // the partitions on a single Raft group and share its admission budget.
    let concurrency = match client.durability {
        crate::CellDurabilityMode::Quorum => 4,
        _ => READ_CONCURRENCY,
    };
    stream::iter(
        partitions
            .into_iter()
            .map(|partition| async move { Ok((partition, read_head(client, partition).await?)) }),
    )
    .buffer_unordered(concurrency)
    .try_collect()
    .await
}

async fn read_image(
    client: &CellClient,
    partition: Partition,
    head: &Head,
) -> Result<Option<Arc<str>>, CatalogError> {
    Ok(
        load_pages(client, partition, &head.pages, MAX_PARTITION_BYTES)
            .await?
            .map(Arc::from),
    )
}

impl CatalogStore {
    pub(super) async fn cellar_require_import_unretired(
        &self,
        client: &CellClient,
        repository: Uuid,
    ) -> Result<(), CatalogError> {
        let partition = Partition::rows(repository);
        for _ in 0..super::MAX_CAS_ATTEMPTS {
            let head = read_head(client, partition).await?;
            if head.pages.is_empty() {
                return Ok(());
            }
            let cached = self.cellar_latest.read().await.clone();
            if let Some(cached) =
                cached.filter(|cached| cached.heads.get(&partition) == Some(&head))
            {
                return require_unretired_id(&cached.document.retired_imports, repository);
            }
            let Some(image) = read_image(client, partition, &head).await? else {
                continue;
            };
            let rows: Shard = serde_json::from_str(&image)?;
            return require_unretired_id(&rows.retired, repository);
        }
        Err(CatalogError::Conflict)
    }

    pub(super) async fn cellar_name(
        &self,
        client: &CellClient,
        key: &str,
    ) -> Result<Option<(Uuid, bool)>, CatalogError> {
        let partition = Partition::names(key);
        for _ in 0..super::MAX_CAS_ATTEMPTS {
            let head = read_head(client, partition).await?;
            if head.pages.is_empty() {
                return Ok(None);
            }
            // Every request of a repository asks for its name, and a partition holds
            // the names of many repositories.
            let names = || self.names.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((pages, bindings)) = names().get(&partition)
                && *pages == head.pages
            {
                return Ok(bindings.get(key).copied());
            }
            let Some(image) = read_image(client, partition, &head).await? else {
                continue;
            };
            let bindings: Bindings = serde_json::from_str(&image)?;
            let found = bindings.get(key).copied();
            names().insert(partition, (head.pages, bindings));
            return Ok(found);
        }
        Err(CatalogError::Conflict)
    }

    pub(super) async fn load_cellar(
        &self,
        client: &CellClient,
    ) -> Result<(Arc<CatalogDocument>, Option<ETag>), CatalogError> {
        let loaded = self.collect_cellar(client).await?;
        Ok((loaded.document, loaded.token))
    }

    async fn collect_cellar(&self, client: &CellClient) -> Result<Loaded, CatalogError> {
        let rows = || (0..=ROW_SHARDS).map(Partition::Rows);
        for _ in 0..super::MAX_CAS_ATTEMPTS {
            let heads = read_heads(client, rows()).await?;
            let cached = self.cellar_latest.read().await.clone();
            if let Some(cached) = cached.as_ref().filter(|cached| *cached.heads == heads) {
                // The first collect matched an already verified point in time.
                // Counters never go backwards, so this capture is consistent.
                return Ok(cached.clone());
            }
            let mut images = Images::new();
            let mut missing = Vec::new();
            for (&partition, head) in &heads {
                if head.pages.is_empty() {
                    continue;
                }
                if let Some(image) = cached
                    .as_ref()
                    .filter(|cache| cache.heads.get(&partition) == Some(head))
                    .and_then(|cache| state_row(cache, partition))
                {
                    images.insert(partition, image);
                } else {
                    missing.push((partition, head.clone()));
                }
            }
            let fetched: Images =
                stream::iter(missing.into_iter().map(|(partition, head)| async move {
                    Ok::<_, CatalogError>(
                        read_image(client, partition, &head)
                            .await?
                            .map(|image| (partition, image)),
                    )
                }))
                .buffer_unordered(READ_CONCURRENCY)
                .try_filter_map(|image| async move { Ok(image) })
                .try_collect()
                .await?;
            images.extend(fetched);
            // An intervening decision can make participants return a mix of
            // generations. The equal second collect proves an actual view.
            if read_heads(client, rows()).await? != heads {
                continue;
            }
            if images.len() != heads.values().filter(|head| !head.pages.is_empty()).count() {
                return Err(CatalogError::Invalid("committed catalog page is missing"));
            }
            let (version, generation) = heads
                .values()
                .try_fold((0u64, 0u64), |(version, generation), head| {
                    Some((
                        version.checked_add(head.changes)?,
                        generation.checked_add(head.generation)?,
                    ))
                })
                .ok_or(CatalogError::Invalid("catalog counters overflowed"))?;
            let document = decode(&images, version)?;
            document.validate(&self.root)?;
            let loaded = Loaded {
                document: Arc::new(document),
                token: revision_token(&heads)?,
                generation,
                heads: Arc::new(heads),
                rows: Arc::new(images),
            };
            let mut latest = self.cellar_latest.write().await;
            if latest
                .as_ref()
                .is_none_or(|current| current.generation <= generation)
            {
                *latest = Some(loaded.clone());
            }
            return Ok(loaded);
        }
        Err(CatalogError::Conflict)
    }

    pub(super) async fn cellar_current_repository(
        &self,
        client: &CellClient,
        repository: Uuid,
    ) -> Result<CatalogRecord, CatalogError> {
        let partition = Partition::rows(repository);
        for _ in 0..super::MAX_CAS_ATTEMPTS {
            let head = read_head(client, partition).await?;
            let Some(row) = self.read_row(client, partition, &head).await? else {
                continue;
            };
            return row
                .repositories
                .into_iter()
                .find(|record| record.id == repository)
                .ok_or(CatalogError::NotFound);
        }
        Err(CatalogError::Conflict)
    }

    pub(super) async fn cellar_membership(
        &self,
        client: &CellClient,
        repository: Uuid,
        owner: &str,
        name: &str,
    ) -> Result<MembershipSnapshot, CatalogError> {
        let partition = Partition::rows(repository);
        for _ in 0..super::MAX_CAS_ATTEMPTS {
            let head = read_head(client, partition).await?;
            let Some(row) = self.read_row(client, partition, &head).await? else {
                continue;
            };
            let record = bound_record(&row.repositories, repository, owner, name)?;
            let source = record
                .forked_from
                .map(Partition::rows)
                .filter(|source| *source != partition);
            if let Some(source) = source {
                let before = read_head(client, source).await?;
                let Some(rows) = self.read_row(client, source, &before).await? else {
                    continue;
                };
                if read_head(client, partition).await? != head
                    || read_head(client, source).await? != before
                {
                    continue;
                }
                return access(record, &rows, head.changes);
            }
            return access(record, &row, head.changes);
        }
        Err(CatalogError::Conflict)
    }

    async fn read_row(
        &self,
        client: &CellClient,
        partition: Partition,
        head: &Head,
    ) -> Result<Option<Shard>, CatalogError> {
        if head.pages.is_empty() {
            return Ok(Some(Shard::default()));
        }
        let cached = self.cellar_latest.read().await.clone();
        let cached = cached
            .as_ref()
            .filter(|cache| cache.heads.get(&partition) == Some(head))
            .and_then(|cache| state_row(cache, partition));
        let image = match cached {
            Some(image) => Some(image),
            None => read_image(client, partition, head).await?,
        };
        image
            .map(|image| serde_json::from_str(&image).map_err(Into::into))
            .transpose()
    }

    pub(super) async fn write_cellar(
        &self,
        client: &CellClient,
        document: &CatalogDocument,
        tag: Option<ETag>,
        scope: WriteScope,
    ) -> Result<bool, CatalogError> {
        let cached = self.cellar_latest.read().await.clone();
        let base = match cached.filter(|cached| cached.token == tag) {
            Some(base) => base,
            None => self.collect_cellar(client).await?,
        };
        if base.token != tag {
            return Ok(false);
        }
        let after = encode_rows(document)?;
        let count = match document.version.checked_sub(base.document.version) {
            Some(0) => false,
            Some(1) => true,
            _ => {
                return Err(CatalogError::Invalid(
                    "catalog write has an invalid revision",
                ));
            }
        };
        let old_indexes = component_names(&base.document)?;
        let new_indexes = component_names(document)?;
        let mut before = base.rows.as_ref().clone();
        before.extend(old_indexes);
        let mut desired = after;
        desired.extend(new_indexes);
        let mut changes = before
            .keys()
            .chain(desired.keys())
            .copied()
            .filter(|partition| before.get(partition) != desired.get(partition))
            .collect::<BTreeSet<_>>();
        if changes.is_empty() {
            return Ok(!count);
        }
        let counter = changes
            .iter()
            .copied()
            .find(|partition| matches!(partition, Partition::Rows(_)))
            .ok_or(CatalogError::Invalid(
                "catalog index changed without its record",
            ))?;
        let indexes = changes
            .iter()
            .copied()
            .filter(|partition| !matches!(partition, Partition::Rows(_)))
            .collect::<Vec<_>>();
        let index_heads = read_heads(client, indexes.iter().copied()).await?;
        for partition in indexes {
            // All claims are projections of the same committed row versions.
            // A stale route or prefix reservation cannot be reused blindly.
            let expected = before
                .get(&partition)
                .map_or_else(Vec::new, |image| page_digests(image));
            if index_heads[&partition].pages != expected {
                return Ok(false);
            }
        }
        let mut recheck = BTreeMap::new();
        match scope {
            WriteScope::AuditAcknowledgement => {}
            // Narrow callers preserve placement, namespace ownership and the
            // access graph. Lock the exact source whose grants authorized them.
            WriteScope::Repository(id) => {
                changes.insert(Partition::rows(id));
                if let Some(source) = base
                    .document
                    .repository_by_id(id)
                    .and_then(|record| record.forked_from)
                {
                    changes.insert(Partition::rows(source));
                }
            }
            WriteScope::Reservation | WriteScope::Collection => {
                recheck = fence_rows(&base.heads, &mut changes, scope);
            }
        }
        let mut staged = Vec::with_capacity(changes.len());
        for partition in changes {
            let head = base
                .heads
                .get(&partition)
                .or_else(|| index_heads.get(&partition))
                .ok_or(CatalogError::Invalid("catalog write has no authority"))?;
            let previous = before.get(&partition);
            let next = desired.get(&partition);
            let change = (next != previous).then(|| next.cloned().unwrap_or_else(|| Arc::from("")));
            staged.push((partition, head.clone(), change));
        }
        let writes = stream::iter(
            staged
                .into_iter()
                .map(|(partition, head, change)| async move {
                    let expected = head.generation;
                    let (next, inline) = if let Some(contents) = change {
                        let generation = expected.checked_add(1).ok_or(CatalogError::Conflict)?;
                        let (pages, inline) = stage_pages(
                            client,
                            partition,
                            &contents,
                            (expected != 0).then_some(head.pages),
                            Some(expected),
                        )
                        .await?;
                        (
                            Some(Head {
                                generation,
                                changes: head.changes + u64::from(count && partition == counter),
                                pages,
                            }),
                            inline,
                        )
                    } else {
                        if expected == 0 {
                            client.initialize(Address::Catalog(partition)).await?;
                        }
                        (None, Vec::new())
                    };
                    Ok::<_, CatalogError>((
                        partition,
                        transaction::Write {
                            expected,
                            next,
                            inline,
                        },
                    ))
                }),
        )
        .buffer_unordered(READ_CONCURRENCY)
        .try_collect::<BTreeMap<_, _>>()
        .await?;
        publish(client, writes, recheck).await
    }
}

// Every writer that can change namespace ownership or repository count takes
// Rows(0). Concurrent metadata edits preserve both, and any conflicting rename
// must prepare the same name claim. Revalidate other rows under the header.
fn fence_rows(
    heads: &Heads,
    changes: &mut BTreeSet<Partition>,
    scope: WriteScope,
) -> BTreeMap<Partition, u64> {
    changes.insert(Partition::Rows(0));
    // Collection writes must exclude metadata edits on all populated rows.
    // An empty row cannot acquire its first record without the header guard.
    if matches!(scope, WriteScope::Collection) {
        changes.extend(
            heads
                .iter()
                .filter_map(|(&partition, head)| (!head.pages.is_empty()).then_some(partition)),
        );
    }
    heads
        .iter()
        .filter(|(partition, _)| !changes.contains(*partition))
        .map(|(&partition, head)| (partition, head.generation))
        .collect()
}

fn require_unretired_id(
    retired: &[import_recovery::RetiredImport],
    repository: Uuid,
) -> Result<(), CatalogError> {
    if retired
        .iter()
        .any(|entry| entry.repository.id == repository)
    {
        return Err(CatalogError::Conflict);
    }
    Ok(())
}

fn page_digests(mut contents: &str) -> Vec<String> {
    let mut pages = Vec::new();
    while !contents.is_empty() {
        let end = contents.floor_char_boundary(PAGE_BYTES.min(contents.len()));
        let (page, remaining) = contents.split_at(end);
        pages.push(blake3::hash(page.as_bytes()).to_hex().to_string());
        contents = remaining;
    }
    pages
}

async fn settle(
    client: &CellClient,
    partition: Partition,
    commit: transaction::Commit,
    outcome: transaction::Outcome,
) -> Result<(), CatalogError> {
    client
        .command::<transaction::Settle>(
            Address::Catalog(partition),
            mutation()?,
            transaction::Resolution { commit, outcome },
        )
        .await?;
    Ok(())
}

async fn settle_previous(client: &CellClient, partition: Partition) -> Result<(), CatalogError> {
    let view = client
        .query::<ReadView>(Address::Catalog(partition), None, ())
        .await?
        .output;
    if let Some(prepared) = view.prepared {
        let outcome = read_decision(client, prepared.commit).await?;
        if outcome != transaction::Outcome::Pending {
            settle(client, partition, prepared.commit, outcome).await?;
        }
    }
    Ok(())
}

async fn decide(
    client: &CellClient,
    commit: transaction::Commit,
    action: transaction::DecideInput,
) -> Result<transaction::Outcome, CatalogError> {
    Ok(client
        .command::<transaction::Decide>(
            Address::Catalog(Partition::decision(commit.id)),
            mutation()?,
            action,
        )
        .await?
        .output)
}

async fn publish(
    client: &CellClient,
    writes: BTreeMap<Partition, transaction::Write>,
    recheck: BTreeMap<Partition, u64>,
) -> Result<bool, CatalogError> {
    use transaction::{Commit, DecideInput, Outcome};
    if writes.len() == 1 && recheck.is_empty() {
        let Some((partition, write)) = writes.into_iter().next() else {
            return Ok(false);
        };
        settle_previous(client, partition).await?;
        return Ok(client
            .command::<transaction::Save>(Address::Catalog(partition), mutation()?, write)
            .await?
            .output);
    }
    let commit = Commit {
        id: Uuid::now_v7(),
        expires_at_ms: crate::cells::unix_now_ms()?.saturating_add(transaction::WINDOW_MS),
    };
    client
        .initialize(Address::Catalog(Partition::decision(commit.id)))
        .await?;
    decide(client, commit, DecideInput::Begin(commit)).await?;
    let touched = writes.keys().copied().collect::<Vec<_>>();
    let mut votes = stream::iter(writes.into_iter().map(|(partition, write)| async move {
        settle_previous(client, partition).await?;
        Ok::<_, CatalogError>(
            client
                .command::<transaction::Prepare>(
                    Address::Catalog(partition),
                    mutation()?,
                    transaction::Prepared { commit, write },
                )
                .await?
                .output,
        )
    }))
    .buffer_unordered(READ_CONCURRENCY)
    .collect::<Vec<_>>()
    .await;
    // A lifecycle write can commit after the snapshot without changing
    // Rows(0)'s generation. Check the logical heads (including committed but
    // unsettled writes) after prepare. Read failures must also abort and settle.
    if !recheck.is_empty() && votes.iter().all(|vote| matches!(vote, Ok(true))) {
        votes.push(
            read_heads(client, recheck.keys().copied())
                .await
                .map(|heads| {
                    heads
                        .iter()
                        .all(|(key, head)| recheck.get(key) == Some(&head.generation))
                }),
        );
    }
    // A busy participant rejects immediately. Only unanimous durable votes
    // can commit. An ambiguous vote is recovered through the abort decision.
    let action = if votes.iter().all(|vote| matches!(vote, Ok(true))) {
        DecideInput::Commit(commit)
    } else {
        DecideInput::Abort(commit)
    };
    let outcome = decide(client, commit, action).await?;
    stream::iter(touched.into_iter().map(|partition| async move {
        if let Err(error) = settle(client, partition, commit, outcome).await {
            tracing::warn!(%partition, %error, "Catalog transaction participant will recover its decision");
        }
    })).buffer_unordered(READ_CONCURRENCY).collect::<Vec<_>>().await;
    if let Some(error) = votes.into_iter().find_map(Result::err) {
        return Err(error);
    }
    Ok(outcome == Outcome::Committed)
}

fn access(
    record: &CatalogRecord,
    row: &Shard,
    revision: u64,
) -> Result<MembershipSnapshot, CatalogError> {
    let source = record.access_record(
        record
            .forked_from
            .and_then(|id| row.repositories.iter().find(|record| record.id == id)),
    )?;
    Ok(record.access_snapshot(revision, source))
}

pub(super) fn bound_record<'a>(
    records: &'a [CatalogRecord],
    repository: Uuid,
    owner: &str,
    name: &str,
) -> Result<&'a CatalogRecord, CatalogError> {
    records
        .iter()
        .find(|record| record.id == repository && record.owner == owner && record.name == name)
        .ok_or(CatalogError::NotFound)
}

#[cfg(test)]
#[path = "cellar_tests.rs"]
mod tests;
