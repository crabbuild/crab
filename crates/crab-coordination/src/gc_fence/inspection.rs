//! Read-only classification of canonical GC and push-lock history.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::StreamExt;
use object_store::{ObjectMeta, ObjectStoreExt};

use super::*;
use crate::push_lock::{
    backend_clock_path, deserialize_payload, internal_lock_path, push_lock_path, serialize_payload,
};

const MAX_KEYS: usize = 100_000;
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const MAX_BODY_BYTES: u64 = 16 * 1024;
const MAX_TOTAL_BODY_BYTES: u64 = 16 * 1024 * 1024;

/// A recorded claimant that prevents treating coordination history as released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoordinationHolderKind {
    Writer,
    Sweep,
    PushLock,
}

/// Bounded observation of released history, recorded ownership or unknown state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainInspection {
    Stable {
        writer_epoch: Option<GcWriterEpoch>,
        recognized_keys: Vec<String>,
        renewal_keys: Option<[String; 2]>,
        capture_blake3: String,
    },
    Owned {
        kind: CoordinationHolderKind,
        appears_expired: bool,
    },
    Unsupported,
}

/// Inspect the complete canonical lock subtree without writing or repairing it.
///
/// `exclusive` accepts only this store/domain's actual unreleased sweep claim.
/// It verifies claim identity, not fresh backend expiry: an executing caller must
/// call `read_retention_time` before and after inspection and retain renewal,
/// cancellation and drain ownership through its mutation. This observation is
/// never a lease capability. Foreign holders block even when apparently expired.
/// A stable exclusive observation identifies only its own control and clock keys
/// as renewal-mutable; every other recognized coordination identity stays strict.
pub async fn inspect_domain(
    store: &Arc<dyn ObjectStore>,
    domain: &str,
    exclusive: Option<&GcFenceLease>,
) -> Result<DomainInspection> {
    let path = gc_fence_path(domain)?;
    let _guard = if let Some(lease) = exclusive {
        if !Arc::ptr_eq(store, &lease.inner.store)
            || lease.inner.domain != domain
            || lease.inner.path != path
            || lease.inner.released.load(Ordering::Acquire)
            || !matches!(lease.inner.claim, Claim::Sweep { .. })
        {
            return Ok(DomainInspection::Unsupported);
        }
        let guard = lease.inner.operation.lock().await;
        if lease.inner.released.load(Ordering::Acquire) {
            return Ok(DomainInspection::Unsupported);
        }
        Some(guard)
    } else {
        None
    };
    let Some(first) = capture(store, domain).await? else {
        return Ok(DomainInspection::Unsupported);
    };
    let Some((writer_epoch, owned)) = classify(&first, domain, &path, exclusive)? else {
        return Ok(DomainInspection::Unsupported);
    };
    let Some(second) = capture(store, domain).await? else {
        return Ok(DomainInspection::Unsupported);
    };
    if first.identities != second.identities {
        return Ok(DomainInspection::Unsupported);
    }
    if let Some((kind, appears_expired)) = owned {
        return Ok(DomainInspection::Owned {
            kind,
            appears_expired,
        });
    }
    let renewal_keys = if exclusive.is_some() {
        let clock = backend_clock_path(&Path::from(path.as_str()));
        let prefix = format!("{domain}/");
        let keys =
            [path.as_str(), clock.as_ref()].map(|key| key.strip_prefix(&prefix).map(str::to_owned));
        let [Some(control), Some(clock)] = keys else {
            return Ok(DomainInspection::Unsupported);
        };
        if !first.identities.contains_key(&control) || !first.identities.contains_key(&clock) {
            return Ok(DomainInspection::Unsupported);
        }
        Some([control, clock])
    } else {
        None
    };
    let mut hash = blake3::Hasher::new_derive_key("crab coordination read-only domain capture v1");
    for identity in first.identities.values() {
        serde_json::to_writer(&mut hash, identity).map_err(|source| {
            CoordinationError::Serialize {
                key: domain.to_owned(),
                context: "coordination inspection identity",
                source,
            }
        })?;
        hash.update(b"\n");
    }
    Ok(DomainInspection::Stable {
        writer_epoch,
        recognized_keys: first.identities.into_keys().collect(),
        renewal_keys,
        capture_blake3: hash.finalize().to_hex().to_string(),
    })
}

#[derive(Serialize, PartialEq, Eq)]
struct Identity {
    key: String,
    bytes: u64,
    etag: Option<String>,
    version: Option<String>,
    body_blake3: String,
}

struct MetadataBudget {
    remaining: usize,
}

impl MetadataBudget {
    fn admit(&mut self, domain: &str, key: &str, meta: &ObjectMeta) -> Result<bool> {
        match serde_json::to_writer(self, &(key, meta.size, &meta.e_tag, &meta.version)) {
            Ok(()) => Ok(true),
            Err(source) if source.io_error_kind() == Some(std::io::ErrorKind::InvalidData) => {
                Ok(false)
            }
            Err(source) => Err(CoordinationError::Serialize {
                key: domain.to_owned(),
                context: "coordination inspection metadata",
                source,
            }),
        }
    }
}

impl std::io::Write for MetadataBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.remaining = self.remaining.checked_sub(bytes.len()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "coordination metadata limit",
            )
        })?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Capture {
    identities: BTreeMap<String, Identity>,
    bodies: BTreeMap<String, Bytes>,
}

async fn capture(store: &Arc<dyn ObjectStore>, domain: &str) -> Result<Option<Capture>> {
    let prefix = push_locks_prefix(domain)?;
    let path = Path::from(prefix.as_str());
    let mut objects = BTreeMap::new();
    let mut budget = MetadataBudget {
        remaining: MAX_METADATA_BYTES,
    };
    let mut total_body_bytes = 0_u64;
    let mut listed = store.list(Some(&path));
    while let Some(meta) = listed.next().await {
        let meta = meta.map_err(|source| store_error(&prefix, source))?;
        let Some(key) = meta.location.as_ref().strip_prefix(&format!("{domain}/")) else {
            return Ok(None);
        };
        if !key.starts_with("locks/") || objects.len() >= MAX_KEYS || meta.size > MAX_BODY_BYTES {
            return Ok(None);
        }
        // Count encoded metadata without first allocating an attacker-sized
        // JSON buffer; the same aggregate budget covers the complete census.
        if !budget.admit(domain, key, &meta)? {
            return Ok(None);
        }
        let Some(body_bytes) = total_body_bytes.checked_add(meta.size) else {
            return Ok(None);
        };
        if body_bytes > MAX_TOTAL_BODY_BYTES {
            return Ok(None);
        }
        total_body_bytes = body_bytes;
        if objects.insert(key.to_owned(), meta).is_some() {
            return Ok(None);
        }
    }
    let control = gc_fence_path(domain)?;
    let relative_control = control
        .strip_prefix(&format!("{domain}/"))
        .ok_or_else(|| conflict(&control))?;
    if !objects.contains_key(relative_control) {
        // The fixed control key has independent read authority. An incomplete
        // LIST must never turn an initialized domain into an absent one.
        match store.get(&Path::from(control.as_str())).await {
            Ok(_) => return Ok(None),
            Err(object_store::Error::NotFound { .. }) => (),
            Err(source) => return Err(store_error(&control, source)),
        }
    }
    let mut capture = Capture {
        identities: BTreeMap::new(),
        bodies: BTreeMap::new(),
    };
    let mut actual_budget = MetadataBudget {
        remaining: MAX_METADATA_BYTES,
    };
    for (key, meta) in objects {
        let result = store
            .get(&meta.location)
            .await
            .map_err(|source| store_error(meta.location.as_ref(), source))?;
        if result.meta.location != meta.location
            || result.meta.size != meta.size
            || meta
                .e_tag
                .as_ref()
                .is_some_and(|listed| result.meta.e_tag.as_ref() != Some(listed))
            || meta
                .version
                .as_ref()
                .is_some_and(|listed| result.meta.version.as_ref() != Some(listed))
            || !usable_identity(&result.meta)
            || result.range != (0..meta.size)
        {
            return Ok(None);
        }
        // S3 LIST omits versions that GET can provide. Preserve that actual
        // identity and bound its extra opaque metadata before cloning or hashing.
        if !actual_budget.admit(domain, &key, &result.meta)? {
            return Ok(None);
        }
        let actual_etag = result.meta.e_tag.clone();
        let actual_version = result.meta.version.clone();
        // GetResult::bytes allocates from the reported range. Bound both that
        // metadata and every stream chunk before copying any provider payload.
        let mut body = Vec::new();
        let mut stream = result.into_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|source| store_error(meta.location.as_ref(), source))?;
            if (body.len() as u64).saturating_add(chunk.len() as u64) > meta.size {
                return Ok(None);
            }
            body.extend_from_slice(&chunk);
        }
        if body.len() as u64 != meta.size {
            return Ok(None);
        }
        capture.identities.insert(
            key.clone(),
            Identity {
                key: key.clone(),
                bytes: meta.size,
                etag: actual_etag,
                version: actual_version,
                body_blake3: blake3::hash(&body).to_hex().to_string(),
            },
        );
        capture.bodies.insert(key, Bytes::from(body));
    }
    Ok(Some(capture))
}

fn usable_identity(meta: &ObjectMeta) -> bool {
    meta.e_tag
        .as_deref()
        .is_some_and(|value| !value.is_empty() && !value.starts_with("W/"))
        || meta
            .version
            .as_deref()
            .is_some_and(|value| !value.is_empty() && value != "null")
}

type Classification = (
    Option<GcWriterEpoch>,
    Option<(CoordinationHolderKind, bool)>,
);

fn classify(
    capture: &Capture,
    domain: &str,
    path: &str,
    exclusive: Option<&GcFenceLease>,
) -> Result<Option<Classification>> {
    let relative = path
        .strip_prefix(&format!("{domain}/"))
        .ok_or_else(|| conflict(path))?;
    let mut recognized = BTreeSet::new();
    let mut owned = None;
    let writer_epoch = if let Some(body) = capture.bodies.get(relative) {
        let Ok(control) = decode::<Control>(path, body) else {
            return Ok(None);
        };
        if control.validate(path).is_err() || !control.ready {
            return Ok(None);
        }
        recognized.insert(relative.to_owned());
        if let Some(lease) = exclusive {
            let Claim::Sweep {
                epoch,
                direct_epoch,
                acquisition,
                ..
            } = &lease.inner.claim
            else {
                return Ok(None);
            };
            if control.incarnation != lease.inner.incarnation
                || control.epoch != *epoch
                || control.direct_epoch != *direct_epoch
                || control.acquisition.as_ref() != Some(acquisition)
                || control
                    .sweep
                    .as_ref()
                    .is_none_or(|holder| holder.holder != lease.inner.holder)
            {
                return Ok(None);
            }
        } else if let Some(holder) = &control.sweep {
            owned = Some((CoordinationHolderKind::Sweep, appears_expired(holder)));
        }
        let mut history = control.writer_epoch;
        let mut holders = BTreeSet::new();
        for key in control.ledgers(path) {
            let Some(relative_slot) = key.strip_prefix(&format!("{domain}/")) else {
                return Ok(None);
            };
            let Some(body) = capture.bodies.get(relative_slot) else {
                return Ok(None);
            };
            let Ok(ledger) = WriterLedger::decode(&key, body, &control) else {
                return Ok(None);
            };
            for slot in ledger.slots {
                let Some(next) = history.checked_add(slot.epoch) else {
                    return Ok(None);
                };
                history = next;
                if let Some(holder) = &slot.writer {
                    if !holders.insert(holder.holder.clone()) {
                        return Ok(None);
                    }
                    owned = Some((CoordinationHolderKind::Writer, appears_expired(holder)));
                }
            }
            recognized.insert(relative_slot.to_owned());
        }
        if exclusive.is_some_and(|lease| {
            !matches!(lease.inner.claim, Claim::Sweep { writer_epoch, .. } if writer_epoch == history)
        }) {
            return Ok(None);
        }
        Some(GcWriterEpoch {
            incarnation: control.incarnation,
            epoch: history,
            direct_epoch: control.direct_epoch,
        })
    } else {
        if exclusive.is_some() {
            return Ok(None);
        }
        None
    };
    for (key, body) in &capture.bodies {
        if recognized.contains(key) {
            continue;
        }
        if let Some(anchor) = key.strip_suffix("/clock") {
            let canonical = anchor == "locks"
                || recognized.contains(anchor)
                || canonical_push_lock(domain, anchor);
            if !canonical || !body.is_empty() {
                return Ok(None);
            }
        } else if canonical_push_lock(domain, key) {
            let Ok(payload) = deserialize_payload(key, body) else {
                return Ok(None);
            };
            // Reuse the owner's codec but refuse unknown/defaulted fields: the
            // inspector must not erase a newer authority field as an old release.
            let exact_shape = serialize_payload(key, &payload)
                .ok()
                .and_then(|known| serde_json::from_slice::<serde_json::Value>(&known).ok())
                == serde_json::from_slice::<serde_json::Value>(body).ok();
            if !exact_shape
                || payload.holder.is_empty()
                || (payload.is_released() && payload.lease_secs != 0)
            {
                return Ok(None);
            }
            if !payload.is_released() {
                owned = Some((
                    CoordinationHolderKind::PushLock,
                    payload.is_expired_at(crate::push_lock::unix_now()),
                ));
            }
        } else {
            return Ok(None);
        }
    }
    Ok(Some((writer_epoch, owned)))
}

fn appears_expired(holder: &Holder) -> bool {
    i64::try_from(crate::push_lock::unix_now()).is_ok_and(|now| holder.expires_at_backend <= now)
}

fn canonical_push_lock(domain: &str, relative: &str) -> bool {
    let Some(target) = relative
        .strip_prefix("locks/")
        .and_then(|key| key.strip_suffix("/lock"))
    else {
        return false;
    };
    let canonical = if let Some(resource) = target.strip_prefix("internal/") {
        internal_lock_path(domain, resource)
    } else {
        push_lock_path(domain, target)
    };
    canonical.is_ok_and(|key| key == format!("{domain}/{relative}"))
}

#[cfg(test)]
#[path = "inspection_tests.rs"]
mod tests;
