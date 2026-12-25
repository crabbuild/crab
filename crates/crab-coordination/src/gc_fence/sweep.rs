use super::*;

/// Longest wait for publications to retire their pins once the gate is closed.
const PIN_DRAIN: Duration = Duration::from_secs(30);

pub(super) async fn open_for_writer(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    domain: &str,
) -> Result<Control> {
    for attempt in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
        let (mut control, version) = ready_control(store, path).await?;
        if control.epoch == u64::MAX || control.slot_limit() < 2 {
            return Err(malformed(path, "fence history exhausted"));
        }
        let Some(sweep) = &control.sweep else {
            return Ok(control);
        };
        let handoff = handoff::is_gate(&sweep.holder);
        if handoff && attempt < 6 {
            // A normal switch should finish in a few reads. Avoid a clock
            // PUT and HEAD per waiter on every poll while the gate is live.
            tokio::time::sleep(Duration::from_millis(50 << attempt)).await;
            continue;
        }
        let now = backend_unix_time(store, &Path::from(path)).await?;
        if handoff {
            if sweep.expires_at_backend > now {
                return Err(held(domain, sweep, true, control.epoch));
            }
        } else {
            if sweep.blocks(now) {
                return Err(held(domain, sweep, true, control.epoch));
            }
            // Only destructive sweeps require quarantine and invalidate reads.
            control.epoch = next_epoch(path, control.epoch)?;
        }
        control.sweep = None;
        control.acquisition = None;
        match update(store, &Path::from(path), encode(path, &control)?, version).await {
            Ok(_) => {}
            Err(error) if conditional_conflict(&error) => {}
            Err(source) => return Err(store_error(path, source)),
        }
    }
    Err(conflict(path))
}

pub(super) async fn acquire(
    store: &Arc<dyn ObjectStore>,
    domain: &str,
    ttl: Duration,
    holder: String,
    recover: bool,
) -> Result<GcFenceLease> {
    let path = gc_fence_path(domain)?;
    // A journal holder survives recovery. Each acquisition still needs a
    // distinct identity so two resumptions cannot adopt each other's claim.
    let acquisition = uuid::Uuid::now_v7().to_string();
    let mut pending = None;
    for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
        let (mut control, version) = ready_control(store, &path).await?;
        let now = backend_unix_time(store, &Path::from(path.as_str())).await?;
        let retrying = pending.as_ref().is_some_and(|(incarnation, epoch)| {
            incarnation == &control.incarnation && *epoch == control.epoch
        }) && control.acquisition.as_ref() == Some(&acquisition)
            && control
                .sweep
                .as_ref()
                .is_some_and(|sweep| sweep.holder == holder && sweep.expires_at_backend > now);
        if let Some(sweep) = &control.sweep {
            let own_expired = recover && sweep.holder == holder && sweep.expires_at_backend <= now;
            let expired_gate = handoff::is_gate(&sweep.holder) && sweep.expires_at_backend <= now;
            if !retrying && !own_expired && !expired_gate && sweep.blocks(now) {
                return Err(held(domain, sweep, true, control.epoch));
            }
        }
        // Reserve release before closing the gate. An exhausted counter must
        // not strand an acquired holder or make its history wrap.
        if !retrying {
            if control.epoch > u64::MAX - 2 {
                return Err(malformed(&path, "sweep history exhausted"));
            }
            // A handoff cannot delete data. Preserve read barriers across it.
            // Retiring a previous destructive sweep still advances history.
            if !handoff::is_gate(&holder)
                || control
                    .sweep
                    .as_ref()
                    .is_some_and(|s| !handoff::is_gate(&s.holder))
            {
                control.epoch += 1;
            }
        }
        pending = Some((control.incarnation.clone(), control.epoch));
        control.sweep = Some(Holder::new(&holder, now, ttl)?);
        control.acquisition = Some(acquisition.clone());
        match update(
            store,
            &Path::from(path.as_str()),
            encode(&path, &control)?,
            version,
        )
        .await
        {
            Ok(_) => return finish(store, path, domain, holder, ttl, control).await,
            Err(error) if conditional_conflict(&error) => continue,
            Err(source) => return Err(store_error(&path, source)),
        }
    }
    Err(conflict(&path))
}

async fn finish(
    store: &Arc<dyn ObjectStore>,
    path: String,
    domain: &str,
    holder: String,
    ttl: Duration,
    control: Control,
) -> Result<GcFenceLease> {
    let acquisition = control
        .acquisition
        .clone()
        .ok_or_else(|| malformed(&path, "missing sweep acquisition identity"))?;
    let mut lease = GcFenceLease::new(
        store,
        path.clone(),
        domain,
        holder,
        ttl,
        control.incarnation.clone(),
        Claim::Sweep {
            epoch: control.epoch,
            writer_epoch: control.writer_epoch,
            direct_epoch: control.direct_epoch,
            acquisition: acquisition.clone(),
        },
    );
    // The owned lease releases control if the scan is cancelled or fails.
    // A sweep is never exposed before every slot is checked.
    let writer_epoch = match scan(&lease.inner, &control).await {
        Ok(epoch) => epoch,
        Err(error) => {
            let _ = lease.release().await;
            return Err(error);
        }
    };
    let Some(inner) = Arc::get_mut(&mut lease.inner) else {
        return Err(malformed(&path, "sweep escaped before slot validation"));
    };
    inner.claim = Claim::Sweep {
        epoch: control.epoch,
        writer_epoch,
        direct_epoch: control.direct_epoch,
        acquisition,
    };
    Ok(lease)
}

async fn scan(inner: &LeaseInner, control: &Control) -> Result<u64> {
    let now = backend_unix_time(&inner.store, &Path::from(inner.path.as_str())).await?;
    let mut holders = std::collections::HashSet::new();
    let mut ledgers = Vec::with_capacity(GC_FENCE_MAX_WRITERS / control.ledger_width());
    for key in control.ledgers(&inner.path) {
        let (ledger, version) = load_ledger(&inner.store, &key, control).await?;
        for slot in &ledger.slots {
            if let Some(writer) = &slot.writer {
                if !holders.insert(writer.holder.clone()) {
                    return Err(malformed(&key, "duplicate writer holder across slots"));
                }
                if writer.blocks(now) {
                    return Err(held(&inner.domain, writer, false, control.epoch));
                }
            }
        }
        ledgers.push((key, ledger, version));
    }
    // Validate the complete snapshot before cleanup can erase an expired
    // duplicate holder. Malformed ledgers must remain errors, not repairs.
    let mut history = control.writer_epoch;
    for (key, ledger, version) in ledgers {
        let epoch = retire_expired(inner, &key, control, (ledger, version), now).await?;
        history = history
            .checked_add(epoch)
            .ok_or_else(|| malformed(&key, "writer history sum exhausted"))?;
    }
    // Reuse the sweep's backend sample. Validate gate ownership after
    // listing and any abandoned pin cleanup, before exposing the sweep.
    // Nothing renews this claim yet, so leave most of its lifetime.
    let drain = PIN_DRAIN.min(inner.ttl / 3);
    super::publication_pin::drained(&inner.store, &inner.domain, control.epoch, now, drain).await?;
    // The gate now excludes grant installation. A writer that wins the
    // head CAS first is included in the next capture. Every later CAS loses.
    if !control.direct_refs.is_empty() {
        for name in &control.direct_refs {
            revoke(inner, name).await?;
        }
        let (mut closed, version) = inner.control().await?;
        if closed.acquisition != control.acquisition || closed.direct_refs != control.direct_refs {
            return Err(inner.lost());
        }
        closed.direct_refs.clear();
        update(
            &inner.store,
            &Path::from(inner.path.as_str()),
            encode(&inner.path, &closed)?,
            version,
        )
        .await
        .map_err(|source| store_error(&inner.path, source))?;
    }
    validate(inner).await?;
    Ok(history)
}

async fn revoke(inner: &LeaseInner, name: &str) -> Result<()> {
    use crab_metadata::capsule_protocol::{CapsuleRefHead, capsule_ref_name_key};
    let key = format!(
        "{}/v2/refs/heads/{}.json",
        inner.domain,
        capsule_ref_name_key(name)
    );
    let path = Path::from(key.as_str());
    for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
        let (bytes, version) = match get_with_version(&inner.store, &path).await {
            Ok(pair) => pair,
            Err(object_store::Error::NotFound { .. }) => return Ok(()),
            Err(source) => return Err(store_error(&key, source)),
        };
        let mut head = CapsuleRefHead::decode(&bytes)
            .map_err(|source| CoordinationError::RefGrant { source })?;
        if head.ref_name() != name {
            return Err(malformed(&key, "registered head name mismatch"));
        }
        if head.direct_grant().is_none() {
            return Ok(());
        }
        head.set_direct_grant(None);
        let body = head
            .encode()
            .map_err(|source| CoordinationError::RefGrant { source })?;
        match update(&inner.store, &path, body, version).await {
            Ok(_) => return Ok(()),
            Err(source) if conditional_conflict(&source) => continue,
            Err(source) => return Err(store_error(&key, source)),
        }
    }
    Err(conflict(&key))
}

async fn retire_expired(
    inner: &LeaseInner,
    key: &str,
    control: &Control,
    loaded: (WriterLedger, UpdateVersion),
    mut now: i64,
) -> Result<u64> {
    let (mut ledger, mut version) = loaded;
    for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
        let mut changed = false;
        let mut history = 0_u64;
        for slot in &mut ledger.slots {
            if let Some(writer) = &slot.writer {
                if writer.blocks(now) {
                    return Err(held(&inner.domain, writer, false, control.epoch));
                }
                slot.writer = None;
                slot.epoch = next_epoch(key, slot.epoch)?;
                changed = true;
            }
            history = history
                .checked_add(slot.epoch)
                .ok_or_else(|| malformed(key, "writer history sum exhausted"))?;
        }
        if !changed {
            return Ok(history);
        }
        // Revoke the expired version before granting destructive admission.
        // A suspended old renewal must not succeed after this sweep's scan.
        match update(&inner.store, &Path::from(key), ledger.encode(key)?, version).await {
            Ok(_) => return Ok(history),
            Err(error) if conditional_conflict(&error) => {
                now = backend_unix_time(&inner.store, &Path::from(inner.path.as_str())).await?;
                (ledger, version) = load_ledger(&inner.store, key, control).await?;
            }
            Err(source) => return Err(store_error(key, source)),
        }
    }
    Err(conflict(key))
}

pub(super) async fn validate(inner: &LeaseInner) -> Result<i64> {
    let Claim::Sweep {
        epoch,
        ref acquisition,
        ..
    } = inner.claim
    else {
        return Err(inner.lost());
    };
    let (control, _) = inner.control().await?;
    let now = backend_unix_time(&inner.store, &Path::from(inner.path.as_str())).await?;
    if control.epoch != epoch
        || control.acquisition.as_ref() != Some(acquisition)
        || !control
            .sweep
            .as_ref()
            .is_some_and(|sweep| sweep.holder == inner.holder && sweep.expires_at_backend > now)
    {
        return Err(inner.lost());
    }
    Ok(now)
}

pub(super) async fn mutate(
    inner: &LeaseInner,
    renew: bool,
    publication: Option<&PublicationRoot>,
) -> Result<()> {
    let Claim::Sweep {
        epoch,
        ref acquisition,
        ..
    } = inner.claim
    else {
        return Err(inner.lost());
    };
    for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
        let now = backend_unix_time(&inner.store, &Path::from(inner.path.as_str())).await?;
        let (mut control, version) = inner.control().await?;
        let Some(sweep) = &control.sweep else {
            return if renew || publication.is_some() {
                Err(inner.lost())
            } else {
                Ok(())
            };
        };
        if control.epoch != epoch || control.acquisition.as_ref() != Some(acquisition) {
            return Err(inner.lost());
        }
        if sweep.holder != inner.holder {
            return if renew || publication.is_some() {
                Err(inner.lost())
            } else {
                Ok(())
            };
        }
        if sweep.expires_at_backend <= now {
            return Err(inner.lost());
        }
        if renew {
            control.sweep = Some(Holder::new(&inner.holder, now, inner.ttl)?);
        } else {
            control.sweep = None;
            control.acquisition = None;
            if let Some(root) = publication {
                control.publication = Some(root.clone());
            }
            if !handoff::is_gate(&inner.holder) {
                control.epoch = next_epoch(&inner.path, control.epoch)?;
            }
        }
        let expiry = control.sweep.as_ref().map(|sweep| sweep.expires_at_backend);
        match update(
            &inner.store,
            &Path::from(inner.path.as_str()),
            encode(&inner.path, &control)?,
            version,
        )
        .await
        {
            Ok(_) => {
                if let Some(expiry) = expiry {
                    inner.validate_expiry(expiry).await?;
                }
                return Ok(());
            }
            Err(error) if conditional_conflict(&error) => continue,
            Err(source) => return Err(store_error(&inner.path, source)),
        }
    }
    Err(conflict(&inner.path))
}
