//! Coordination-domain errors.

/// Coordination-domain result alias.
pub type Result<T> = std::result::Result<T, CoordinationError>;

/// Errors raised by active-active write coordination contracts.
#[derive(Debug, thiserror::Error)]
pub enum CoordinationError {
    #[cfg(feature = "object-store-lock")]
    #[error("invalid registered branch head: {source}")]
    RefGrant {
        #[source]
        source: crab_metadata::error::MetadataError,
    },

    #[error("coordination storage operation failed for {path}: {source}")]
    #[cfg(feature = "object-store-lock")]
    ObjectStore {
        path: String,
        #[source]
        source: object_store::Error,
    },

    #[error("coordination CAS conflict on {path}")]
    CasConflict {
        path: String,
        expected_etag: Option<String>,
    },

    #[error("coordination non-fast-forward on {ref_name}: have {have}, want {want}")]
    NonFastForward {
        ref_name: String,
        have: String,
        want: String,
    },

    #[error("coordination state not found: {path}")]
    NotFound { path: String },

    #[error("coordination configuration error in {origin}: {key}")]
    Configuration { key: String, origin: String },

    #[error("coordination operation exceeded its retry deadline for {path}: {source}")]
    RetryDeadline {
        path: String,
        #[source]
        source: Box<CoordinationError>,
    },

    #[error("coordination serialization failed for {context}: {source}")]
    Serialize {
        key: String,
        context: &'static str,
        #[source]
        source: serde_json::Error,
    },

    #[error("push lock for {ref_name} is held by {holder}")]
    PushLockHeld {
        ref_name: String,
        holder: String,
        expires_at_unix: Option<u64>,
    },

    #[error("malformed push lock at {path}: {source}")]
    MalformedPushLock {
        path: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("GC fence held for {domain} by {holder} (sweep={sweep}, epoch={epoch})")]
    GcFenceHeld {
        domain: String,
        holder: String,
        sweep: bool,
        epoch: u64,
    },

    #[error("GC fence lost for {domain} by {holder}")]
    GcFenceLost { domain: String, holder: String },

    #[error("malformed GC fence at {path}: {reason}")]
    GcFenceMalformed { path: String, reason: String },

    #[error("read retention lease lost at {path}")]
    ReadRetentionLost { path: String },

    #[error("captured-read retention failed: {0}")]
    ReadRetentionFailed(#[source] std::sync::Arc<CoordinationError>),

    #[error("captured-read retention issuer failed: {0}")]
    ReadRetentionIssuer(#[source] Box<dyn std::error::Error + Send + Sync>),

    #[error("malformed read retention claim at {path}: {reason}")]
    ReadRetentionMalformed { path: String, reason: String },
}
