//! Local, disposable parsed dependencies. Source bytes and inherited manifest
//! fields determine the key. Every publication still verifies live objects.

use rusqlite::Connection;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

pub(super) fn key(bytes: &[u8], context: impl Serialize) -> serde_json::Result<[u8; 32]> {
    let mut digest = blake3::Hasher::new_derive_key("crab/iceberg/manifest-index/v7");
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

    pub(super) fn version_hit(&self, bytes: u64) {
        self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.avoided
            .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(feature = "iceberg-query")]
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

pub(super) fn save(db: &mut Connection, key: &[u8; 32], value: &impl Serialize) {
    let Ok(bytes) = serde_json::to_vec(value) else {
        return;
    };
    if bytes.len() > 4 * 1024 * 1024 {
        return;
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
    }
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
