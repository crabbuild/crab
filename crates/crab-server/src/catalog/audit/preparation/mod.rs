use super::{AccessAudit, CatalogError, CatalogStore, MembershipActor, Position};
use crate::auth::AccountAuthority;
use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod source;
#[cfg(test)]
mod tests;

const STATE: &str = ".crab/http-server/v2/audit/preparation.json";
const MAX_STATE_BYTES: u64 = 32 * 1024;
const BATCH: usize = 32;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub after: Option<Cursor>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cursor {
    pub kind: Kind,
    pub key: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Audits,
    Authorities,
    Heads,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub position: Position,
    pub identity: MembershipActor,
    pub event_digest: String,
    pub authority: Option<AccountAuthority>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Frame {
    pub source: String,
    pub catalog_digest: String,
    pub query: Query,
    pub digest: String,
    pub entries: Vec<Entry>,
    pub next: Option<Cursor>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    pub position: Position,
    pub event_digest: String,
    pub authority: AccountAuthority,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub source: String,
    pub client_binding: String,
    pub expected_revision: u64,
    pub query: Query,
    pub expected_digest: String,
    pub actor: Uuid,
    pub reason: String,
    pub writers_drained: bool,
    pub mappings: Vec<Mapping>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Restart,
    Advance,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Advance {
    pub source: String,
    pub client_binding: String,
    pub expected_revision: u64,
    pub actor: Uuid,
    pub reason: String,
    pub writers_drained: bool,
    pub action: Action,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Summary {
    pub audits: u64,
    pub authorities: u64,
    pub heads: u64,
    pub digest: String,
}

impl Default for Summary {
    fn default() -> Self {
        Self {
            audits: 0,
            authorities: 0,
            heads: 0,
            digest: blake3::hash(b"crab catalog audit inventory v1")
                .to_hex()
                .to_string(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Phase {
    Capturing {
        after: Option<Cursor>,
        summary: Summary,
        catalog_digest: Option<String>,
    },
    Verifying {
        after: Option<Cursor>,
        summary: Summary,
        captured: Summary,
        catalog_digest: String,
    },
    Complete {
        summary: Summary,
        catalog_digest: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certificate {
    pub summary: Summary,
    pub catalog_digest: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub format: u32,
    pub source: String,
    pub client_binding: Option<String>,
    pub revision: u64,
    pub actor: Option<Uuid>,
    pub reason: String,
    pub phase: Phase,
    pub previous_complete: Option<Certificate>,
    last_request: Option<String>,
    last_operation: Option<Operation>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "operation",
    content = "input",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Operation {
    Mapping(Input),
    Advance(Advance),
}

impl Operation {
    fn digest(&self) -> Result<String, CatalogError> {
        match self {
            Self::Mapping(input) => hash(&("crab catalog audit mappings v1", input)),
            Self::Advance(input) => hash(&("crab catalog audit advance v1", input)),
        }
    }

    fn matches(&self, state: &State) -> bool {
        let (source, client, revision, actor, reason, drained) = match self {
            Self::Mapping(input) => (
                &input.source,
                &input.client_binding,
                input.expected_revision,
                input.actor,
                &input.reason,
                input.writers_drained,
            ),
            Self::Advance(input) => (
                &input.source,
                &input.client_binding,
                input.expected_revision,
                input.actor,
                &input.reason,
                input.writers_drained,
            ),
        };
        state.source == *source
            && state.client_binding.as_ref() == Some(client)
            && state.revision.checked_sub(1) == Some(revision)
            && state.actor == Some(actor)
            && state.reason == *reason
            && drained
            && self
                .digest()
                .is_ok_and(|digest| state.last_request.as_ref() == Some(&digest))
    }
}

impl State {
    pub(crate) fn query(&self) -> Option<Query> {
        match &self.phase {
            Phase::Capturing { after, .. } | Phase::Verifying { after, .. } => Some(Query {
                after: after.clone(),
            }),
            Phase::Complete { .. } => None,
        }
    }

    pub(crate) fn ready(&self) -> bool {
        matches!(self.phase, Phase::Complete { .. })
    }

    pub(crate) fn digest(&self) -> Result<String, CatalogError> {
        hash(self)
    }

    fn valid(&self) -> bool {
        fn summary(value: &Summary) -> bool {
            super::valid_digest(&value.digest)
        }
        fn certificate(value: &Certificate) -> bool {
            summary(&value.summary)
                && value.summary.audits == value.summary.authorities
                && super::valid_digest(&value.catalog_digest)
        }
        let phase = match &self.phase {
            Phase::Capturing {
                after,
                summary: value,
                catalog_digest,
            } => {
                summary(value)
                    && catalog_digest.as_deref().is_none_or(super::valid_digest)
                    && source::validate_query(&Query {
                        after: after.clone(),
                    })
                    .is_ok()
            }
            Phase::Verifying {
                after,
                summary: value,
                captured,
                catalog_digest,
            } => {
                summary(value)
                    && summary(captured)
                    && super::valid_digest(catalog_digest)
                    && source::validate_query(&Query {
                        after: after.clone(),
                    })
                    .is_ok()
            }
            Phase::Complete {
                summary: value,
                catalog_digest,
            } => {
                summary(value)
                    && value.audits == value.authorities
                    && super::valid_digest(catalog_digest)
            }
        };
        self.format == 1
            && self.revision > 0
            && super::valid_digest(&self.source)
            && self.actor.is_none_or(|id| !id.is_nil())
            && self
                .client_binding
                .as_deref()
                .is_none_or(super::valid_digest)
            && self.actor.is_some() == self.client_binding.is_some()
            && self.last_request.as_deref().is_none_or(super::valid_digest)
            && self.actor.is_some() == self.last_request.is_some()
            && self.actor.is_some() == self.last_operation.is_some()
            && self
                .last_operation
                .as_ref()
                .is_none_or(|operation| operation.matches(self))
            && !self.reason.trim().is_empty()
            && self.reason.len() <= 1024
            && self.previous_complete.as_ref().is_none_or(certificate)
            && phase
    }

    fn new(source: String) -> Self {
        Self {
            format: 1,
            source,
            client_binding: None,
            revision: 0,
            actor: None,
            reason: String::new(),
            phase: Phase::Capturing {
                after: None,
                summary: Summary::default(),
                catalog_digest: None,
            },
            previous_complete: None,
            last_request: None,
            last_operation: None,
        }
    }
}

fn hash<T: Serialize>(value: &T) -> Result<String, CatalogError> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), CatalogError> {
    if cancel.is_cancelled() {
        return Err(CatalogError::Invalid(
            "Catalog audit preparation was cancelled",
        ));
    }
    Ok(())
}

fn audit_input(
    source: &str,
    client: &str,
    actor: Uuid,
    reason: &str,
    drained: bool,
) -> Result<(), CatalogError> {
    if !super::valid_digest(source)
        || !super::valid_digest(client)
        || actor.is_nil()
        || reason.trim().is_empty()
        || reason.len() > 1024
        || !drained
    {
        return Err(CatalogError::Invalid(
            "Audit preparation requires a source, original client, registered operator, reason and drained writers",
        ));
    }
    Ok(())
}

impl CatalogStore {
    async fn load_audit_preparation(&self) -> Result<(Option<State>, Option<ETag>), CatalogError> {
        let (bytes, etag) = match self
            .root
            .store
            .get_with_etag_bounded(&self.root.path(STATE), MAX_STATE_BYTES)
            .await
        {
            Ok(value) => value,
            Err(StorageError::NotFound { .. }) => return Ok((None, None)),
            Err(error) => return Err(error.into()),
        };
        let state: State = serde_json::from_slice(&bytes)?;
        if !state.valid() {
            return Err(CatalogError::Invalid(
                "Catalog audit preparation state is invalid",
            ));
        }
        if let Some(request) = &state.last_request {
            let path = self.root.path(&format!(
                ".crab/http-server/v2/audit/preparation-checkpoints/{}/{request}.json",
                state.source
            ));
            let (checkpoint, _) = self
                .root
                .store
                .get_with_etag_bounded(&path, MAX_STATE_BYTES)
                .await?;
            if serde_json::from_slice::<State>(&checkpoint)? != state {
                return Err(CatalogError::Invalid(
                    "Catalog audit preparation checkpoint differs",
                ));
            }
        }
        Ok((Some(state), Some(etag)))
    }

    async fn save_audit_preparation(
        &self,
        state: &State,
        etag: Option<ETag>,
        cancel: &CancellationToken,
    ) -> Result<(), CatalogError> {
        check_cancel(cancel)?;
        let bytes = Bytes::from(serde_json::to_vec(state)?);
        if bytes.len() as u64 > MAX_STATE_BYTES {
            return Err(CatalogError::Invalid(
                "Catalog audit preparation state exceeds its limit",
            ));
        }
        if let Some(request) = &state.last_request {
            let checkpoint = self.root.path(&format!(
                ".crab/http-server/v2/audit/preparation-checkpoints/{}/{request}.json",
                state.source
            ));
            match self
                .root
                .store
                .create_strict(&checkpoint, bytes.clone())
                .await
            {
                Ok(()) => {}
                Err(StorageError::StateConflict { .. }) => {
                    let (saved, _) = self
                        .root
                        .store
                        .get_with_etag_bounded(&checkpoint, MAX_STATE_BYTES)
                        .await?;
                    if saved != bytes {
                        return Err(CatalogError::Conflict);
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        let path = self.root.path(STATE);
        let result = match etag {
            Some(etag) => self.root.store.update(&path, bytes, etag).await,
            None => self.root.store.create_strict_with_etag(&path, bytes).await,
        };
        match result {
            Ok(_) => Ok(()),
            Err(StorageError::StateConflict { .. }) => Err(CatalogError::Conflict),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn audit_preparation_status(&self) -> Result<Option<State>, CatalogError> {
        let (state, _) = self.load_audit_preparation().await?;
        let source = self.audit_source()?;
        if state.as_ref().is_some_and(|state| state.source != source) {
            return Err(CatalogError::Invalid(
                "Catalog audit preparation storage source differs",
            ));
        }
        Ok(state)
    }

    pub(crate) async fn audits_prepared(&self) -> Result<bool, CatalogError> {
        let source = self.audit_source()?;
        Ok(self
            .audit_preparation_status()
            .await?
            .is_some_and(|state| state.source == source && state.ready()))
    }

    pub(crate) async fn prepare_audit_actors(
        &self,
        input: Input,
        cancel: &CancellationToken,
    ) -> Result<State, CatalogError> {
        audit_input(
            &input.source,
            &input.client_binding,
            input.actor,
            &input.reason,
            input.writers_drained,
        )?;
        check_cancel(cancel)?;
        if input.source != self.audit_source()? || input.mappings.len() > BATCH {
            return Err(CatalogError::Conflict);
        }
        let operation = Operation::Mapping(input.clone());
        let request = operation.digest()?;
        let (saved, etag) = self.load_audit_preparation().await?;
        let mut state = saved.unwrap_or_else(|| State::new(input.source.clone()));
        let replay = state.revision
            == input
                .expected_revision
                .checked_add(1)
                .ok_or(CatalogError::Conflict)?
            && state.last_request.as_ref() == Some(&request);
        if !replay
            && (state.revision != input.expected_revision
                || state.query().as_ref() != Some(&input.query))
        {
            return Err(CatalogError::Conflict);
        }
        if state.source != input.source
            || state
                .client_binding
                .as_ref()
                .is_some_and(|client| client != &input.client_binding)
        {
            return Err(CatalogError::Conflict);
        }
        let frame = self
            .inspect_audit_preparation(input.query.clone(), cancel)
            .await?;
        if frame.digest != input.expected_digest {
            return Err(CatalogError::Conflict);
        }
        let mut validated = Vec::with_capacity(input.mappings.len());
        for (index, mapping) in input.mappings.iter().enumerate() {
            if input.mappings[..index]
                .iter()
                .any(|prior| prior.position == mapping.position)
            {
                return Err(CatalogError::Invalid("Duplicate audit actor mapping"));
            }
            let entry = frame
                .entries
                .iter()
                .find(|entry| entry.position == mapping.position)
                .ok_or(CatalogError::Conflict)?;
            if mapping.event_digest != entry.event_digest
                || entry
                    .authority
                    .is_some_and(|owner| owner != mapping.authority)
            {
                return Err(CatalogError::Conflict);
            }
            let (event, bytes) = source::load_event(self, &mapping.position.path(), cancel).await?;
            if blake3::hash(&bytes).to_hex().as_str() != mapping.event_digest {
                return Err(CatalogError::Conflict);
            }
            if !(super::CapturedAudit {
                event: event.clone(),
                authority: mapping.authority,
            })
            .valid()
            {
                return Err(CatalogError::Invalid("Audit actor mapping is invalid"));
            }
            validated.push((event, bytes, mapping.authority));
        }
        // Immutable bindings may precede a lost checkpoint reply. Replaying the
        // exact reviewed frame verifies those same bindings; it never adopts them.
        for (event, bytes, authority) in validated {
            check_cancel(cancel)?;
            self.write_audit_authority(&event, &bytes, authority)
                .await?;
        }
        if replay {
            return Ok(state);
        }
        state.revision = state
            .revision
            .checked_add(1)
            .ok_or(CatalogError::Conflict)?;
        state.actor = Some(input.actor);
        state.reason = input.reason;
        state.client_binding = Some(input.client_binding);
        state.last_request = Some(request);
        state.last_operation = Some(operation);
        self.save_audit_preparation(&state, etag, cancel).await?;
        Ok(state)
    }

    pub(crate) async fn advance_audit_preparation(
        &self,
        input: Advance,
        cancel: &CancellationToken,
    ) -> Result<State, CatalogError> {
        audit_input(
            &input.source,
            &input.client_binding,
            input.actor,
            &input.reason,
            input.writers_drained,
        )?;
        check_cancel(cancel)?;
        if input.source != self.audit_source()? {
            return Err(CatalogError::Conflict);
        }
        let operation = Operation::Advance(input.clone());
        let request = operation.digest()?;
        let (saved, etag) = self.load_audit_preparation().await?;
        let mut state = saved.unwrap_or_else(|| State::new(input.source.clone()));
        if state.revision
            == input
                .expected_revision
                .checked_add(1)
                .ok_or(CatalogError::Conflict)?
            && state.last_request.as_ref() == Some(&request)
        {
            return Ok(state);
        }
        if state.revision != input.expected_revision
            || state.source != input.source
            || state
                .client_binding
                .as_ref()
                .is_some_and(|client| client != &input.client_binding)
        {
            return Err(CatalogError::Conflict);
        }
        if input.action == Action::Restart {
            if let Phase::Complete {
                summary,
                catalog_digest,
            } = &state.phase
            {
                state.previous_complete = Some(Certificate {
                    summary: summary.clone(),
                    catalog_digest: catalog_digest.clone(),
                });
            }
            state.phase = Phase::Capturing {
                after: None,
                summary: Summary::default(),
                catalog_digest: None,
            };
        } else {
            let query = state.query().ok_or(CatalogError::Conflict)?;
            let frame = self.inspect_audit_preparation(query, cancel).await?;
            state.phase = advance_phase(&state.phase, &frame)?;
        }
        state.revision = state
            .revision
            .checked_add(1)
            .ok_or(CatalogError::Conflict)?;
        state.actor = Some(input.actor);
        state.reason = input.reason;
        state.client_binding = Some(input.client_binding);
        state.last_request = Some(request);
        state.last_operation = Some(operation);
        // Restart persists the closed state before any source listing or probe.
        self.save_audit_preparation(&state, etag, cancel).await?;
        Ok(state)
    }

    #[cfg(test)]
    pub(crate) async fn initialize_canonical_audit_preparation(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(), CatalogError> {
        let source = self.audit_source()?;
        let (saved, etag) = self.load_audit_preparation().await?;
        if saved
            .as_ref()
            .is_some_and(|state| state.source == source && state.ready())
        {
            return Ok(());
        }
        // An interrupted operator preparation must be resumed explicitly, never
        // promoted by the automatic fresh-bootstrap path.
        if saved.is_some() {
            return Err(CatalogError::Conflict);
        }
        let mut state = State::new(source);
        state.revision = 1;
        state.reason = "Validate canonical catalog audit capture".into();
        self.save_audit_preparation(&state, etag, cancel).await?;
        loop {
            let (saved, etag) = self.load_audit_preparation().await?;
            let mut current = saved.ok_or(CatalogError::Conflict)?;
            if current != state {
                return Err(CatalogError::Conflict);
            }
            let query = current.query().ok_or(CatalogError::Conflict)?;
            let frame = self.inspect_audit_preparation(query, cancel).await?;
            current.phase = advance_phase(&current.phase, &frame)?;
            current.revision = current
                .revision
                .checked_add(1)
                .ok_or(CatalogError::Conflict)?;
            self.save_audit_preparation(&current, etag, cancel).await?;
            state = current;
            if state.ready() {
                return Ok(());
            }
        }
    }
}

fn advance_phase(phase: &Phase, frame: &Frame) -> Result<Phase, CatalogError> {
    if frame.entries.iter().any(|entry| entry.authority.is_none()) {
        return Err(CatalogError::Invalid(
            "Catalog audit actor mapping is incomplete",
        ));
    }
    let (mut summary, expected_catalog) = match phase {
        Phase::Capturing {
            summary,
            catalog_digest,
            ..
        } => (summary.clone(), catalog_digest.as_deref()),
        Phase::Verifying {
            summary,
            catalog_digest,
            ..
        } => (summary.clone(), Some(catalog_digest.as_str())),
        Phase::Complete { .. } => return Err(CatalogError::Conflict),
    };
    if expected_catalog.is_some_and(|digest| digest != frame.catalog_digest) {
        return Err(CatalogError::Conflict);
    }
    let count = u64::try_from(frame.entries.len()).map_err(|_| CatalogError::Conflict)?;
    let counter = match frame
        .query
        .after
        .as_ref()
        .map_or(Kind::Audits, |cursor| cursor.kind)
    {
        Kind::Audits => &mut summary.audits,
        Kind::Authorities => &mut summary.authorities,
        Kind::Heads => &mut summary.heads,
    };
    *counter = counter.checked_add(count).ok_or(CatalogError::Conflict)?;
    summary.digest = hash(&(
        "crab catalog audit inventory frame v1",
        summary.digest,
        &frame.digest,
    ))?;
    match phase {
        Phase::Capturing { .. } if frame.next.is_none() => Ok(Phase::Verifying {
            after: None,
            summary: Summary::default(),
            captured: summary,
            catalog_digest: frame.catalog_digest.clone(),
        }),
        Phase::Capturing { .. } => Ok(Phase::Capturing {
            after: frame.next.clone(),
            summary,
            catalog_digest: Some(frame.catalog_digest.clone()),
        }),
        Phase::Verifying { captured, .. } if frame.next.is_none() => {
            if summary != *captured || summary.audits != summary.authorities {
                return Err(CatalogError::Conflict);
            }
            Ok(Phase::Complete {
                summary,
                catalog_digest: frame.catalog_digest.clone(),
            })
        }
        Phase::Verifying { captured, .. } => Ok(Phase::Verifying {
            after: frame.next.clone(),
            summary,
            captured: captured.clone(),
            catalog_digest: frame.catalog_digest.clone(),
        }),
        Phase::Complete { .. } => Err(CatalogError::Conflict),
    }
}
