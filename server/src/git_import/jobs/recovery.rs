//! Bounded read-only binding of retained job evidence to its reservation.

use super::*;

pub(crate) struct RecoveryJob {
    pub(crate) body_blake3: String,
    pub(crate) etag: ETag,
    pub(crate) active: bool,
    pub(crate) default_branch: Option<String>,
    pub(crate) legacy_snapshot: Option<Snapshot>,
}

pub(crate) async fn recovery_job(
    catalog: &CatalogStore,
    key: &JobKey,
    record: &crate::catalog::CatalogRecord,
) -> Result<Option<RecoveryJob>, ImportError> {
    let root = catalog.root();
    if !key.valid() || key.repository_id()? != record.id {
        return Ok(None);
    }
    let (body, etag) = root
        .store
        .get_with_etag_bounded(&key.path(root), MAX_JOB_BYTES)
        .await?;
    let document: Document = serde_json::from_slice(&body)?;
    document.validate()?;
    if document.status.id != key.id
        || document.status.owner != record.owner
        || document.status.name != record.name
        || document.status.visibility != record.creation_visibility
        || document.status.fork_source != record.forked_from
        || document.description.as_deref() != Some(record.description.as_str())
        || document.status.mirror != record.mirror.is_some()
        || record
            .mirror
            .as_ref()
            .is_some_and(|mirror| mirror.source != document.status.source)
    {
        return Ok(None);
    }
    match (&key.scope, record.organization_id(), &record.personal_owner) {
        (JobScope::Organization { id }, Some(organization), _) if *id == organization => {}
        (JobScope::Account { .. }, None, owner) => {
            if let Some(owner) = owner {
                let identity = Identity {
                    issuer: owner.issuer.clone(),
                    subject: owner.subject.clone(),
                    name: String::new(),
                };
                if Jobs::new(catalog, &identity).scope != key.scope {
                    return Ok(None);
                }
            }
        }
        _ => return Ok(None),
    }
    let request = ValidatedImport {
        source: document.status.source.clone(),
        owner: document.status.owner.clone(),
        name: document.status.name.clone(),
        description: document
            .description
            .clone()
            .ok_or(ImportError::Unavailable)?,
        visibility: document.status.visibility,
        properties: document.status.properties.clone(),
        fork_source: document.status.fork_source,
        fork_head: document.status.fork_head.clone(),
        default_branch_only: document.status.default_branch_only,
        mirror: document.status.mirror,
        include_issues_and_pulls: document.status.github.is_some(),
        token: None,
    };
    if digest(&request)? != document.digest {
        return Ok(None);
    }
    let active = document.active()?;
    let reader = Writer::new(
        catalog.clone(),
        key.clone(),
        key.path(root),
        document,
        etag.clone(),
    );
    let snapshot = reader.snapshot().await?;
    let default_branch = snapshot
        .as_ref()
        .map(|snapshot| snapshot.default_branch().to_owned());
    let legacy_snapshot = snapshot.filter(|snapshot| snapshot.is_legacy());
    Ok(Some(RecoveryJob {
        body_blake3: blake3::hash(&body).to_hex().to_string(),
        etag,
        active,
        default_branch,
        legacy_snapshot,
    }))
}

/// Observed legacy publication evidence; an empty view is never retirement authority.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LegacyPublication {
    MatchedSnapshot,
    DifferentSnapshot,
    NoVisibleRefs,
}

pub(crate) async fn legacy_publication(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    root: &crab_metadata::capsule_protocol::RootSnapshot,
    snapshot: &Snapshot,
) -> Result<LegacyPublication, ImportError> {
    // Only canonical control records are read. No admission locks, repair,
    // checkpoint cache or Git/native payload installation belongs in diagnosis.
    tokio::time::timeout(Duration::from_secs(10), async {
        let (heads, active) = crab_metadata::capsule_protocol::capture_ref_heads_bounded(
            layout,
            root.record().root(),
            100_000,
            16 * 1024 * 1024,
        )
        .await?;
        let visible = crab_metadata::capsule_protocol::materialize_ref_tips(
            root.record().root(),
            &heads,
            &active,
        )?;
        let after = crab_metadata::capsule_protocol::load_root(layout).await?;
        if after.record().digest() != root.record().digest() || after.etag() != root.etag() {
            return Err(ImportError::DestinationChanged);
        }
        Ok(if visible.refs.is_empty() {
            LegacyPublication::NoVisibleRefs
        } else if snapshot.matches(root.record().root().head(), &visible.refs) {
            LegacyPublication::MatchedSnapshot
        } else {
            LegacyPublication::DifferentSnapshot
        })
    })
    .await
    .map_err(|_| ImportError::Timeout)?
}

impl Jobs {
    pub(super) async fn projected(&self, document: Document) -> Result<Status, ImportError> {
        let key = self.key(document.status.id);
        let (catalog, _) = self.catalog.load().await.map_err(ImportError::Catalog)?;
        let destination = key.repository_id()?;
        let legacy_snapshot = if document.capture_format == 1 {
            document.snapshot.as_ref().and_then(|stored| match stored {
                StoredSnapshot::Legacy(legacy) => Some(Snapshot::legacy(legacy.clone())),
                StoredSnapshot::Full(_) => None,
            })
        } else {
            None
        };
        let active = document.active()?;
        let mut status = document.visible()?;
        status.legacy_publication = None;
        if catalog.retired_import(&key).is_some() {
            status.state = State::Abandoned;
            status.resumable = false;
            status.recovery = None;
            status.repository = None;
            status.message = "An offline operator retired this unpublished reservation. Its original job and data are retained. Review a new import to create a distinct repository.".into();
        } else if status.state != State::Succeeded
            && !active
            && catalog.repositories.iter().any(|record| {
                record.id == destination
                    && record.owner == status.owner
                    && record.name == status.name
                    && record.application == crate::catalog::RepositoryApplicationState::CellReady
                    && record.creation_visibility == status.visibility
            })
        {
            // The live worker still owns local runtime installation. Only a
            // terminal or expired attempt recovers committed catalog evidence
            // here, without rediscovery or Git/Cell writes.
            status.state = State::Succeeded;
            // Publication may have outlived the worker before the GitHub phase started.
            if let Some(progress) = &mut status.github {
                progress.state = State::Interrupted;
            }
            status.resumable = status.github.is_some();
            status.recovery = None;
            status.repository = Some(Repository {
                owner: status.owner.clone(),
                name: status.name.clone(),
            });
            status.message = "Repository imported; recovered its committed catalog outcome".into();
        }
        if status.state != State::Succeeded
            && status.state != State::Abandoned
            && let Some(snapshot) = legacy_snapshot
            && let Some(record) = catalog.repositories.iter().find(|record| {
                record.id == destination
                    && record.owner == status.owner
                    && record.name == status.name
                    && record.application
                        == crate::catalog::RepositoryApplicationState::GitImportPending
            })
        {
            let layout = self.root.repository_layout(
                record
                    .runtime_config(&self.root, snapshot.default_branch())
                    .map_err(ImportError::Catalog)?
                    .prefix,
            );
            match crab_metadata::capsule_protocol::load_root(&layout).await {
                Ok(root) => {
                    status.legacy_publication =
                        Some(legacy_publication(&layout, &root, &snapshot).await?);
                }
                Err(crab_metadata::error::MetadataError::Storage {
                    source: StorageError::NotFound { .. },
                }) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(status)
    }
}
