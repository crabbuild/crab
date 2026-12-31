use cellule::sdk::{
    Application, Cell, Context, HandlerFuture, Invocation, Output, Registry, Storage,
    clone::{self, Object, StructuredValue},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::billing;
use super::{
    Address, Error, Result, actions, agents, catalog, directory, organization, package_registry,
    package_registry_catalog, repository, tenant, timing, xet_index,
};

mod action_dispatch;
#[cfg(test)]
pub(in crate::cells) mod action_output_tests;
mod action_recovery;
mod agent_recovery;
mod artifact_transfer;
mod catalog_recovery;
mod dataset_recovery;
mod issue_transfer_recovery;
mod project_issue_recovery;

pub(crate) use cellule::sdk::storage::SqlValue;

const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_RESULT_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_DOCUMENT_BYTES: usize = 128 * 1024;
const MAX_RETRY_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
// Script and repository class names participate in persisted Cell identities.
// Keep them stable when adding authorities so existing Cells remain addressable.
pub(crate) const SCRIPT: &str = "crab-repository";
pub(crate) const VERSION: &str = "v1";
pub(crate) const INITIALIZE: u32 = 0;
pub(crate) const REPOSITORY_OWNER: u32 = u32::MAX;

pub(crate) struct SqlStatement {
    pub sql: String,
    pub parameters: Vec<SqlValue>,
}

pub(crate) struct SqlBatch {
    pub statements: Vec<SqlStatement>,
}

pub(crate) struct SqlResultSet {
    pub rows: Vec<Vec<SqlValue>>,
    pub rows_affected: u64,
}

// Cell handlers are synchronous. Taking a delta around a read isolates its
// storage calls even when other fixtures are active on different threads.
#[cfg(test)]
thread_local! {
    pub(super) static READ_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct Transaction<'a> {
    storage: &'a Storage,
    now_ms: i64,
    owner_epoch: Option<u64>,
    pub(super) result_bytes: usize,
    pub(super) executor: Option<&'a super::enrollment::Enrollment>,
}

impl<'a> Transaction<'a> {
    pub(in crate::cells) fn alarm(storage: &'a Storage, now_ms: i64) -> Self {
        Self {
            storage,
            now_ms,
            owner_epoch: None,
            result_bytes: MAX_RESULT_BYTES,
            executor: None,
        }
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.now_ms
    }

    #[cfg(test)]
    pub(super) fn wait(&mut self, ms: i64) {
        self.now_ms += ms;
    }

    #[cfg(test)]
    pub(super) fn alarm_deadline(&self) -> Result<Option<i64>> {
        self.storage.get_alarm().map_err(Error::sdk)
    }

    pub(crate) fn owner_epoch(&self) -> Result<u64> {
        self.owner_epoch.ok_or(Error::Unavailable)
    }

    pub(crate) fn apply<T>(
        &self,
        operation: impl FnOnce(&mut Transaction<'_>) -> Result<MutationResult<T>>,
    ) -> Result<MutationResult<T>> {
        // Rejected domain work rolls back in its own scope. Its caller may
        // still commit a terminal decision alongside the transport receipt.
        self.storage
            .transaction_sync(|storage| {
                let mut application = Transaction {
                    storage,
                    now_ms: self.now_ms,
                    owner_epoch: self.owner_epoch,
                    result_bytes: self.result_bytes,
                    executor: self.executor,
                };
                let result = operation(&mut application)?;
                if matches!(result, MutationResult::Rejected(_)) {
                    storage.rollback()?;
                }
                Ok(result)
            })
            .map_err(|error| error.downcast::<Error>().unwrap_or_else(Error::sdk))
    }

    pub(crate) fn document<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        self.storage
            .get(key)
            .map_err(Error::sdk)?
            .map(decode_document)
            .transpose()
    }

    pub(crate) fn put_document<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let value = serde_json::to_value(value)?;
        if serde_json::to_vec(&value)?.len() > MAX_DOCUMENT_BYTES {
            return Err(Error::Invalid("Cell document exceeds its byte limit"));
        }
        // Native KV and application SQL share this SDK transaction. Metadata,
        // indexes, and the command receipt must commit or roll back together.
        self.storage.put_json(key, &value).map_err(Error::sdk)
    }

    pub(crate) fn delete_document(&self, key: &str) -> Result<bool> {
        self.storage.delete(key).map_err(Error::sdk)
    }

    /// Deletes values without decoding them, so that a large one cannot stop
    /// the cleanup of the others. Returns their number.
    pub(in crate::cells) fn delete_first(&self, prefix: &str, limit: usize) -> Result<usize> {
        let options = cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            limit: Some(limit),
            ..Default::default()
        };
        let values = self.storage.list(&options).map_err(Error::sdk)?;
        for (key, _) in &values {
            self.delete_document(key)?;
        }
        Ok(values.len())
    }

    pub(in crate::cells) fn set_alarm(&self, deadline: Option<i64>) -> Result<()> {
        match deadline {
            Some(deadline) => self.storage.set_alarm(deadline),
            None => self.storage.delete_alarm(),
        }
        .map_err(Error::sdk)
    }

    /// Store bytes, which take less space than a document that spells them out.
    ///
    /// Keep them under a prefix of their own, because no document read accepts them.
    pub(in crate::cells) fn put_bytes(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let buffer = Object::ArrayBuffer {
            bytes,
            max_length: None,
            immutable: false,
        };
        let value = StructuredValue {
            root: clone::Value::Reference(0),
            objects: vec![buffer],
        };
        self.storage.put_clone(key, &value).map_err(Error::sdk)
    }

    /// Stored bytes with their keys, the latest key first.
    ///
    /// This reads one row at a time. Finish with it before listing other bytes,
    /// which would end it.
    pub(in crate::cells) fn bytes(
        &self,
        prefix: &str,
    ) -> Result<impl Iterator<Item = Result<(String, Vec<u8>)>> + use<>> {
        self.byte_rows(cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            reverse: true,
            ..Default::default()
        })
    }

    /// Like [`Self::bytes`], but in ascending order and only what follows a key.
    pub(in crate::cells) fn bytes_after(
        &self,
        prefix: &str,
        after: Option<String>,
    ) -> Result<impl Iterator<Item = Result<(String, Vec<u8>)>> + use<>> {
        self.byte_rows(cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            start_after: after,
            ..Default::default()
        })
    }

    /// Every key with a prefix, whatever it holds.
    #[cfg(test)]
    pub(in crate::cells) fn keys(&self, prefix: &str) -> Result<Vec<String>> {
        let options = cellule::sdk::storage::ListOptions {
            prefix: Some(prefix.to_owned()),
            ..Default::default()
        };
        let values = self.storage.list(&options).map_err(Error::sdk)?;
        Ok(values.into_iter().map(|(key, _)| key).collect())
    }

    fn byte_rows(
        &self,
        options: cellule::sdk::storage::ListOptions,
    ) -> Result<impl Iterator<Item = Result<(String, Vec<u8>)>> + use<>> {
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        let rows = self.storage.list_cursor(&options).map_err(Error::sdk)?;
        Ok(rows.map(|row| {
            let (key, value) = row.map_err(Error::sdk)?;
            Ok((key, decode_bytes(value)?))
        }))
    }

    pub(crate) fn documents<T: DeserializeOwned>(
        &self,
        prefix: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        // Descending pagination needs the exclusive upper bound.
        self.document_page(
            prefix,
            cellule::sdk::storage::ListOptions {
                end: before.map(str::to_owned),
                reverse: true,
                ..Default::default()
            },
            limit,
        )
    }

    pub(in crate::cells) fn oldest_before<T: DeserializeOwned>(
        &self,
        prefix: &str,
        end: String,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        self.document_page(
            prefix,
            cellule::sdk::storage::ListOptions {
                end: Some(end),
                ..Default::default()
            },
            limit,
        )
    }

    pub(crate) fn documents_after<T: DeserializeOwned>(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        self.document_page(
            prefix,
            cellule::sdk::storage::ListOptions {
                start_after: after.map(str::to_owned),
                ..Default::default()
            },
            limit,
        )
    }

    fn document_page<T: DeserializeOwned>(
        &self,
        prefix: &str,
        mut options: cellule::sdk::storage::ListOptions,
        limit: usize,
    ) -> Result<Vec<(String, T)>> {
        if !(1..=51).contains(&limit) {
            return Err(Error::Invalid("Cell document page size is invalid"));
        }
        options.prefix = Some(prefix.to_owned());
        options.limit = Some(limit);
        let mut bytes = 0usize;
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        self.storage
            .list(&options)
            .map_err(Error::sdk)?
            .into_iter()
            .map(|(key, value)| {
                if let cellule::storage::StoredValue::Json(json) = &value {
                    bytes = bytes.saturating_add(json.len());
                }
                if bytes > MAX_RESULT_BYTES {
                    return Err(Error::Invalid("Cell document page exceeds its byte limit"));
                }
                decode_document(value).map(|value| (key, value))
            })
            .collect()
    }

    pub(crate) fn install_schema(&self, schema: &str) -> Result<()> {
        let (remaining, _, _) = self.storage.sql_ingest(schema).map_err(Error::sdk)?;
        if !remaining.trim().is_empty() {
            return Err(Error::Invalid("Cell schema contains incomplete SQL"));
        }
        Ok(())
    }

    pub(crate) fn sql(&self, batch: &SqlBatch) -> Result<Vec<SqlResultSet>> {
        batch
            .statements
            .iter()
            .map(|statement| self.query(&statement.sql, &statement.parameters))
            .collect()
    }

    pub(crate) fn query(&self, sql: &str, parameters: &[SqlValue]) -> Result<SqlResultSet> {
        #[cfg(test)]
        READ_CALLS.set(READ_CALLS.get() + 1);
        let mut cursor = self
            .storage
            .sql_cursor(sql, parameters)
            .map_err(Error::sdk)?;
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        while let Some(row) = cursor.next_raw().map_err(Error::sdk)? {
            bytes += row
                .iter()
                .map(|value| match value {
                    SqlValue::Text(value) => value.len(),
                    SqlValue::Blob(value) => value.len(),
                    _ => 8,
                })
                .sum::<usize>();
            if bytes > MAX_RESULT_BYTES {
                return Err(Error::Invalid("Cell SQL result exceeds its byte limit"));
            }
            rows.push(row);
        }
        let rows_affected = if cursor.rows_written() == 0 {
            0
        } else {
            drop(cursor);
            // Cellar reports total writes, including triggers. CAS callers
            // need SQLite's direct statement count on this same turn.
            let mut changes = self
                .storage
                .sql_cursor("SELECT changes()", &[])
                .map_err(Error::sdk)?;
            match changes.next_raw().map_err(Error::sdk)?.as_deref() {
                Some([SqlValue::Integer(count)]) => u64::try_from(*count)
                    .map_err(|_| Error::Invalid("SQL affected-row count is negative"))?,
                _ => return Err(Error::Invalid("SQL affected-row count is invalid")),
            }
        };
        Ok(SqlResultSet {
            rows,
            rows_affected,
        })
    }
}

fn decode_document<T: DeserializeOwned>(value: cellule::storage::StoredValue) -> Result<T> {
    let cellule::storage::StoredValue::Json(json) = value else {
        return Err(Error::Invalid("Cell document is not JSON"));
    };
    if json.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::Invalid("Cell document exceeds its byte limit"));
    }
    serde_json::from_str(&json).map_err(Error::sdk)
}

fn decode_bytes(value: cellule::storage::StoredValue) -> Result<Vec<u8>> {
    let cellule::storage::StoredValue::Structured(value) = value else {
        return Err(Error::Invalid("Cell value is a document"));
    };
    let mut value = clone::decode(&value).map_err(|_| Error::Invalid("Cell value is damaged"))?;
    match value.objects.pop() {
        Some(Object::ArrayBuffer { bytes, .. }) => Ok(bytes),
        _ => Err(Error::Invalid("Cell value holds no bytes")),
    }
}

pub(crate) trait Mutation {
    const CLASS: &'static str;
    const ID: u32;
    type Input: DeserializeOwned + Serialize;
    type Output: DeserializeOwned + Serialize;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>>;
}

pub(crate) trait Read {
    // Only cheap, side-effect-free snapshots can opt into a second
    // ingress call. Other reads retain Cellar's native routing policy.
    const RETRY_UNAVAILABLE: bool = false;
    const CLASS: &'static str;
    const ID: u32;
    type Input: DeserializeOwned + Serialize;
    type Output: DeserializeOwned + Serialize;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output>;
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum MutationResult<T> {
    Success(T),
    Rejected(T),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MutationIdentity {
    pub request_id: Uuid,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request<I = Value> {
    pub target: Address,
    pub operation: u32,
    pub mutation: Option<MutationIdentity>,
    pub input: I,
    pub minimum: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reply {
    pub revision: u64,
    pub rejected: bool,
    pub output: Value,
}

pub(super) async fn command_from_alarm<C: Mutation>(
    context: &Context,
    target: Address,
    input: C::Input,
) -> Result<C::Output> {
    if target.class() != C::CLASS {
        return Err(Error::Invalid("Command belongs to another Cell authority"));
    }
    let now_ms = super::unix_now_ms()?;
    let request = Request {
        target,
        operation: C::ID,
        mutation: Some(MutationIdentity {
            request_id: Uuid::now_v7(),
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(60_000),
        }),
        minimum: None,
        input: serde_json::to_value(input)?,
    };
    Ok(serde_json::from_value(
        fetch_cell(context, request).await?.output,
    )?)
}

async fn fetch_cell(context: &Context, request: Request) -> Result<Reply> {
    let target = request.target;
    // The native output gate proves the other Cell's decision durable before
    // the caller advances or acknowledges its queued work.
    let mut response = context
        .namespace(target.namespace())
        .map_err(Error::sdk)?
        .get_by_name(&target.name())
        .fetch(
            context,
            cellule::sdk::Request {
                url: format!("http://crab{}", target.path()),
                method: "POST".into(),
                headers: vec![("content-type".into(), "application/json".into())],
                body: cellule::engine_api::RequestBody::Bytes(serde_json::to_vec(&request)?.into()),
                entrypoint: None,
            },
        )
        .await
        .map_err(Error::sdk)?;
    if response.status == 428 {
        return Err(Error::NotInitialized);
    }
    if response.status != 200
        || response.websocket.is_some()
        || response.body.len() > MAX_RESULT_BYTES
    {
        return Err(Error::Unavailable);
    }
    // Cellar relays peer replies as streams even for an owner's bounded JSON
    // result. Apply the same byte limit before decoding either representation.
    if let Some(mut stream) = response.stream.take() {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(std::io::Error::other).map_err(Error::sdk)?;
            if response.body.len().saturating_add(chunk.len()) > MAX_RESULT_BYTES {
                return Err(Error::Invalid("Cell result exceeds its byte limit"));
            }
            response.body.extend_from_slice(&chunk);
        }
    }
    Ok(serde_json::from_slice(&response.body)?)
}

async fn request_bytes(
    context: &Context,
    body: cellule::engine_api::RequestBody,
) -> Result<Vec<u8>> {
    let mut stream = context.take_body(body).map_err(Error::sdk)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(std::io::Error::other).map_err(Error::sdk)?;
        if bytes.len().saturating_add(chunk.len()) > MAX_REQUEST_BYTES {
            return Err(Error::Invalid("Cell request exceeds its byte limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) struct RepositoryHost {
    pub(super) agent_host: Option<Arc<super::enrollment::AgentHost>>,
    pub(super) executor: Option<Arc<super::enrollment::Enrollment>>,
    pub(super) publications: Arc<super::loaded::Publications>,
    pub(super) local: Arc<LocalOwner>,
    pub sql_work: tokio::sync::mpsc::Sender<repository::iceberg_wakes::Wake>,
    pub source_work: tokio::sync::mpsc::Sender<crate::cells::repository::actions::push::Work>,
}

#[derive(Default)]
struct ApplicationCell {
    // Retirement must exclude an in-flight open for the same job, even
    // after its slot is reassigned. Independent jobs can open together.
    opening: Vec<tokio::sync::Mutex<()>>,
    // Keeps an ActionRun loaded while its jobs run.
    running: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    alarm_cursor: std::sync::atomic::AtomicUsize,
    class: &'static str,
    owner: Option<Arc<RepositoryHost>>,
    database_budget: Option<u64>,
    // A request found the tables of this Cell's repository. They stay, so later
    // requests don't look for them in the whole schema again.
    identified: AtomicBool,
    raft_activation: Option<Uuid>,
    // Tells this process when Cellar unloads the Cell of a repository.
    loaded: OnceLock<super::loaded::Loaded>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct OwnerNode {
    pub(crate) name: String,
    pub(crate) advertise: String,
    pub(crate) generation: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct OwnerProof {
    pub(crate) node: OwnerNode,
    pub(crate) epoch: u64,
}

/// This process as an owner of Repository Cells.
///
/// Cellar holds every answer of a Cell until its newest commit is durable.
/// Requests for a busy repository would then wait for each other's pushes just
/// to learn its owner, which reveals none of them. A Cell in the process that
/// asks hands its proof over here instead.
pub(crate) struct LocalOwner {
    pub(super) agent_server: std::sync::OnceLock<std::sync::Weak<crate::server::Server>>,
    pub(super) agent_wakes: tokio::sync::broadcast::Sender<agents::Wake>,
    node: OwnerNode,
    lookups: Mutex<HashMap<Uuid, oneshot::Sender<OwnerProof>>>,
    pub(super) loaded: Arc<super::loaded::LoadedCells>,
}

impl LocalOwner {
    pub(crate) fn new(node: OwnerNode) -> Arc<Self> {
        Arc::new(Self {
            node,
            agent_server: Default::default(),
            agent_wakes: tokio::sync::broadcast::channel(32).0,
            lookups: Mutex::default(),
            loaded: Arc::default(),
        })
    }

    pub(super) fn lookup(self: &Arc<Self>) -> OwnerLookup {
        let (answer, proof) = oneshot::channel();
        let id = Uuid::now_v7();
        self.lookups().insert(id, answer);
        OwnerLookup {
            id,
            proof,
            owner: Arc::clone(self),
        }
    }

    fn lookups(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, oneshot::Sender<OwnerProof>>> {
        self.lookups.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A question about a repository's owner that a Cell of this process can answer.
pub(super) struct OwnerLookup {
    pub(super) id: Uuid,
    pub(super) proof: oneshot::Receiver<OwnerProof>,
    owner: Arc<LocalOwner>,
}

impl Drop for OwnerLookup {
    fn drop(&mut self) {
        self.owner.lookups().remove(&self.id);
    }
}

async fn sql_alarm(context: &Context, host: Option<&RepositoryHost>) -> Result<()> {
    use repository::iceberg_wakes::{Wake, take_due};
    let storage = context.storage().map_err(Error::sdk)?;
    let now = super::unix_now_ms()?;
    let work = storage
        .transaction_sync(|s| Ok(take_due(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)?;
    if work.empty() {
        return Ok(());
    }
    let Some(host) = host else { return Ok(()) };
    let repository = context
        .identity()
        .and_then(|identity| identity.name.as_deref())
        .and_then(|name| Uuid::parse_str(name).ok())
        .ok_or(Error::Unavailable)?;
    // The dispatcher claims the lease from this same Cell. Never await
    // channel capacity or the claim inside its alarm callback.
    storage.sync().await.map_err(Error::sdk)?;
    if host.sql_work.try_send(Wake { repository, work }).is_err() {
        tracing::debug!(%repository, "SQL recovery wake deferred");
    }
    Ok(())
}

impl Cell for ApplicationCell {
    fn invoke(self: Arc<Self>, context: Context, event: Invocation) -> HandlerFuture<Output> {
        Box::pin(async move {
            let request = match event {
                Invocation::Fetch(request) => request,
                Invocation::Alarm { .. } if self.class == organization::CLASS => {
                    if self.raft_activation.is_none() {
                        enforce_foreign_keys(&context.storage()?)?;
                    }
                    let project = project_issue_recovery::alarm(&context).await;
                    dataset_recovery::alarm(&context).await?;
                    project?;
                    return Ok(Output::Done);
                }
                Invocation::Alarm { .. } if self.class == repository::CLASS => {
                    // Attempt each domain even if a peer fails. Rotate the first
                    // slot while resident. Only the deadlines need to survive eviction.
                    const DOMAINS: usize = 4;
                    let first = self
                        .alarm_cursor
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        % DOMAINS;
                    let mut result = Ok(());
                    for offset in 0..DOMAINS {
                        let next = match (first + offset) % DOMAINS {
                            0 => issue_transfer_recovery::alarm(&context).await,
                            1 => agent_recovery::repository(&context, self.owner.as_deref()).await,
                            2 => action_recovery::repository(&context, self.owner.as_deref()).await,
                            _ => sql_alarm(&context, self.owner.as_deref()).await,
                        };
                        result = result.and(next);
                    }
                    result?;
                    return Ok(Output::Done);
                }
                Invocation::Alarm { .. } if self.class == agents::CLASS => {
                    let host = self.owner.as_ref().and_then(|h| h.agent_host.as_deref());
                    if agents::drive(&context, host).await? {
                        return Ok(Output::Done);
                    }
                    let server = self
                        .owner
                        .as_ref()
                        .and_then(|h| h.local.agent_server.get())
                        .and_then(std::sync::Weak::upgrade);
                    if agents::collect(&context, server.as_deref()).await? {
                        return Ok(Output::Done);
                    }
                    let now = super::unix_now_ms()?;
                    let storage = context.storage()?;
                    let wake = storage
                        .transaction_sync(|s| Ok(agents::alarm(&Transaction::alarm(s, now))?))?;
                    if let (Some(wake), Some(host)) = (wake, &self.owner) {
                        storage.sync().await?;
                        let _ = host.local.agent_wakes.send(wake);
                    }
                    return Ok(Output::Done);
                }
                Invocation::Alarm { .. } if self.class == actions::CLASS => {
                    action_recovery::run(&context, &self).await?;
                    return Ok(Output::Done);
                }
                Invocation::Alarm { .. } if self.class == catalog::CLASS => {
                    catalog_recovery::alarm(&context).await?;
                    return Ok(Output::Done);
                }
                _ => return Ok(Output::Done),
            };
            let body = request_bytes(&context, request.body).await?;
            if body.is_empty() {
                // This call only kept the Cell loaded until now.
                let response = cellule::sdk::http::Response::new(204, Vec::new(), Vec::new());
                return Ok(Output::Http(response.into_http(&context)?));
            }
            let request: Request = serde_json::from_slice(&body)?;
            let identity = context.identity().ok_or(Error::Unavailable)?;
            if request.target.class() != self.class
                || identity.name.as_deref() != Some(request.target.name().as_str())
            {
                return Err(Error::Invalid("Cell route and request authority disagree").into());
            }
            let epoch = match (self.raft_activation, request.target) {
                (Some(activation), Address::Repository(_)) => {
                    super::quorum::owner_epoch(&context.storage()?, activation)?
                }
                _ => identity.epoch,
            };
            if let (Address::Repository(id), Some(owner)) = (request.target, &self.owner) {
                self.loaded
                    .get_or_init(|| owner.local.loaded.enter(id, epoch));
                // Ordinary Cell call chains cannot pin a Raft leader.
                if self.raft_activation.is_none()
                    && let Err(error) = owner.publications.keep(id, identity)
                {
                    tracing::warn!(repository = %id, %error, "Repository Cell can be unloaded during a publication");
                }
            }
            if request.operation == REPOSITORY_OWNER {
                let owner = self.owner.as_ref().ok_or(Error::Unavailable)?;
                if !matches!(request.target, Address::Repository(_)) || request.mutation.is_some() {
                    return Err(
                        Error::Invalid("repository owner query does not match its Cell").into(),
                    );
                }
                context.invocation_authority()?;
                let proof = OwnerProof {
                    node: owner.local.node.clone(),
                    epoch,
                };
                let reply = Reply {
                    revision: epoch,
                    rejected: false,
                    output: serde_json::to_value(&proof)?,
                };
                // A peer's lookup is unknown here and waits for the reply.
                let lookup: Option<Uuid> = serde_json::from_value(request.input)?;
                // A Raft generation must pass the replicated output gate before
                // even this process can rely on it to publish.
                if self.raft_activation.is_none()
                    && let Some(waiting) = lookup.and_then(|id| owner.local.lookups().remove(&id))
                {
                    let _ = waiting.send(proof);
                }
                return Ok(Output::Http(
                    cellule::sdk::http::Response::new(
                        200,
                        serde_json::to_vec(&reply)?,
                        vec![("content-type".into(), "application/json".into())],
                    )
                    .into_http(&context)?,
                ));
            }
            let storage = context.storage()?;
            // Raft commands prohibit PRAGMA. The workspace's bundled SQLite
            // opens its command connections with SQLITE_DEFAULT_FOREIGN_KEYS=1.
            if self.raft_activation.is_none() {
                enforce_foreign_keys(&storage)?;
            }
            let now_ms = super::unix_now_ms()?;
            let measured = self.class == repository::CLASS
                && request.operation == repository::iceberg_query::Change::ID
                && request.mutation.is_some();
            #[cfg(test)]
            let measured = measured || self.class == billing::CLASS && request.mutation.is_some();
            let started = measured.then(timing::mark);
            let reply = storage.transaction_sync(|storage| {
                let mut transaction = Transaction {
                    storage,
                    now_ms,
                    owner_epoch: Some(epoch),
                    result_bytes: if self.raft_activation.is_some() {
                        super::quorum::RESULT_BYTES
                    } else {
                        MAX_RESULT_BYTES
                    },
                    executor: self.owner.as_ref().and_then(|h| h.executor.as_deref()),
                };
                let create = request.operation == INITIALIZE && request.mutation.is_none();
                match request.target {
                    Address::ActionRun(key) => actions::initialize(
                        &transaction,
                        key,
                        request.operation == actions::Start::ID && request.mutation.is_some(),
                    )?,
                    Address::AgentSession(key) => agents::initialize(
                        &transaction,
                        key,
                        request.operation == agents::Start::ID && request.mutation.is_some(),
                    )?,
                    Address::Repository(id) => {
                        if (self.raft_activation.is_some()
                            || !self.identified.load(Ordering::Relaxed))
                            && repository::identify(&transaction, id, create)?
                        {
                            self.identified.store(true, Ordering::Relaxed);
                        }
                        repository::ensure_ready(
                            &transaction,
                            request.operation,
                            request.mutation.is_some(),
                        )?
                    }
                    Address::Organization(id) => {
                        organization::initialize(&transaction, id, create)?
                    }
                    Address::Billing => billing::initialize(&transaction, create)?,
                    Address::Tenant(id) => tenant::initialize(&transaction, id, create)?,
                    Address::Directory => directory::initialize(
                        &transaction,
                        create,
                        request.operation,
                        request.mutation.is_some(),
                    )?,
                    Address::Catalog(partition) => catalog::initialize(
                        &transaction,
                        partition,
                        create,
                        request.mutation.is_some(),
                    )?,
                    Address::XetIndex(partition) => {
                        xet_index::initialize(&transaction, partition, create)?
                    }
                    Address::PackageRegistryCatalog => {
                        package_registry_catalog::initialize(&transaction, create)?
                    }
                    Address::PackageRegistry(id) => {
                        package_registry::initialize(&transaction, id, create)?
                    }
                }
                let writes = create || request.mutation.is_some();
                let reply = execute(&mut transaction, request)?;
                // Include the revision and transport receipt in the same quota
                // decision so a rejected batch leaves its old position intact.
                if let Some(budget) = self.database_budget
                    && writes
                    && storage.sql_database_size()? > budget
                {
                    return Err(Error::XetIndexFull.into());
                }
                Ok(reply)
            });
            let ended = measured.then(timing::mark);
            let response = match reply {
                Ok(reply) => {
                    let bytes = serde_json::to_vec(&reply)?;
                    if bytes.len() > MAX_RESULT_BYTES {
                        return Err(Error::Invalid("Cell result exceeds its byte limit").into());
                    }
                    cellule::sdk::http::Response::new(
                        200,
                        bytes,
                        vec![("content-type".into(), "application/json".into())],
                    )
                }
                Err(error) => {
                    let status = match error.downcast_ref::<Error>() {
                        Some(Error::Invalid(_) | Error::Json(_)) => 400,
                        Some(Error::AttachmentUnavailable) => 422,
                        Some(Error::IndexUnavailable) => 424,
                        Some(Error::XetIndexFull) => 507,
                        Some(Error::SchemaUnavailable) => 423,
                        Some(Error::NotInitialized) => 428,
                        Some(Error::StaleSearch) => 416,
                        Some(Error::AccessDenied) => 403,
                        Some(Error::RequestConflict) => 409,
                        Some(Error::Expired) => 410,
                        Some(Error::StaleRead) => 412,
                        _ => 503,
                    };
                    tracing::warn!(error = %error, status, "Cell invocation failed");
                    cellule::sdk::http::Response::new(
                        status,
                        "{\"error\":\"repository Cell request failed\"}",
                        vec![("content-type".into(), "application/json".into())],
                    )
                }
            };
            // SDK response construction retains Cellar's ownership and durability gate.
            let mut response = response.into_http(&context)?;
            if let (Some(start), Some(end)) = (started, ended) {
                timing::stamp(&mut response.headers, start, end);
            }
            Ok(Output::Http(response))
        })
    }
}

/// SQLite expires every prepared statement of a connection that sets this, so
/// setting it on each call would make each call compile all of its SQL again.
fn enforce_foreign_keys(storage: &Storage) -> Result<()> {
    let enforced = storage
        .sql_cursor("PRAGMA foreign_keys", &[])
        .and_then(|mut cursor| cursor.next_raw())
        .map_err(Error::sdk)?;
    if enforced.as_deref() != Some(&[SqlValue::Integer(1)]) {
        storage
            .sql_cursor("PRAGMA foreign_keys = ON", &[])
            .map_err(Error::sdk)?;
    }
    Ok(())
}

/// Run a declared Raft query against a pinned committed image. The SDK
/// rejects writes, including implicit initialization or schema migration.
pub(super) fn read_image(storage: &Storage, request: Request) -> Result<Reply> {
    let mut tx = Transaction::alarm(storage, super::unix_now_ms()?);
    match request.target {
        Address::Catalog(partition) => catalog::initialize(&tx, partition, false, false)?,
        Address::Organization(id) => organization::initialize(&tx, id, false)?,
        _ => return Err(Error::Invalid("unsupported quorum query")),
    }
    execute(&mut tx, request)
}

fn execute(context: &mut Transaction<'_>, request: Request) -> Result<Reply> {
    #[cfg(test)]
    // Read and mutation IDs occupy separate spaces. A recovery lookup can
    // have the same number as the test reservation envelope.
    if request.target == Address::Billing
        && request.mutation.is_some()
        && request.operation == billing::batch::SUBMIT
    {
        // Each member goes through the ordinary replay path. Persisting another
        // receipt for the grouping would couple retries to one particular batch.
        return billing::batch::apply(context, request, execute_one);
    }
    execute_one(context, request, true)
}

fn execute_one(context: &mut Transaction<'_>, request: Request, prune: bool) -> Result<Reply> {
    if matches!(request.target, Address::Organization(_)) && request.operation != INITIALIZE {
        organization::authorize(
            context,
            request.operation,
            request.mutation.is_some(),
            &request.input,
        )?;
    }
    if matches!(request.target, Address::Tenant(_)) && request.operation != INITIALIZE {
        tenant::authorize(
            context,
            request.operation,
            request.mutation.is_some(),
            &request.input,
        )?;
    }
    let Some(identity) = request.mutation else {
        if request.operation == INITIALIZE {
            return Ok(Reply {
                revision: revision(context, request.target)?,
                rejected: false,
                output: Value::Null,
            });
        }
        let current = revision(context, request.target)?;
        if request.minimum.is_some_and(|minimum| current < minimum) {
            return Err(Error::StaleRead);
        }
        let output = match request.target {
            Address::Repository(_) => {
                repository::dispatch_read(context, request.operation, request.input)?
            }
            Address::Organization(_) => {
                organization::dispatch_read(context, request.operation, request.input)?
            }
            Address::Billing => billing::dispatch_read(context, request.operation, request.input)?,
            Address::Tenant(_) => tenant::dispatch_read(context, request.operation, request.input)?,
            Address::Directory => {
                directory::dispatch_read(context, request.operation, request.input)?
            }
            Address::Catalog(partition) => {
                catalog::dispatch_read(context, partition, request.operation, request.input)?
            }
            Address::XetIndex(_) => {
                xet_index::dispatch_read(context, request.operation, request.input)?
            }
            Address::PackageRegistryCatalog => {
                package_registry_catalog::dispatch_read(context, request.operation, request.input)?
            }
            Address::AgentSession(key) => {
                agents::read(context, key, request.operation, request.input)?
            }
            Address::ActionRun(key) => {
                actions::read(context, key, request.operation, request.input)?
            }
            Address::PackageRegistry(_) => {
                package_registry::dispatch_read(context, request.operation, request.input)?
            }
        };
        return Ok(Reply {
            revision: revision(context, request.target)?,
            rejected: false,
            output,
        });
    };
    if identity.expires_at_ms <= identity.issued_at_ms
        || identity.expires_at_ms.saturating_sub(identity.issued_at_ms) > MAX_RETRY_WINDOW_MS
        || identity.issued_at_ms > context.now_ms.saturating_add(30_000)
    {
        return Err(Error::Invalid("Cell command lifetime is invalid"));
    }
    let receipts = match request.target {
        // The log knows a repeated append by the receipts of its pushes. Another one
        // here would add several pages to every push.
        Address::Repository(_) if request.operation == repository::git_log::Append::ID => None,
        _ => Some(command_receipts(request.target)),
    };
    let receipt = match receipts {
        Some(receipts) => {
            let payload = serde_json::to_vec(&(
                request.operation,
                identity.issued_at_ms,
                identity.expires_at_ms,
                &request.input,
            ))?;
            let digest = blake3::hash(&payload);
            if let Some(reply) = replay(context, receipts, identity, &digest, prune)? {
                return Ok(reply);
            }
            Some((receipts, digest))
        }
        None => None,
    };
    // Replay precedes expiry and archive checks; fresh expired IDs never execute.
    if identity.expires_at_ms <= context.now_ms {
        return Err(Error::Expired);
    }
    let result = context.apply(|application| match request.target {
        Address::Repository(_) => {
            repository::dispatch_mutation(application, request.operation, request.input)
        }
        Address::Organization(_) => {
            organization::dispatch_mutation(application, request.operation, request.input)
        }
        Address::Billing => {
            billing::dispatch_mutation(application, request.operation, request.input)
        }
        Address::Tenant(_) => {
            tenant::dispatch_mutation(application, request.operation, request.input)
        }
        Address::Directory => {
            directory::dispatch_mutation(application, request.operation, request.input)
        }
        Address::Catalog(partition) => {
            catalog::dispatch_mutation(application, partition, request.operation, request.input)
        }
        Address::XetIndex(_) => {
            xet_index::dispatch_mutation(application, request.operation, request.input)
        }
        Address::PackageRegistryCatalog => package_registry_catalog::dispatch_mutation(
            application,
            request.operation,
            request.input,
        ),
        Address::AgentSession(key) => {
            agents::write(application, key, request.operation, request.input)
        }
        Address::ActionRun(key) => {
            actions::write(application, key, request.operation, request.input)
        }
        Address::PackageRegistry(_) => {
            package_registry::dispatch_mutation(application, request.operation, request.input)
        }
    })?;
    let (rejected, output) = match result {
        MutationResult::Success(value) => (false, value),
        MutationResult::Rejected(value) => (true, value),
    };
    let reply = Reply {
        revision: revision(context, request.target)?,
        rejected,
        output,
    };
    let Some((receipts, digest)) = receipt else {
        return Ok(reply);
    };
    let bytes = serde_json::to_vec(&reply)?;
    if bytes.len() > MAX_RESULT_BYTES {
        return Err(Error::Invalid("Cell command output exceeds its byte limit"));
    }
    context.storage.sql_cursor(
        &format!("INSERT INTO {receipts}(request_id, digest, expires_at_ms, reply) VALUES (?, ?, ?, ?)"),
        &[SqlValue::Blob(identity.request_id.as_bytes().to_vec()), SqlValue::Blob(digest.as_bytes().to_vec()), SqlValue::Integer(identity.expires_at_ms), SqlValue::Blob(bytes)],
    ).map_err(Error::sdk)?;
    Ok(reply)
}

/// Table with the receipts of the commands that one kind of Cell ran.
fn command_receipts(target: Address) -> &'static str {
    match target {
        Address::Repository(_) => "repository_command_receipts",
        Address::ActionRun(_) => "action_run_receipts",
        Address::AgentSession(_) => "agent_session_receipts",
        Address::Directory => "directory_command_receipts",
        Address::Organization(_) => "organization_command_receipts",
        Address::Tenant(_) => "tenant_command_receipts",
        Address::Catalog(_) => "catalog_command_receipts",
        Address::XetIndex(_) => "xet_index_command_receipts",
        Address::PackageRegistryCatalog => "package_registry_catalog_command_receipts",
        Address::Billing => "billing_command_receipts",
        Address::PackageRegistry(_) => "registry_command_receipts",
    }
}

/// The reply of a command that ran before, if this is its repetition.
fn replay(
    context: &Transaction<'_>,
    receipts: &str,
    identity: MutationIdentity,
    digest: &blake3::Hash,
    prune: bool,
) -> Result<Option<Reply>> {
    // All reservations in a batch share a clock. Sweep once, since a full
    // group inserts fewer receipts than one bounded sweep can retire.
    if prune {
        context.storage.sql_cursor(
            &format!("DELETE FROM {receipts} WHERE request_id IN (SELECT request_id FROM {receipts} WHERE expires_at_ms <= ? ORDER BY expires_at_ms LIMIT 128)"),
            &[SqlValue::Integer(context.now_ms.saturating_sub(MAX_RETRY_WINDOW_MS))],
        ).map_err(Error::sdk)?;
    }
    let mut existing = context
        .storage
        .sql_cursor(
            &format!("SELECT digest, reply FROM {receipts} WHERE request_id = ?"),
            &[SqlValue::Blob(identity.request_id.as_bytes().to_vec())],
        )
        .map_err(Error::sdk)?;
    let Some(row) = existing.next_raw().map_err(Error::sdk)? else {
        return Ok(None);
    };
    let [SqlValue::Blob(stored_digest), SqlValue::Blob(reply)] = row.as_slice() else {
        return Err(Error::Invalid("Cell command receipt is invalid"));
    };
    if stored_digest.as_slice() != digest.as_bytes() {
        return Err(Error::RequestConflict);
    }
    Ok(Some(serde_json::from_slice(reply)?))
}

fn revision(context: &Transaction<'_>, target: Address) -> Result<u64> {
    let sql = match target {
        Address::Repository(_) => {
            "SELECT app_revision FROM repository_identity WHERE singleton = 1"
        }
        Address::AgentSession(_) => {
            "SELECT app_revision FROM agent_session_identity WHERE singleton = 1"
        }
        Address::ActionRun(_) => "SELECT app_revision FROM action_run_identity WHERE singleton = 1",
        Address::Directory => "SELECT app_revision FROM directory_identity WHERE singleton = 1",
        Address::Organization(_) => {
            "SELECT app_revision FROM organization_identity WHERE singleton = 1"
        }
        Address::Billing => "SELECT app_revision FROM billing_identity WHERE singleton = 1",
        Address::Tenant(_) => "SELECT app_revision FROM tenant_identity WHERE singleton = 1",
        Address::Catalog(_) => return catalog::revision(context),
        Address::XetIndex(_) => return xet_index::revision(context),
        Address::PackageRegistryCatalog => {
            "SELECT app_revision FROM package_registry_catalog_identity WHERE singleton = 1"
        }
        Address::PackageRegistry(_) => {
            "SELECT app_revision FROM registry_identity WHERE singleton = 1"
        }
    };
    let result = context.sql(&SqlBatch {
        statements: vec![SqlStatement {
            sql: sql.into(),
            parameters: vec![],
        }],
    })?;
    match result
        .first()
        .and_then(|set| set.rows.first())
        .and_then(|row| row.first())
    {
        Some(SqlValue::Integer(value)) => {
            u64::try_from(*value).map_err(|_| Error::Invalid("Cell revision is negative"))
        }
        _ => Err(Error::Invalid("Cell revision is missing")),
    }
}

#[cfg(test)]
pub(crate) fn compiled(owner: Option<Arc<RepositoryHost>>) -> Result<Arc<dyn Application>> {
    compiled_with_xet_limit(owner, xet_index::INDEX_BYTES)
}

#[cfg(test)]
pub(crate) fn compiled_with_xet_limit(
    owner: Option<Arc<RepositoryHost>>,
    xet_limit: u64,
) -> Result<Arc<dyn Application>> {
    register(owner, xet_limit, false)
}

pub(super) fn register(
    owner: Option<Arc<RepositoryHost>>,
    xet_limit: u64,
    quorum: bool,
) -> Result<Arc<dyn Application>> {
    let registry = Registry::new(|context, event| {
        Box::pin(async move {
            let Invocation::Fetch(mut request) = event else {
                return Ok(Output::Done);
            };
            let url = url::Url::parse(&request.url)?;
            // Cellar cannot safely redispatch streamed bodies. This bounded
            // command envelope must remain replayable when an owner route expires.
            let body = request_bytes(&context, request.body).await?;
            let target = Address::parse(url.path())?;
            request.body = cellule::engine_api::RequestBody::Bytes(body.into());
            let mut response = context
                .namespace(target.namespace())?
                .get_by_name(&target.name())
                .fetch(&context, request)
                .await?;
            timing::gated(&mut response.headers);
            Ok(Output::Http(response))
        })
    });
    let mut registry = registry;
    for &(_, class) in super::runtime::CELL_BINDINGS {
        let host = matches!(class, repository::CLASS | actions::CLASS | agents::CLASS)
            .then(|| owner.clone())
            .flatten();
        let factory = move |_: Context, _: &cellule::sdk::CellIdentity| {
            let mut cell = ApplicationCell {
                class,
                owner: host.clone(),
                raft_activation: quorum.then(Uuid::now_v7),
                ..Default::default()
            };
            match class {
                xet_index::CLASS => cell.database_budget = Some(xet_limit),
                actions::CLASS => {
                    cell.opening = (0..actions::MAX_JOBS)
                        .map(|_| tokio::sync::Mutex::new(()))
                        .collect()
                }
                _ => {}
            }
            Ok(Arc::new(cell) as Arc<dyn Cell>)
        };
        registry = if quorum {
            registry.raft_cell(super::quorum::definition(class)?, factory)
        } else {
            registry.cell(class, factory)
        }
        .map_err(Error::sdk)?;
    }
    Ok(Arc::new(registry))
}

pub(in crate::cells) fn invoke_mutation<T: Mutation>(
    context: &mut Transaction<'_>,
    input: serde_json::Value,
) -> crate::cells::Result<MutationResult<serde_json::Value>> {
    let input = serde_json::from_value(input)?;
    Ok(match T::execute(context, input)? {
        MutationResult::Success(value) => MutationResult::Success(serde_json::to_value(value)?),
        MutationResult::Rejected(value) => MutationResult::Rejected(serde_json::to_value(value)?),
    })
}

pub(in crate::cells) fn invoke_read<T: Read>(
    context: &mut Transaction<'_>,
    input: serde_json::Value,
) -> crate::cells::Result<serde_json::Value> {
    Ok(serde_json::to_value(T::execute(
        context,
        serde_json::from_value(input)?,
    )?)?)
}
