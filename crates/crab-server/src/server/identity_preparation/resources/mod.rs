use crate::{
    app::{self, Error},
    catalog::RepositoryApplicationState,
    cells::{
        Address,
        directory::{AccountsExist, notifications::email},
        repository::{
            actors::preparation as actors,
            collaboration::watches::preparation as watches,
            search::index::{GetSearchIndexStatus, SearchIndexStatus},
        },
    },
    repository::publication_previews::preparation as previews,
    server::{Server, identity_source},
    storage_root::StorageRoot,
};
use bytes::Bytes;
use crab_lfs::{LfsLockManager, lock::preparation as locks};
use crab_storage::{ETag, StorageError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

const KEY: &str = ".crab/http-server/v2/resource-identity-inventory.json";
const FORMAT: u32 = 2;
const BATCH: usize = 8;
const MAX_VERSION: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Summary {
    count: u64,
    digest: String,
}

impl Summary {
    fn new(source: &str) -> Self {
        Self {
            count: 0,
            digest: blake3::Hash::from_bytes(blake3::derive_key(
                "crab resource identity inventory seed v2",
                source.as_bytes(),
            ))
            .to_hex()
            .to_string(),
        }
    }

    fn absorb(&mut self, entry: &Entry) -> app::Result<()> {
        if !entry.ready {
            return Err(Error::Invalid(
                "Prepare and certify every actor, watch and lock namespace before the resource inventory",
            ));
        }
        self.digest = blake3::hash(&serde_json::to_vec(&(&self.digest, entry))?)
            .to_hex()
            .to_string();
        self.count = self.count.checked_add(1).ok_or(Error::Conflict)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Capturing {
        after: Option<Uuid>,
        pass: Summary,
    },
    Verifying {
        after: Option<Uuid>,
        pass: Summary,
        captured: Summary,
    },
    Complete {
        summary: Summary,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certificate {
    format: u32,
    source: String,
    revision: u64,
    actor: Uuid,
    reason: String,
    action: Action,
    repositories: u64,
    consent: String,
    audit: String,
    phase: Phase,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Advance,
    Restart,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Advance {
    expected_source: String,
    expected_revision: u64,
    actor: Uuid,
    reason: String,
    writers_drained: bool,
    action: Action,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    after: Option<Uuid>,
}

#[derive(Serialize)]
pub(crate) struct Page {
    source: String,
    scanned: u64,
    consent: String,
    audit: String,
    entries: Vec<Entry>,
    next: Option<Uuid>,
}

#[derive(Serialize)]
struct Entry {
    repository: Uuid,
    catalog_scope: String,
    actors: actors::PreparationStatus,
    watches: watches::State,
    locks: [Option<locks::Certificate>; 2],
    discussion_index: SearchIndexStatus,
    publication_previews: Option<previews::Certificate>,
    ready: bool,
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn source(server: &Server) -> app::Result<String> {
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let root = catalog.root();
    let target = root.store.target_identity().ok_or(Error::Invalid(
        "Resource preparation requires a provider-bound storage transport",
    ))?;
    let client = identity_source::configured(server, "crab resource identity client v1")?;
    Ok(blake3::Hash::from_bytes(blake3::derive_key(
        "crab repository identity preparation source v1",
        &serde_json::to_vec(&(
            client.fingerprint(),
            target,
            &root.provider_namespace,
            &root.prefix,
        ))?,
    ))
    .to_hex()
    .to_string())
}

async fn load(root: &StorageRoot) -> app::Result<Option<(Certificate, ETag)>> {
    match root
        .store
        .get_with_etag_bounded(&root.path(KEY), 16 * 1024)
        .await
    {
        Ok((bytes, etag)) => {
            let value: Certificate = serde_json::from_slice(&bytes)?;
            let summary_valid = |summary: &Summary| {
                summary.count <= value.repositories
                    && valid_digest(&summary.digest)
                    && (summary.count != 0 || *summary == Summary::new(&value.source))
            };
            let cursor_valid = |after: &Option<Uuid>, pass: &Summary| {
                summary_valid(pass)
                    && match after {
                        Some(id) => {
                            !id.is_nil() && pass.count > 0 && pass.count < value.repositories
                        }
                        None => pass.count == 0,
                    }
            };
            let valid_phase = match &value.phase {
                Phase::Capturing { after, pass } => {
                    cursor_valid(after, pass)
                        && (after.is_some() || value.action == Action::Restart)
                }
                Phase::Verifying {
                    after,
                    pass,
                    captured,
                } => {
                    value.action == Action::Advance
                        && cursor_valid(after, pass)
                        && summary_valid(captured)
                        && captured.count == value.repositories
                }
                Phase::Complete { summary } => {
                    value.action == Action::Advance
                        && summary_valid(summary)
                        && summary.count == value.repositories
                }
            };
            if value.format != FORMAT
                || !valid_digest(&value.source)
                || !valid_digest(&value.consent)
                || !valid_digest(&value.audit)
                || !(1..=MAX_VERSION).contains(&value.revision)
                || value.actor.is_nil()
                || value.repositories > 10_000
                || !crate::catalog::identity::valid_reason(&value.reason)
                || !valid_phase
            {
                return Err(Error::Invalid(
                    "Resource inventory certificate is malformed",
                ));
            }
            Ok(Some((value, etag)))
        }
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn status(server: &Server) -> app::Result<Option<Certificate>> {
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let root = catalog.root();
    Ok(load(root).await?.map(|(certificate, _)| certificate))
}

async fn audit_dependency(server: &Server) -> app::Result<Option<String>> {
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let Some(state) = catalog
        .audit_preparation_status()
        .await
        .map_err(app::repository_access_error)?
    else {
        return Ok(None);
    };
    let client = identity_source::configured(server, "crab catalog audit original client v1")?;
    if !state.ready()
        || state
            .client_binding
            .as_deref()
            .is_some_and(|binding| binding != client.fingerprint())
        || !catalog
            .audits_prepared()
            .await
            .map_err(app::repository_access_error)?
    {
        return Ok(None);
    }
    Ok(Some(state.digest().map_err(app::repository_access_error)?))
}

pub(crate) async fn admitted(server: &Server) -> app::Result<bool> {
    let expected = source(server)?;
    let Some(certificate) = status(server).await? else {
        return Ok(false);
    };
    if certificate.source != expected || !matches!(certificate.phase, Phase::Complete { .. }) {
        return Ok(false);
    }
    Ok(audit_dependency(server).await?.as_ref() == Some(&certificate.audit))
}

pub(crate) async fn scan(server: &Server, query: Query) -> app::Result<Page> {
    if query.after.is_some_and(|id| id.is_nil()) {
        return Err(Error::Invalid("Inventory continuation must not be nil"));
    }
    let source = source(server)?;
    let audit = audit_dependency(server).await?.ok_or(Error::Invalid(
        "Prepare and certify the catalog audit authority inventory first",
    ))?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
    let mut records = BTreeMap::new();
    for record in document.repositories {
        if record.application == RepositoryApplicationState::CellReady {
            records.insert(record.id, (record, None));
        }
    }
    // Removed-member forks can be restored independently of ordinary deletion
    // expiry. Cover every retained ready Cell, rather than dropping that scope.
    for removed in document.deleted_repositories {
        if removed.repository.application == RepositoryApplicationState::CellReady {
            let scope = serde_json::to_value(&removed)?;
            if records
                .insert(removed.repository.id, (removed.repository, Some(scope)))
                .is_some()
            {
                return Err(Error::CellContract(
                    "Resource inventory contains duplicate repository IDs",
                ));
            }
        }
    }
    let scanned = records.len() as u64;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let consent = app::query_output(
        cells
            .query::<email::preparation::GetState>(Address::Directory, None, ())
            .await,
    )?;
    if !consent.complete || consent.source.as_ref().is_some_and(|old| old != &source) {
        return Err(Error::Invalid(
            "Prepare the retained email consent inventory first",
        ));
    }
    let consent = blake3::hash(&serde_json::to_vec(&consent)?)
        .to_hex()
        .to_string();
    let mut selected = records
        .into_iter()
        .filter(|(id, _)| query.after.is_none_or(|after| *id > after))
        .take(BATCH + 1)
        .collect::<Vec<_>>();
    let more = selected.len() > BATCH;
    selected.truncate(BATCH);
    let next = more.then(|| selected.last().map(|(id, _)| *id)).flatten();
    let mut entries = Vec::with_capacity(selected.len());
    for (repository, (record, removed)) in selected {
        if server.cancellation.is_cancelled() {
            return Err(Error::CellUnavailable);
        }
        let (actors, watches, discussion_index) = tokio::join!(
            cells.query::<actors::GetStatus>(Address::Repository(repository), None, ()),
            cells.query::<watches::GetState>(Address::Repository(repository), None, ()),
            cells.query::<GetSearchIndexStatus>(Address::Repository(repository), None, ()),
        );
        let actors = app::query_output(actors)?;
        let watches = app::query_output(watches)?;
        let discussion_index = app::query_output(discussion_index)?;
        let index_ready = matches!(&discussion_index, SearchIndexStatus::Ready { .. });
        let prefix = catalog.root().repository_prefix(&record.prefix)?;
        let lfs = LfsLockManager::lfs(catalog.root().store.clone(), &prefix);
        let native = LfsLockManager::native(catalog.root().store.clone(), &prefix);
        let (lfs, native) =
            tokio::try_join!(lfs.preparation_status(), native.preparation_status())?;
        let locks = [lfs, native];
        let layout = catalog.root().repository_layout(prefix);
        let publication_previews =
            previews::status(&catalog.root().store, &layout, repository).await?;
        let preview_ready = publication_previews.as_ref().is_some_and(|certificate| {
            matches!(certificate.phase, previews::Phase::Complete { .. })
        });
        let actor_ready = matches!(&actors, actors::PreparationStatus::Ready { source: old, .. } if old.as_ref().is_none_or(|old| old == &source));
        let watch_ready =
            watches.complete && watches.source.as_ref().is_none_or(|old| old == &source);
        let lock_ready = locks.iter().all(|value| {
            value
                .as_ref()
                .is_some_and(|value| matches!(value.phase, locks::Phase::Complete { .. }))
        });
        entries.push(Entry {
            repository,
            catalog_scope: blake3::hash(&serde_json::to_vec(&(&record, &removed))?)
                .to_hex()
                .to_string(),
            actors,
            watches,
            locks,
            discussion_index,
            publication_previews,
            ready: actor_ready && watch_ready && lock_ready && index_ready && preview_ready,
        });
    }
    Ok(Page {
        source,
        scanned,
        consent,
        audit,
        entries,
        next,
    })
}

pub(crate) async fn advance(server: &Server, input: Advance) -> app::Result<Certificate> {
    if input.actor.is_nil()
        || !input.writers_drained
        || !crate::catalog::identity::valid_reason(&input.reason)
    {
        return Err(Error::Invalid(
            "Resource certification requires an existing operator, reason and drained original writers",
        ));
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let present = app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![input.actor])
            .await,
    )?;
    if present.as_slice() != [true] {
        return Err(Error::NotFound);
    }
    let expected = source(server)?;
    if input.expected_source != expected {
        return Err(Error::Conflict);
    }
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let root = catalog.root();
    let (current, etag) = match load(root).await? {
        Some((current, etag)) => (Some(current), Some(etag)),
        None => (None, None),
    };
    if let Some(current) = &current {
        let same_operator = current.actor == input.actor && current.reason == input.reason;
        if input.expected_revision.checked_add(1) == Some(current.revision) {
            return if current.source == expected && same_operator && current.action == input.action
            {
                Ok(current.clone())
            } else {
                Err(Error::Conflict)
            };
        }
        if current.revision != input.expected_revision
            || (input.action == Action::Advance && (current.source != expected || !same_operator))
        {
            return Err(Error::Conflict);
        }
        if matches!(input.action, Action::Advance)
            && matches!(current.phase, Phase::Complete { .. })
        {
            return Ok(current.clone());
        }
    } else if input.expected_revision != 0 {
        return Err(Error::Conflict);
    }
    // Persist the closed checkpoint before probing dependencies. A failed
    // scan must not let refresh reopen the previous complete certificate.
    if matches!(input.action, Action::Restart) {
        let revision = current
            .as_ref()
            .map_or(0, |value| value.revision)
            .checked_add(1)
            .filter(|value| *value <= MAX_VERSION)
            .ok_or(Error::Conflict)?;
        let certificate = Certificate {
            format: FORMAT,
            source: expected.clone(),
            revision,
            actor: input.actor,
            reason: input.reason,
            action: Action::Restart,
            repositories: 0,
            consent: Summary::new(&expected).digest,
            audit: Summary::new(&expected).digest,
            phase: Phase::Capturing {
                after: None,
                pass: Summary::new(&expected),
            },
        };
        return save(root, certificate, current.as_ref(), etag).await;
    }
    let reset = current.as_ref().is_none_or(
        |value| matches!(&value.phase, Phase::Capturing { after: None, pass } if pass.count == 0),
    );
    let after = match (&current, &input.action) {
        (Some(value), Action::Advance) => match &value.phase {
            Phase::Capturing { after, .. } | Phase::Verifying { after, .. } => *after,
            Phase::Complete { .. } => None,
        },
        _ => None,
    };
    let page = scan(server, Query { after }).await?;
    let previous = current.clone();
    let mut certificate = match (current, &input.action) {
        (Some(current), Action::Advance) => current,
        (current, _) => Certificate {
            format: FORMAT,
            source: expected.clone(),
            revision: current.as_ref().map_or(0, |value| value.revision),
            actor: input.actor,
            reason: input.reason.clone(),
            action: Action::Advance,
            repositories: page.scanned,
            consent: page.consent.clone(),
            audit: page.audit.clone(),
            phase: Phase::Capturing {
                after: None,
                pass: Summary::new(&expected),
            },
        },
    };
    if reset {
        certificate.repositories = page.scanned;
        certificate.consent = page.consent.clone();
        certificate.audit = page.audit.clone();
    }
    if certificate.repositories != page.scanned
        || certificate.consent != page.consent
        || certificate.audit != page.audit
    {
        return Err(Error::Conflict);
    }
    let (mut pass, captured) = match &certificate.phase {
        Phase::Capturing { pass, .. } => (pass.clone(), None),
        Phase::Verifying { pass, captured, .. } => (pass.clone(), Some(captured.clone())),
        Phase::Complete { .. } => return Err(Error::Conflict),
    };
    for entry in &page.entries {
        pass.absorb(entry)?;
    }
    certificate.phase = match (page.next, captured) {
        (Some(after), None) => Phase::Capturing {
            after: Some(after),
            pass,
        },
        (Some(after), Some(captured)) => Phase::Verifying {
            after: Some(after),
            pass,
            captured,
        },
        (None, None) if pass.count == page.scanned => Phase::Verifying {
            after: None,
            pass: Summary::new(&expected),
            captured: pass,
        },
        (None, Some(captured)) if pass == captured => Phase::Complete { summary: pass },
        _ => return Err(Error::Conflict),
    };
    certificate.action = Action::Advance;
    certificate.revision = certificate
        .revision
        .checked_add(1)
        .filter(|version| *version <= MAX_VERSION)
        .ok_or(Error::Conflict)?;
    save(root, certificate, previous.as_ref(), etag).await
}

async fn save(
    root: &StorageRoot,
    certificate: Certificate,
    previous: Option<&Certificate>,
    etag: Option<ETag>,
) -> app::Result<Certificate> {
    // Preserve the exact superseded checkpoint before replacement. Restart
    // can change operator or source without losing the original audit evidence.
    if let Some(previous) = previous {
        let bytes = Bytes::from(serde_json::to_vec(previous)?);
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let key = root.path(&format!(
            ".crab/http-server/v2/resource-identity-history/{digest}.json"
        ));
        match root
            .store
            .create_strict_with_etag(&key, bytes.clone())
            .await
        {
            Ok(_) => {}
            Err(StorageError::StateConflict { .. }) => {
                let (actual, _) = root.store.get_with_etag_bounded(&key, 16 * 1024).await?;
                if actual != bytes {
                    return Err(Error::Conflict);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    let bytes = Bytes::from(serde_json::to_vec(&certificate)?);
    let saved = match etag {
        Some(etag) => root.store.update(&root.path(KEY), bytes, etag).await,
        None => {
            root.store
                .create_strict_with_etag(&root.path(KEY), bytes)
                .await
        }
    };
    match saved {
        Ok(_) => Ok(certificate),
        Err(StorageError::StateConflict { .. }) => match load(root).await? {
            Some((winner, _)) if winner == certificate => Ok(winner),
            _ => Err(Error::Conflict),
        },
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn initialize_repository(
    catalog: &crate::catalog::CatalogStore,
    repository: Uuid,
    pending: RepositoryApplicationState,
) -> crate::Result<()> {
    let (document, _) = catalog.load().await?;
    let record = document
        .repositories
        .iter()
        .find(|record| record.id == repository && record.application == pending)
        .ok_or(crate::Error::Config(
            "Fresh resource preparation requires an unpublished repository",
        ))?;
    let root = catalog.root();
    let prefix = root.repository_prefix(&record.prefix)?;
    for manager in [
        LfsLockManager::lfs(root.store.clone(), &prefix),
        LfsLockManager::native(root.store.clone(), &prefix),
    ] {
        let operator = locks::Operator {
            authority: crab_lfs::LockAuthority::Local,
            reason: "Initialize an empty unpublished repository namespace".into(),
        };
        let revision = match manager.preparation_status().await? {
            None => 0,
            Some(certificate) if matches!(certificate.phase, locks::Phase::Complete { .. }) => {
                continue;
            }
            Some(certificate)
                if certificate.revision == 1
                    && certificate.operator == operator
                    && matches!(
                        certificate.phase,
                        locks::Phase::Verifying {
                            after: None,
                            records: 0,
                            captured_records: 0,
                            ..
                        }
                    ) =>
            {
                1
            }
            Some(_) => {
                return Err(crate::Error::Config(
                    "Resume the interrupted lock inventory before publishing this repository",
                ));
            }
        };
        // Fresh catalog publication is the only automatic initializer. Existing
        // records stay unchanged and require explicit drained preparation.
        let frame = manager.inspect_preparation(None).await?;
        if !frame.entries.is_empty() || frame.next.is_some() {
            return Err(crate::Error::Config(
                "Retained lock records require explicit preparation before repository publication",
            ));
        }
        for expected_revision in revision..2 {
            manager
                .certify_preparation(locks::Certify {
                    source: frame.source,
                    expected_revision,
                    action: locks::CertificationAction::Advance,
                    operator: operator.clone(),
                    writers_drained: true,
                })
                .await?;
        }
    }
    let layout = root.repository_layout(prefix);
    previews::initialize_unpublished(
        &root.store,
        &layout,
        repository,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .map_err(|source| crate::Error::Identity {
        source: Box::new(source),
    })?;
    Ok(())
}

#[cfg(test)]
mod tests;
