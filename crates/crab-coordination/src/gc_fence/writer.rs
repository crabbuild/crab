use futures_util::future::{join_all, try_join_all};

use super::*;

/// A written slot whose gate and lifetime are not yet confirmed.
struct Claimed {
    lease: GcFenceLease,
    ledger_key: String,
    gate_epoch: u64,
    expires_at_backend: i64,
}

/// Admit one writer per domain, or none.
///
/// The domains share two backend clock samples: one stamps every first slot
/// attempt, and one taken after every gate recheck proves each claim is live.
pub(super) async fn acquire<const N: usize>(
    store: &Arc<dyn ObjectStore>,
    holders: [(&str, String); N],
    ttl: Duration,
    publisher: Option<&str>,
) -> Result<[GcFenceLease; N]> {
    let opened = try_join_all(holders.into_iter().map(|(domain, holder)| async move {
        let path = gc_fence_path(domain)?;
        let control = sweep::open_for_writer(store, &path, domain).await?;
        Ok::<_, CoordinationError>((domain, path, control, holder))
    }))
    .await?;
    let Some(anchor) = opened
        .first()
        .map(|(_, path, control, holder)| control.ledger_path(path, first_slot(holder)))
    else {
        return admitted(Vec::new());
    };
    let now = backend_unix_time(store, &Path::from(anchor.as_str())).await?;
    let results = join_all(opened.into_iter().map(|(domain, path, control, holder)| {
        claim(store, domain, path, control, ttl, holder, now)
    }))
    .await;
    let mut claims = Vec::with_capacity(N);
    let mut failure = None;
    for result in results {
        match result {
            Ok(claimed) => claims.push(claimed),
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    if failure.is_none() {
        failure = confirm(store, &claims, publisher).await.err();
    }
    if let Some(error) = failure {
        join_all(claims.iter().map(|claimed| claimed.lease.release())).await;
        return Err(error);
    }
    admitted(claims.into_iter().map(|claimed| claimed.lease).collect())
}

fn admitted<const N: usize>(leases: Vec<GcFenceLease>) -> Result<[GcFenceLease; N]> {
    leases
        .try_into()
        .map_err(|_| CoordinationError::Configuration {
            key: "gc-fence".to_owned(),
            origin: "writer admission returned an unexpected claim count".to_owned(),
        })
}

/// Recheck every gate, then prove every claim outlived its own admission.
async fn confirm(
    store: &Arc<dyn ObjectStore>,
    claims: &[Claimed],
    publisher: Option<&str>,
) -> Result<()> {
    // A stale contender may fill a slot after GC closed its gate and scanned
    // that slot. It must never start uploads.
    for (claimed, checked) in claims
        .iter()
        .zip(join_all(claims.iter().map(|claimed| claimed.lease.inner.control())).await)
    {
        let (fresh, _) = checked?;
        // A handoff can finish between opening a gate and claiming a slot.
        // Only the post-claim control is authoritative for publication.
        if let Some(global) = publisher
            && claims
                .last()
                .is_some_and(|repo| repo.lease.domain() == claimed.lease.domain())
            && let Some(root) = &fresh.publication
        {
            root.require(global)?;
        }
        if fresh.epoch != claimed.gate_epoch || fresh.sweep.is_some() {
            return Err(conflict(&claimed.lease.inner.path));
        }
    }
    let Some(anchor) = claims.first().map(|claimed| claimed.ledger_key.as_str()) else {
        return Ok(());
    };
    // A successful conditional request may have been suspended beyond its
    // lease. One provider sample after every recheck covers every domain.
    let now = backend_unix_time(store, &Path::from(anchor)).await?;
    match claims
        .iter()
        .find(|claimed| claimed.expires_at_backend <= now)
    {
        Some(expired) => Err(expired.lease.inner.lost()),
        None => Ok(()),
    }
}

pub(super) fn first_slot(holder: &str) -> usize {
    // The holder's random suffix distributes private slots. Colliding owners
    // probe the remaining slots, preserving all 64 concurrent admissions.
    usize::from(blake3::hash(holder.as_bytes()).as_bytes()[0]) % GC_FENCE_MAX_WRITERS
}

async fn claim(
    store: &Arc<dyn ObjectStore>,
    domain: &str,
    path: String,
    control: Control,
    ttl: Duration,
    holder: String,
    sampled: i64,
) -> Result<Claimed> {
    let start = first_slot(&holder);
    let mut sampled = Some(sampled);
    let mut conflicts = 0;
    let width = control.ledger_width();
    let group_count = GC_FENCE_MAX_WRITERS / width;
    for step in 0..GC_FENCE_MAX_WRITERS {
        // Probe distinct ledgers before revisiting an object that may be contended.
        let index =
            (start + step % group_count * width + step / group_count) % GC_FENCE_MAX_WRITERS;
        let key = control.ledger_path(&path, index);
        let offset = index % width;
        loop {
            // The shared sample stamps only the first attempt. A retry or a
            // later candidate samples again, so no decision uses a stale time.
            let now = match sampled.take() {
                Some(now) => now,
                None => backend_unix_time(store, &Path::from(key.as_str())).await?,
            };
            let (mut ledger, version) = load_ledger(store, &key, &control).await?;
            let slot = &mut ledger.slots[offset];
            let retrying = slot
                .writer
                .as_ref()
                .is_some_and(|writer| writer.holder == holder);
            if let Some(writer) = &slot.writer {
                if retrying && writer.expires_at_backend <= now {
                    return Err(CoordinationError::GcFenceLost {
                        domain: domain.to_owned(),
                        holder,
                    });
                }
                if !retrying && writer.blocks(now) {
                    break;
                }
            }
            if !retrying {
                let increment = if slot.writer.is_some() { 2 } else { 1 };
                slot.epoch = slot
                    .epoch
                    .checked_add(increment)
                    .filter(|epoch| *epoch < control.slot_limit())
                    .ok_or_else(|| {
                        malformed(
                            &key,
                            "writer history exhausted; release increment is reserved",
                        )
                    })?;
            }
            let writer = Holder::new(&holder, now, ttl)?;
            let expires_at_backend = writer.expires_at_backend;
            slot.writer = Some(writer);
            let admitted = slot.clone();
            match update(
                store,
                &Path::from(key.as_str()),
                ledger.encode(&key)?,
                version,
            )
            .await
            {
                Ok(version) => {
                    let gate_epoch = control.epoch;
                    let incarnation = control.incarnation.clone();
                    return Ok(Claimed {
                        ledger_key: key.clone(),
                        lease: GcFenceLease::new(
                            store,
                            path,
                            domain,
                            holder,
                            ttl,
                            incarnation,
                            Claim::Writer {
                                path: key,
                                offset,
                                admitted,
                                version,
                                ledger,
                            },
                        ),
                        gate_epoch,
                        expires_at_backend,
                    });
                }
                Err(error) if conditional_conflict(&error) => {
                    conflicts += 1;
                    if conflicts >= GC_FENCE_MAX_CAS_ATTEMPTS {
                        return Err(conflict(&key));
                    }
                    // Keep this candidate until its outcome is known. A PUT
                    // can commit before a lost response is retried by the SDK.
                }
                Err(source) => return Err(store_error(&key, source)),
            }
        }
    }
    Err(CoordinationError::GcFenceHeld {
        domain: domain.to_owned(),
        holder: "writer-capacity".to_owned(),
        sweep: false,
        epoch: control.epoch,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mutation {
    Renew,
    Release,
    ReleaseCommitted,
}

pub(super) async fn mutate(inner: &LeaseInner, mutation: Mutation) -> Result<()> {
    let Claim::Writer {
        path,
        offset,
        admitted,
        version,
        ledger,
    } = &inner.claim
    else {
        return Err(inner.lost());
    };
    if mutation == Mutation::ReleaseCommitted {
        // An unchanged ledger still holds exactly this admission, so a rooted
        // writer can clear it without reading. Any change fails the condition.
        let mut released = ledger.clone();
        let slot = &mut released.slots[*offset];
        slot.writer = None;
        slot.epoch = next_epoch(path, admitted.epoch)?;
        match update(
            &inner.store,
            &Path::from(path.as_str()),
            released.encode(path)?,
            version.clone(),
        )
        .await
        {
            Ok(_) => {
                let (control, _) = inner.control().await?;
                if control.schema_version != admitted.schema_version {
                    return Err(inner.lost());
                }
                return Ok(());
            }
            Err(error) if conditional_conflict(&error) => {}
            Err(source) => return Err(store_error(path, source)),
        }
    }
    let (control, _) = inner.control().await?;
    if control.schema_version != admitted.schema_version {
        return Err(inner.lost());
    }
    for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
        let now = if mutation == Mutation::ReleaseCommitted {
            None
        } else {
            Some(backend_unix_time(&inner.store, &Path::from(path.as_str())).await?)
        };
        let (mut ledger, version) = load_ledger(&inner.store, path, &control).await?;
        let slot = &mut ledger.slots[*offset];
        let owned = slot
            .writer
            .as_ref()
            .is_some_and(|writer| writer.holder == inner.holder);
        if !owned {
            return if mutation == Mutation::Renew {
                Err(inner.lost())
            } else {
                Ok(())
            };
        }
        if slot.epoch != admitted.epoch
            || now.is_some_and(|now| {
                slot.writer
                    .as_ref()
                    .is_some_and(|writer| writer.expires_at_backend <= now)
            })
        {
            return Err(inner.lost());
        }
        match mutation {
            Mutation::Renew => {
                slot.writer = Some(Holder::new(
                    &inner.holder,
                    now.ok_or_else(|| inner.lost())?,
                    inner.ttl,
                )?)
            }
            Mutation::Release | Mutation::ReleaseCommitted => {
                slot.writer = None;
                slot.epoch = next_epoch(path, slot.epoch)?;
            }
        }
        let expiry = slot.writer.as_ref().map(|writer| writer.expires_at_backend);
        match update(
            &inner.store,
            &Path::from(path.as_str()),
            ledger.encode(path)?,
            version,
        )
        .await
        {
            Ok(_) => {
                inner.control().await?;
                if let Some(expiry) = expiry {
                    inner.validate_expiry(expiry).await?;
                }
                return Ok(());
            }
            Err(error) if conditional_conflict(&error) => continue,
            Err(source) => return Err(store_error(path, source)),
        }
    }
    Err(conflict(path))
}
