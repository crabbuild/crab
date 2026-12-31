use super::*;
use crate::{
    app,
    cells::{Address, directory::security_audit},
};
use futures_util::StreamExt;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Preparation {
    Missing,
    Preparing,
    Ready,
}

#[derive(Default, Serialize)]
pub(crate) struct ReconcileProgress {
    pub(crate) attempted: u32,
    pub(crate) acknowledged: u32,
    pub(crate) failed: u32,
    pub(crate) sweep_complete: bool,
}

#[derive(Default)]
pub(crate) struct AccountAuditScan {
    discovery: Discovery,
    listing: Listing,
    objects: Option<crab_storage::StorageObjectStream>,
    accounts_complete: bool,
    sessions_complete: bool,
    sessions: super::super::session_state::audit::Scan,
    credentials: [super::super::account_credentials::discovery::Scan; 2],
    credentials_complete: [bool; 2],
    flows: super::super::flows::Scan,
    flows_complete: bool,
    scim: super::super::scim::issuer::audit::Scan,
    scim_complete: bool,
}

#[derive(Default, PartialEq)]
enum Discovery {
    #[default]
    Direct,
    Probe,
    Continuing,
}

#[derive(Default, Clone, Copy)]
enum Listing {
    #[default]
    First,
    Shared,
    Separate,
}

#[derive(Default)]
pub(in crate::auth) enum AuditPrefixes {
    #[default]
    Direct,
    Directories(Vec<ObjectPath>),
    Entries(Vec<object_store::ObjectMeta>),
}

impl AuditPrefixes {
    // Bound the inventory to two frames of metadata. Only a complete listing
    // can supply source streams or prove absence. Overflow and errors leave
    // the independent provider cursors in charge for the rest of this sweep.
    async fn shared(state: &AuthState) -> Self {
        let root = ObjectPath::from(state.prefix.clone());
        match state.store.list_prefix_bounded(&root, 32).await {
            Ok(Some(entries)) => Self::Entries(entries),
            Ok(None) | Err(_) => Self::Direct,
        }
    }

    async fn discover(state: &AuthState) -> Self {
        // Only fixed source directories live directly under auth. Never list
        // their contents recursively to decide which streams need opening.
        let root = ObjectPath::from(state.prefix.clone());
        match state.store.inner().list_with_delimiter(Some(&root)).await {
            Ok(list) => Self::Directories(list.common_prefixes),
            // A provider may allow individual prefixes but deny the parent.
            // In that case each lane must still do its own discovery.
            Err(_) => Self::default(),
        }
    }

    fn absent(&self, prefix: &ObjectPath) -> bool {
        match self {
            Self::Direct => false,
            Self::Directories(dirs) => !dirs.iter().any(|dir| prefix.prefix_matches(dir)),
            Self::Entries(entries) => !entries
                .iter()
                .any(|entry| entry.location.prefix_matches(prefix)),
        }
    }

    pub(in crate::auth) fn stream(
        &self,
        state: &AuthState,
        prefix: &ObjectPath,
    ) -> crab_storage::StorageObjectStream {
        if let Self::Entries(entries) = self {
            let selected: Vec<_> = entries
                .iter()
                .filter(|entry| entry.location != *prefix && entry.location.prefix_matches(prefix))
                .cloned()
                .map(Ok)
                .collect();
            return Box::pin(futures_util::stream::iter(selected));
        }
        if self.absent(prefix) {
            return Box::pin(futures_util::stream::empty());
        }
        state.store.list_stream(prefix)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    revision: u64,
    suspended: bool,
    #[serde(default)]
    managed: Option<Managed>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyV2 {
    format: u32,
    target: Option<IdentityKey>,
    revision: u64,
    suspended: bool,
    managed: Option<Managed>,
    outbox: Vec<LegacyPending>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyPending {
    delta: Delta,
    digest: [u8; 32],
}

impl Authentication {
    fn preparation_path(&self) -> ObjectPath {
        ObjectPath::from(format!("{}/security-audit/accounts-v3", self.state.prefix))
    }

    pub(crate) async fn account_audit_preparation(&self) -> Result<Preparation, AuthError> {
        let accounts = self.account_preparation().await?;
        if accounts != Preparation::Ready {
            return Ok(accounts);
        }
        let path = ObjectPath::from(format!("{}/security-audit/sessions-v2", self.state.prefix));
        match self.state.store.get_with_etag_bounded(&path, 1024).await {
            Ok((body, _)) => {
                let sessions = serde_json::from_slice(&body)?;
                if sessions != Preparation::Ready {
                    return Ok(sessions);
                }
                self.flow_preparation().await
            }
            Err(StorageError::NotFound { .. }) => Ok(Preparation::Preparing),
            Err(e) => Err(e.into()),
        }
    }

    async fn account_preparation(&self) -> Result<Preparation, AuthError> {
        match self
            .state
            .store
            .get_with_etag_bounded(&self.preparation_path(), 1024)
            .await
        {
            Ok((body, _)) => Ok(serde_json::from_slice(&body)?),
            Err(StorageError::NotFound { .. }) => Ok(Preparation::Missing),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn prepare_account_audit(&self) -> Result<Preparation, AuthError> {
        let path = self.preparation_path();
        let status = self.account_preparation().await?;
        if status == Preparation::Ready {
            let sessions = self.prepare_session_audit().await?;
            if sessions != Preparation::Ready {
                return Ok(sessions);
            }
            return self.prepare_flows().await;
        }
        if status == Preparation::Missing {
            match self
                .state
                .store
                .create_strict(
                    &path,
                    Bytes::from(serde_json::to_vec(&Preparation::Preparing)?),
                )
                .await
            {
                Ok(_) | Err(StorageError::StateConflict { .. }) => (),
                Err(error) => return Err(error.into()),
            }
        }
        let (_, checkpoint) = self.state.store.get_with_etag_bounded(&path, 1024).await?;
        let mut scan = self
            .state
            .account_audit_preparation_scan
            .try_lock()
            .map_err(|_| AuthError::Busy)?;
        let objects = scan.objects.get_or_insert_with(|| {
            self.state
                .store
                .list_stream(&ObjectPath::from(self.state.account_prefix.clone()))
        });
        // Limit examined records, including already-converted ones. Eight bounded
        // GETs read at most 512 KiB per frame, independent of prefix lifetime size.
        for _ in 0..8 {
            let Some(meta) = objects.next().await else {
                scan.objects = None;
                self.state
                    .store
                    .update(
                        &path,
                        Bytes::from(serde_json::to_vec(&Preparation::Ready)?),
                        checkpoint,
                    )
                    .await?;
                // Session migration has its own larger per-object bound and
                // starts in the next frame, after releasing the account cursor.
                return Ok(Preparation::Preparing);
            };
            let outcome = async {
                let meta = meta?;
                let (body, etag) = self
                    .state
                    .store
                    .get_with_etag_bounded(&meta.location, MAX_ACCOUNT_BYTES as u64)
                    .await?;
                let value: serde_json::Value = serde_json::from_slice(&body)?;
                if value.get("format").and_then(serde_json::Value::as_u64) == Some(3) {
                    let record: AccountRecord = serde_json::from_slice(&body)?;
                    record.validate()?;
                    if record.target.as_ref().is_some_and(|target| {
                        self.state.account_path(&target.issuer, &target.subject) != meta.location
                    }) {
                        return Err(AuthError::Invalid);
                    }
                    return Ok(());
                }
                if value.get("format").is_some() {
                    let old: LegacyV2 = serde_json::from_slice(&body)?;
                    if old.format != 2 {
                        return Err(AuthError::Invalid);
                    }
                    let record = AccountRecord {
                        revision: old.revision,
                        target: old.target,
                        suspended: old.suspended,
                        managed: old.managed,
                        outbox: old
                            .outbox
                            .into_iter()
                            .map(|v| PendingEvent {
                                source: Source::Account,
                                delta: v.delta,
                                digest: v.digest,
                            })
                            .collect(),
                        ..AccountRecord::default()
                    };
                    return self
                        .state
                        .write_record(&meta.location, &record, Some(etag))
                        .await;
                }
                if body.len() > 1024 {
                    return Err(AuthError::Invalid);
                }
                let old: Legacy = serde_json::from_slice(&body)?;
                // Only explicit preparation reads legacy bodies. Opaque keys do
                // not prove an identity or justify synthetic historical events.
                let record = AccountRecord {
                    revision: old.revision,
                    suspended: old.suspended,
                    managed: old.managed,
                    ..AccountRecord::default()
                };
                self.state
                    .write_record(&meta.location, &record, Some(etag))
                    .await
            }
            .await;
            if let Err(error) = outcome {
                // A consumed but unconverted object must be revisited before EOF
                // can certify readiness, including after a failed conditional PUT.
                scan.objects = None;
                return Err(error);
            }
        }
        Ok(Preparation::Preparing)
    }

    pub(crate) async fn account_audit_pending(&self, subject: &str) -> Result<usize, AuthError> {
        validate_subject(subject)?;
        let (record, _) = self
            .state
            .read_record(&self.state.account_path(self.issuer(), subject))
            .await?;
        Ok(record.outbox.len())
    }

    pub(crate) async fn reconcile_account_audit(
        &self,
        cells: &crate::cells::CellClient,
        repositories_complete: bool,
    ) -> Result<ReconcileProgress, AuthError> {
        let mut scan = self
            .state
            .account_audit_scan
            .try_lock()
            .map_err(|_| AuthError::Busy)?;
        let mut progress = ReconcileProgress::default();
        // All six sources keep bounded service on every frame. Earlier EOF is
        // progress, not permission to starve arrivals behind the longer stream.
        let account_result = async {
            let objects = scan.objects.get_or_insert_with(|| {
                self.state
                    .store
                    .list_stream(&ObjectPath::from(self.state.account_prefix.clone()))
            });
            // Keep the provider stream between frames, not a guessed lexicographic
            // key cursor. Failed objects cannot monopolize the next frame.
            for _ in 0..3 {
                let Some(meta) = objects.next().await else {
                    scan.objects = None;
                    scan.accounts_complete = true;
                    break;
                };
                let meta = match meta {
                    Ok(meta) => meta,
                    Err(error) => {
                        scan.objects = None;
                        return Err(error.into());
                    }
                };
                let outcome = async {
                    let (record, _) = self.state.read_record(&meta.location).await?;
                    let Some(target) = record.target.as_ref() else {
                        return Ok::<_, AuthError>(false);
                    };
                    let Some(pending) = record.outbox.first() else {
                        return Ok(false);
                    };
                    let ack = app::command_output(
                        cells
                            .command::<security_audit::Append>(
                                Address::Directory,
                                app::mutation_identity()
                                    .map_err(|e| AuthError::Authority(Box::new(e)))?,
                                security_audit::AppendInput {
                                    event: pending.event(target),
                                    digest: pending.digest,
                                },
                            )
                            .await,
                    )
                    .map_err(|e| AuthError::Authority(Box::new(e)))?;
                    if ack.id != pending.delta.id || ack.digest != pending.digest {
                        return Err(AuthError::Invalid);
                    }
                    self.state
                        .acknowledge_account_event(&meta.location, &ack)
                        .await?;
                    Ok(true)
                }
                .await;
                progress.attempted += 1;
                match outcome {
                    Ok(true) => progress.acknowledged += 1,
                    Ok(false) => (),
                    Err(error) => {
                        // Display stays redacted; the exact source key identifies a
                        // permanently malformed record without logging its payload.
                        tracing::warn!(error = %error, record = %meta.location, "account security event delivery will retry");
                        progress.failed += 1;
                    }
                }
            }
            Ok::<_, AuthError>(())
        }.await;
        if let Err(error) = account_result {
            progress.failed += 1;
            tracing::warn!(error = %error, "account source discovery will retry");
        }
        // Only the strategy survives. Never reuse a previous frame's absence
        // to skip a newly published audit event.
        let prefixes = if !repositories_complete && matches!(scan.listing, Listing::Shared) {
            AuditPrefixes::shared(&self.state).await
        } else if repositories_complete
            && scan.discovery == Discovery::Probe
            && scan.accounts_complete
        {
            AuditPrefixes::discover(&self.state).await
        } else {
            AuditPrefixes::Direct
        };
        let listing = match (repositories_complete, scan.listing, &prefixes) {
            (true, _, _) => Listing::First,
            (false, Listing::First, _) | (false, _, AuditPrefixes::Entries(_)) => Listing::Shared,
            _ => Listing::Separate,
        };
        // Both credential families share one preparation record, but their
        // provider cursors and visit limits must stay independent.
        match self.audit_credentials_ready().await {
            Ok(true) => {
                use crate::auth::account_credentials::Family;
                for (position, family) in [Family::PersonalToken, Family::S3Key]
                    .into_iter()
                    .enumerate()
                {
                    let result = self
                        .reconcile_credentials(
                            cells,
                            family,
                            &mut scan.credentials[position],
                            2,
                            &prefixes,
                        )
                        .await;
                    progress.attempted += result.attempted;
                    progress.acknowledged += result.acknowledged;
                    progress.failed += result.failed;
                    scan.credentials_complete[position] |= result.sweep_complete;
                }
            }
            Ok(false) => scan.credentials_complete.fill(true),
            Err(error) => {
                progress.failed += 2;
                tracing::warn!(error = %error, "credential source discovery will retry");
            }
        }
        match self
            .reconcile_flows(cells, &mut scan.flows, 2, &prefixes)
            .await
        {
            Ok(result) => {
                progress.attempted += result.attempted;
                progress.acknowledged += result.acknowledged;
                progress.failed += result.failed;
                scan.flows_complete |= result.sweep_complete;
            }
            Err(error) => {
                progress.failed += 1;
                tracing::warn!(error=%error,"login attempt source discovery will retry");
            }
        }
        // Both the issuer snapshot and legacy group record live under scim/.
        // This proof applies only to this audit frame, never authorization.
        if prefixes.absent(&ObjectPath::from(format!("{}/scim", self.state.prefix))) {
            scan.scim = Default::default();
            scan.scim_complete = true;
        } else {
            match self
                .reconcile_scim_deletions(cells, &mut scan.scim, 3)
                .await
            {
                Ok(result) => {
                    progress.attempted += result.attempted;
                    progress.acknowledged += result.acknowledged;
                    progress.failed += result.failed;
                    scan.scim_complete |= result.sweep_complete;
                }
                Err(error) => {
                    progress.failed += 1;
                    tracing::warn!(error=%error,"SCIM deletion discovery will retry");
                }
            }
        }
        // Spend spare session visits on the second prefix only when this can
        // finish the sweep. Long scans keep their original LIST budget.
        let other_sources_complete = scan.accounts_complete
            && scan.credentials_complete.iter().all(|complete| *complete)
            && scan.flows_complete
            && scan.scim_complete;
        let finish_sessions =
            repositories_complete && other_sources_complete && !scan.sessions_complete;
        match self
            .reconcile_session_audit(cells, &mut scan.sessions, 3, finish_sessions, &prefixes)
            .await
        {
            Ok(sessions) => {
                progress.attempted += sessions.attempted;
                progress.acknowledged += sessions.acknowledged;
                progress.failed += sessions.failed;
                scan.sessions_complete |= sessions.sweep_complete;
            }
            Err(error) => {
                progress.failed += 1;
                tracing::warn!(error = %error, "session source discovery will retry");
            }
        }
        progress.sweep_complete = other_sources_complete && scan.sessions_complete;
        if progress.sweep_complete {
            // Reset every cursor together so a subsequent idle sweep cannot
            // count a previous partial tail as complete source coverage.
            // With at most two records, at most three streams need opening
            // (the two credential families share a directory).
            let sparse = scan.discovery != Discovery::Continuing
                && progress.attempted <= 2
                && progress.acknowledged == 0
                && progress.failed == 0;
            *scan = AccountAuditScan::default();
            if sparse {
                scan.discovery = Discovery::Probe;
            }
        } else {
            scan.discovery = Discovery::Continuing;
        }
        scan.listing = listing;
        Ok(progress)
    }
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;

impl AuthState {
    async fn acknowledge_account_event(
        &self,
        path: &ObjectPath,
        ack: &security_audit::Ack,
    ) -> Result<(), AuthError> {
        if ack.sequence == 0 {
            return Err(AuthError::Invalid);
        }
        for _ in 0..8 {
            let (mut current, etag) = self.read_record(path).await?;
            let Some(index) = current
                .outbox
                .iter()
                .position(|v| v.delta.id == ack.id && v.digest == ack.digest)
            else {
                if current.outbox.iter().any(|v| v.delta.id == ack.id) {
                    return Err(AuthError::Invalid);
                }
                return Ok(());
            };
            current.outbox.remove(index);
            match self.write_record(path, &current, etag).await {
                Ok(()) => return Ok(()),
                Err(AuthError::AccountChanged) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(AuthError::AccountChanged)
    }
}
