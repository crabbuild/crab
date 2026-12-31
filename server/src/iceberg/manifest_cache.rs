//! Local, disposable parsed dependencies. Source bytes and inherited manifest
//! fields determine the key. Every publication still verifies live objects.

use super::CatalogError;
use crab_storage::{StorageError, Store};
use rusqlite::Connection;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

// A suspended S3 bucket can overwrite the object with version "null".
pub(super) fn immutable(version: &str) -> bool {
    !version.trim().is_empty() && !version.trim().eq_ignore_ascii_case("null")
}

pub(super) fn key(bytes: &[u8], context: impl Serialize) -> serde_json::Result<[u8; 32]> {
    let mut digest = blake3::Hasher::new_derive_key("crab/iceberg/manifest-index/v8");
    digest.update(blake3::hash(bytes).as_bytes());
    digest.update(&serde_json::to_vec(&context)?);
    Ok(*digest.finalize().as_bytes())
}

// Concurrent projections share one connection. Only blocking workers
// touch the mutex, and no lock or transaction spans a storage request.
#[derive(Clone, Default)]
pub(super) struct Index {
    connection: Option<Arc<Mutex<Connection>>>,
    hits: Arc<std::sync::atomic::AtomicU64>,
    avoided: Arc<std::sync::atomic::AtomicU64>,
}

#[derive(Serialize, Deserialize)]
struct Versioned<T> {
    version: String,
    size: u64,
    value: T,
}

impl Index {
    pub(super) async fn open(path: Option<&Path>) -> Self {
        let Some(path) = path.map(Path::to_owned) else {
            return Self::default();
        };
        Self {
            connection: tokio::task::spawn_blocking(move || open(&path))
                .await
                .ok()
                .flatten()
                .map(|db| Arc::new(Mutex::new(db))),
            ..Self::default()
        }
    }

    // A hit still pays for a current HEAD. A suspended bucket, a moved
    // target or an unversioned store requires fetching and hashing the bytes.
    pub(super) async fn load<T: Serialize + DeserializeOwned + Send + 'static>(
        &self,
        store: &Store,
        path: &object_store::path::Path,
        limit: u64,
        context: impl Serialize + Send + 'static,
        failure: impl Fn(StorageError) -> CatalogError,
        parse: impl FnOnce(&[u8]) -> Result<T, CatalogError> + Send + 'static,
    ) -> Result<(T, u64, bool, Option<String>), CatalogError> {
        let source = store
            .read_prefix_target_identity(path)
            .filter(|_| self.enabled())
            .and_then(|target| key(path.as_ref().as_bytes(), (target, &context)).ok());
        if let Some(id) = source
            && let Ok(Some(hit)) = self.run(move |db| lookup::<Versioned<T>>(db?, &id)).await
        {
            let current = store.head(path).await.map_err(&failure)?;
            if current.version.as_ref() == Some(&hit.version)
                && current.size == hit.size
                && hit.size <= limit
            {
                return Ok((hit.value, hit.size, true, Some(hit.version)));
            }
        }
        let (bytes, identity) = store
            .get_with_etag_bounded(path, limit)
            .await
            .map_err(failure)?;
        let size = bytes.len() as u64;
        let version = identity.version.filter(|v| immutable(v));
        let observed = version.clone();
        let value = self
            .run(move |db| {
                let Some(db) = db else { return parse(&bytes) };
                if let Some((id, version)) = source.zip(version) {
                    let entry = Versioned {
                        version,
                        size,
                        value: parse(&bytes)?,
                    };
                    save(db, &id, &entry);
                    return Ok(entry.value);
                }
                let Ok(id) = key(&bytes, context) else {
                    return parse(&bytes);
                };
                if let Some(hit) = lookup(db, &id) {
                    return Ok(hit);
                }
                let value = parse(&bytes)?;
                save(db, &id, &value);
                Ok(value)
            })
            .await
            .map_err(|error| {
                tracing::error!(?error, "Iceberg metadata reader failed");
                CatalogError::Internal("Iceberg metadata reader failed".into())
            })??;
        Ok((value, size, false, observed))
    }

    pub(super) fn version_hit(&self, bytes: u64) {
        self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.avoided
            .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn reuse(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (self.hits.load(Relaxed), self.avoided.load(Relaxed))
    }

    pub(super) async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(Option<&mut Connection>) -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        let connection = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = connection.as_ref().and_then(|db| db.lock().ok());
            work(db.as_deref_mut())
        })
        .await
    }

    pub(super) fn enabled(&self) -> bool {
        self.connection.is_some()
    }
}

fn open(path: &Path) -> Option<Connection> {
    let db = Connection::open(path).ok()?;
    db.busy_timeout(std::time::Duration::ZERO).ok()?;
    // This index is reconstructible. Contention, corruption or disk pressure
    // must never make a table unreadable or block publication.
    db.execute_batch(
        "PRAGMA page_size=4096; PRAGMA max_page_count=16384;
        CREATE TABLE IF NOT EXISTS manifests (
            id INTEGER PRIMARY KEY, source BLOB UNIQUE, digest BLOB, payload BLOB
        );",
    )
    .ok()?;
    Some(db)
}

pub(super) fn lookup<T: DeserializeOwned>(db: &Connection, key: &[u8; 32]) -> Option<T> {
    let (digest, bytes): (Vec<u8>, Vec<u8>) = db
        .query_row(
            "SELECT digest,payload FROM manifests WHERE source=?1 AND length(payload)<=4194304",
            [key.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()?;
    if digest != blake3::keyed_hash(key, &bytes).as_bytes() {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn save(db: &mut Connection, key: &[u8; 32], value: &impl Serialize) -> bool {
    let Ok(bytes) = serde_json::to_vec(value) else {
        return false;
    };
    if bytes.len() > 4 * 1024 * 1024 {
        return false;
    }
    let digest = blake3::keyed_hash(key, &bytes);
    if db
        .execute(
            "INSERT OR REPLACE INTO manifests(source,digest,payload) VALUES(?1,?2,?3)",
            rusqlite::params![key.as_slice(), digest.as_bytes().as_slice(), bytes],
        )
        .is_err()
    {
        let _ = db.execute(
            "DELETE FROM manifests WHERE id IN (SELECT id FROM manifests ORDER BY id LIMIT 128)",
            [],
        );
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopened_index_rejects_stale_context_and_corrupt_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index");
        let mut db = open(&file).unwrap();
        let source = key(b"manifest", 1).unwrap();
        save(&mut db, &source, &42);
        drop(db);
        let db = open(&file).unwrap();
        assert_eq!(lookup::<u64>(&db, &source), Some(42));
        for stale in [key(b"manifest", 2).unwrap(), key(b"changed", 1).unwrap()] {
            assert!(lookup::<u64>(&db, &stale).is_none());
        }
        db.execute("UPDATE manifests SET payload=?1", [b"43".as_slice()])
            .unwrap();
        assert!(lookup::<u64>(&db, &source).is_none());
    }
}
