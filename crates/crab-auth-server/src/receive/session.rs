use std::time::{SystemTime, UNIX_EPOCH};

use crab_auth::PushRefUpdate;
use crab_git::RepositoryUrl;
use crab_storage::{StorageError, Store, StoreLayout, build_static_env_store};
use object_store::path::Path as ObjectPath;

use super::{
    PreparedViewScope, ProtectedCapsulePushPlan, PushPrepareRecord, build_capsule_prepare_record,
    invalid, receive_provider, validate_prepare_record_shape, validate_push_id,
};
use crate::error::{AuthServerError, Result};

const DEFAULT_MAX_PUSH_PLAN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_VERIFIED_RECEIVE_BYTES: u64 = 128 * 1024 * 1024;

/// Server-owned context for one protected-push receive session.
pub struct ReceiveContext {
    store: Store,
    router: StoreLayout<Store>,
    repo_prefix: String,
    push_id: String,
    max_push_plan_bytes: u64,
}

impl ReceiveContext {
    /// Opens a receive session from helper CLI inputs.
    pub fn open(repo_url: &str, push_id: &str, provider: &str) -> Result<Self> {
        let parsed = RepositoryUrl::parse(repo_url).map_err(AuthServerError::from)?;
        validate_push_id(push_id)?;
        let provider = receive_provider(provider)?;
        let store = build_static_env_store(&parsed.bucket, provider)?;
        Ok(Self::from_store(
            store,
            parsed.repo_prefix,
            push_id.to_owned(),
        ))
    }

    /// Builds a receive session around an already constructed object store.
    pub fn from_store(store: Store, repo_prefix: String, push_id: String) -> Self {
        let router = StoreLayout::new(store.clone(), repo_prefix.clone());
        Self::from_store_and_layout(store, router, repo_prefix, push_id)
    }

    /// Builds a receive session with an explicit immutable-object namespace.
    pub fn from_store_with_global_prefix(
        store: Store,
        repo_prefix: String,
        global_prefix: String,
        push_id: String,
    ) -> Self {
        let router =
            StoreLayout::with_global_prefix(store.clone(), repo_prefix.clone(), global_prefix);
        Self::from_store_and_layout(store, router, repo_prefix, push_id)
    }

    fn from_store_and_layout(
        store: Store,
        router: StoreLayout<Store>,
        repo_prefix: String,
        push_id: String,
    ) -> Self {
        Self {
            store,
            router,
            repo_prefix,
            push_id,
            max_push_plan_bytes: DEFAULT_MAX_PUSH_PLAN_BYTES,
        }
    }

    /// Sets the push-plan size limit for focused tests and constrained callers.
    #[must_use]
    pub fn with_max_push_plan_bytes(mut self, max_push_plan_bytes: u64) -> Self {
        self.max_push_plan_bytes = max_push_plan_bytes;
        self
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn router(&self) -> &StoreLayout<Store> {
        &self.router
    }

    pub fn repo_prefix(&self) -> &str {
        &self.repo_prefix
    }

    pub fn push_id(&self) -> &str {
        &self.push_id
    }

    pub(crate) async fn validate_root(&self) -> Result<()> {
        crab_metadata::capsule_protocol::load_root(&self.router)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn read_plan_body(&self) -> Result<bytes::Bytes> {
        let path = ObjectPath::from(format!(
            "{}/staging/{}/push-plan.json",
            self.repo_prefix, self.push_id
        ));
        let meta = self.store.head(&path).await?;
        if meta.size == 0 {
            return Err(invalid("push-plan.json is empty"));
        }
        if meta.size > self.max_push_plan_bytes {
            return Err(invalid("push-plan.json is too large"));
        }
        let (body, _) = self.store.get_with_etag(&path).await?;
        Ok(body)
    }

    pub(crate) async fn read_plan_document(&self) -> Result<ProtectedCapsulePushPlan> {
        #[derive(serde::Deserialize)]
        struct PlanHeader {
            schema_version: u32,
        }
        let body = self.read_plan_body().await?;
        let header: PlanHeader = serde_json::from_slice(&body)
            .map_err(|e| invalid(format!("invalid push-plan JSON: {e}")))?;
        if header.schema_version
            != crab_remote::protected::PROTECTED_CAPSULE_PUSH_PLAN_SCHEMA_VERSION
        {
            return Err(invalid("unsupported push-plan schema_version"));
        }
        // Native and published manifest plans can both declare schema 1.
        // Decode the strict native shape before acquiring any writer fences.
        serde_json::from_slice(&body).map_err(|e| invalid(format!("invalid push-plan JSON: {e}")))
    }

    pub async fn write_prepare_record(
        &self,
        view_ref_updates: Vec<PushRefUpdate>,
        view_scope: Option<PreparedViewScope>,
    ) -> Result<PushPrepareRecord> {
        // Capture only native ref authority before persisting a session; a
        // missing or corrupt root must not authorize legacy metadata or writes.
        let root = crab_metadata::capsule_protocol::load_root(&self.router).await?;
        root.record().root().require_current_format()?;
        let view = crab_read::capsule_protocol::open_ref_view_from_root(&self.router, root).await?;
        let record = build_capsule_prepare_record(
            &self.repo_prefix,
            &self.push_id,
            view.root_snapshot().record().root().generation(),
            view.root_snapshot().record().digest(),
            view.refs(),
            view_ref_updates,
            view_scope,
        )?;
        let bytes = serde_json::to_vec_pretty(&record)
            .map_err(|e| AuthServerError::Internal(format!("prepare record serialize: {e}")))?;
        self.store
            .put_exact(&self.prepare_record_path(), bytes::Bytes::from(bytes))
            .await?;
        Ok(record)
    }

    pub async fn read_prepare_record(&self) -> Result<PushPrepareRecord> {
        let (body, _) = self
            .store
            .get_with_etag(&self.prepare_record_path())
            .await?;
        let record: PushPrepareRecord = serde_json::from_slice(&body)
            .map_err(|e| invalid(format!("invalid prepare record JSON: {e}")))?;
        validate_prepare_record_shape(&record, &self.repo_prefix, &self.push_id)?;
        Ok(record)
    }

    pub async fn cleanup_prepare_record(&self) -> Result<()> {
        for path in [self.prepare_record_path(), self.verified_receive_path()] {
            match self.store.delete(&path).await {
                Ok(()) | Err(StorageError::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub(crate) async fn write_verified_receive(&self, body: bytes::Bytes) -> Result<()> {
        if body.is_empty() || body.len() as u64 > MAX_VERIFIED_RECEIVE_BYTES {
            return Err(invalid(
                "verified receive evidence exceeds the supported size",
            ));
        }
        self.store
            .put_exact(&self.verified_receive_path(), body)
            .await?;
        Ok(())
    }

    pub(crate) async fn read_verified_receive(&self) -> Result<bytes::Bytes> {
        let path = self.verified_receive_path();
        let meta = self.store.head(&path).await?;
        if meta.size == 0 || meta.size > MAX_VERIFIED_RECEIVE_BYTES {
            return Err(invalid("verified receive evidence has an invalid size"));
        }
        let (body, _) = self.store.get_with_etag(&path).await?;
        Ok(body)
    }

    pub async fn cleanup_staging(&self) -> Result<()> {
        let prefix = ObjectPath::from(format!("{}/staging/{}/", self.repo_prefix, self.push_id));
        self.store.delete_prefix(&prefix).await?;
        Ok(())
    }

    pub async fn cleanup_expired_staging(&self) -> Result<u64> {
        let ttl_secs = std::env::var("CRAB_AUTH_STAGING_TTL_SECONDS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(24 * 60 * 60);
        if ttl_secs == 0 {
            return Ok(0);
        }
        let ttl_secs = ttl_secs.min(i64::MAX as u64) as i64;

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| AuthServerError::Internal(format!("system clock before UNIX epoch: {e}")))?
            .as_secs() as i64;
        let cutoff = now_secs.saturating_sub(ttl_secs);
        let staging_prefix = format!("{}/staging/", self.repo_prefix);
        let active_prefix = format!("{}/staging/{}/", self.repo_prefix, self.push_id);
        let mut deleted = 0;

        for object in self
            .store
            .list_prefix(&ObjectPath::from(staging_prefix))
            .await?
        {
            let key = object.location.as_ref();
            if key.starts_with(&active_prefix) || object.last_modified.timestamp() >= cutoff {
                continue;
            }
            match self.store.delete(&object.location).await {
                Ok(()) => deleted += 1,
                Err(StorageError::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let session_prefix =
            ObjectPath::from(format!("{}/protected-push-sessions/", self.repo_prefix));
        let active_sessions = [self.prepare_record_path(), self.verified_receive_path()];
        for object in self.store.list_prefix(&session_prefix).await? {
            if active_sessions.contains(&object.location)
                || object.last_modified.timestamp() >= cutoff
            {
                continue;
            }
            match self.store.delete(&object.location).await {
                Ok(()) => deleted += 1,
                Err(StorageError::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(deleted)
    }

    fn prepare_record_path(&self) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/protected-push-sessions/{}.json",
            self.repo_prefix, self.push_id
        ))
    }

    fn verified_receive_path(&self) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/protected-push-sessions/{}.verified.json",
            self.repo_prefix, self.push_id
        ))
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
