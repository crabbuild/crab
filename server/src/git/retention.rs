//! Transfer one private claim to a worker. Only the issuing Cell owner can serve the result.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crab_coordination::{
    read_retention::ReadRetentionLease,
    read_retention_runtime::{ReadRetentionSession, RetainedRead},
};
use crab_metadata::capsule_protocol::MAX_CATALOG_BYTES;
use crab_read::{capsule_protocol::CapsuleRepositoryView, upload_pack_repository_options};
use crab_remote_git::GeneratedPack;
use crab_storage::{Store, StoreLayout};
use tokio_util::sync::CancellationToken;

use super::{
    ACTIONS_EVENTS, GitError,
    assembly::{Access, Prepared},
    dispatch::Outcome,
    snapshot::{Claim, Frame, Header, MAX_HEADS, Snapshot, Sources},
};
use crate::{
    api::artifact_content::Capture, cells::application::OwnerProof, metrics::AssemblyEvent,
    repository::Repository, server::Server,
};

// Limit the admission listing and keep the immutable run inventory to one
// descriptor page. Larger captures stay on the ordinary owner path.
const MAX_RUNS: usize = 64;
pub(super) const WORK_LIMIT: Duration = Duration::from_secs(120);

async fn current_owner(
    server: &Server,
    entry: &Repository,
    access: Access,
) -> Result<OwnerProof, GitError> {
    let Access::Owner { repository, epoch } = access else {
        return Err(GitError::Busy);
    };
    if repository != entry.id {
        return Err(GitError::Busy);
    }
    // Do not use the routing cache or the short discovery lease across a build.
    let client = server.cells().ok_or(GitError::Busy)?;
    let proof = client
        .repository_owner(repository)
        .await
        .map_err(crate::Error::from)?;
    let current = server
        .repositories
        .by_id(repository)
        .ok_or(GitError::Busy)?;
    if proof.epoch != epoch
        || current.identity != entry.identity
        || current.ownership_epoch != entry.ownership_epoch
    {
        return Err(GitError::Busy);
    }
    Ok(proof)
}

pub(super) async fn verify_owner(
    server: &Server,
    entry: &Repository,
    access: Access,
) -> Result<OwnerProof, GitError> {
    let proof = current_owner(server, entry, access).await?;
    if !server.owns_repository(&proof) {
        return Err(GitError::Busy);
    }
    Ok(proof)
}

async fn checkpoint(
    server: &Server,
    layout: &StoreLayout<Store>,
    view: &CapsuleRepositoryView,
) -> Result<Option<Claim>, GitError> {
    if view.git_capture_digest().is_none() {
        return Ok(None);
    }
    // The client may have listed the tip before a completed sweep. Check
    // freshness inside the two barriers, then register the original view.
    let started = Instant::now();
    let capture = Capture::observe(server, layout).await?;
    let observed = Instant::now();
    if !view.git_capture_is_current(layout, MAX_HEADS).await? {
        return Ok(None);
    }
    let lookup = view.pointer_catalog_lookup(layout, MAX_CATALOG_BYTES)?;
    let checked = Instant::now();
    let (owner, lease) = capture.checkpoint(layout, view, &lookup).await?;
    tracing::debug!(target: "crab_server::git::assembly",
        barriers_us = (observed - started).as_micros() as u64,
        freshness_us = (checked - observed).as_micros() as u64,
        checkpoint_us = checked.elapsed().as_micros() as u64, "Git snapshot checkpoint");
    // No issuer-side renewal task. The one-use revision remains active even
    // if the issuer exits between dispatch and the worker's conditional write.
    Ok(Some(Claim {
        owner,
        revision: lease.revision()?,
    }))
}

async fn adopt(
    session: &ReadRetentionSession,
    layout: &StoreLayout<Store>,
    claim: &Claim,
) -> Result<RetainedRead, GitError> {
    let admission = session.capture()?;
    let lease = ReadRetentionLease::renew_acknowledged(
        Arc::clone(layout.store().inner()),
        layout.read_retention_claim_path(&claim.owner),
        layout.repo_prefix(),
        &claim.revision,
    )
    .await?;
    Ok(admission.retain(lease)?)
}

async fn run_pinned<T>(
    retained: &RetainedRead,
    cancel: &CancellationToken,
    work: impl AsyncFnOnce(CancellationToken) -> Result<T, GitError>,
) -> Result<T, GitError> {
    let pin = retained.pin()?;
    let result = run_until_stopped(cancel, pin.cancellation(), work).await?;
    pin.ensure_valid()?;
    Ok(result)
}

// Both the owner's complete attempt and each pinned build drain on expiry.
// A local retry cannot extend the original window.
async fn run_until_stopped<T>(
    cancel: &CancellationToken,
    shutdown: &CancellationToken,
    work: impl AsyncFnOnce(CancellationToken) -> Result<T, GitError>,
) -> Result<T, GitError> {
    if cancel.is_cancelled() || shutdown.is_cancelled() {
        return Err(GitError::Cancelled);
    }
    let deadline = tokio::time::Instant::now() + WORK_LIMIT;
    let stop = cancel.child_token();
    let _stop_on_drop = stop.clone().drop_guard();
    let operation = work(stop.clone());
    tokio::pin!(operation);
    let output = tokio::select! {
        biased;
        () = shutdown.cancelled() => None,
        () = cancel.cancelled() => None,
        () = tokio::time::sleep_until(deadline) => None,
        result = &mut operation => Some(result),
    };
    let Some(result) = output else {
        // A stop request cannot release the claim while outstanding reads drain.
        stop.cancel();
        let _ = operation.await;
        return Err(GitError::Cancelled);
    };
    if cancel.is_cancelled() || shutdown.is_cancelled() || tokio::time::Instant::now() >= deadline {
        return Err(GitError::Cancelled);
    }
    result
}

async fn issue(
    server: &Server,
    entry: &Repository,
    access: Access,
    view: &CapsuleRepositoryView,
    job: Prepared,
    prior: Option<Claim>,
) -> Result<Option<Frame>, GitError> {
    if view.capsule_run_pointers().len() > MAX_RUNS {
        return Ok(None);
    }
    let placement = entry.identity.placement_generation();
    let (binding, selection) = job
        .into_wire(access, placement, view.git_capture_digest())
        .ok_or(GitError::Busy)?;
    let started = Instant::now();
    let issuer = verify_owner(server, entry, access).await?;
    let proved = Instant::now();
    let selected = view.clone();
    let sources =
        tokio::task::spawn_blocking(move || Sources::encode(&selected, &selection)).await??;
    let Some(sources) = sources else {
        return Ok(None);
    };
    let encoded = Instant::now();
    let (claim, reuse) = if let Some(prior) = prior {
        // A hint cannot establish freshness. Preserve both GC barriers and the
        // original settled view check. Only a worker still holding the exact
        // private claim can accept this nonce, before it reads any sources.
        let capture = Capture::observe(server, &entry.layout).await?;
        if !view
            .git_capture_is_current(&entry.layout, MAX_HEADS)
            .await?
        {
            return Ok(None);
        }
        capture.validate().await?;
        (prior, Some(uuid::Uuid::now_v7()))
    } else {
        let Some(claim) = checkpoint(server, &entry.layout, view).await? else {
            return Ok(None);
        };
        (claim, None)
    };
    tracing::debug!(target: "crab_server::git::assembly",
        owner_proof_us = (proved - started).as_micros() as u64,
        encode_us = (encoded - proved).as_micros() as u64,
        retention_us = encoded.elapsed().as_micros() as u64, "Git snapshot retained");
    Ok(Some(sources.seal(
        binding,
        issuer,
        entry.ownership_epoch,
        claim,
        reuse,
    )?))
}

pub(super) async fn verify_issuer(
    server: &Server,
    entry: &Repository,
    header: &Header,
) -> Result<(), GitError> {
    let binding = header.binding;
    let access = Access::Owner {
        repository: binding.repository,
        epoch: binding.epoch,
    };
    // A peer need not own this Cell. It must see the same issuing node,
    // including its incarnation, through an authoritative Cell lookup.
    if binding.placement != entry.identity.placement_generation()
        || header.catalog_epoch != entry.ownership_epoch
        || current_owner(server, entry, access).await? != header.issuer
    {
        return Err(GitError::Busy);
    }
    Ok(())
}

async fn generate(
    server: &Server,
    entry: &Repository,
    snapshot: &Snapshot,
    stop: &CancellationToken,
) -> Result<GeneratedPack, GitError> {
    let started = Instant::now();
    let view = snapshot.reopen(entry).await?;
    let selection = &snapshot.selection;
    let options = upload_pack_repository_options()?.without_ref_namespace(ACTIONS_EVENTS);
    let reader = Repository::repository_for_view(
        &view,
        &entry.layout,
        &entry.identity,
        server,
        options,
        stop,
    )
    .await?;
    let opened = Instant::now();
    let pack = reader
        .generate_pack_with_bases(
            &selection.objects,
            &[],
            None,
            &selection.versions,
            None,
            stop,
        )
        .await?;
    tracing::debug!(target: "crab_server::git::assembly",
        reopen_us = (opened - started).as_micros() as u64,
        pack_us = opened.elapsed().as_micros() as u64, "Git worker generated pack");
    if pack.object_count() as usize != selection.objects.len() {
        return Err(GitError::Busy);
    }
    Ok(pack)
}

async fn worker(
    server: &Server,
    frame: Frame,
    cancel: &CancellationToken,
) -> Result<GeneratedPack, GitError> {
    let snapshot = tokio::task::spawn_blocking(move || frame.decode()).await??;
    build(server, snapshot, None, cancel).await
}

pub(super) async fn build(
    server: &Server,
    snapshot: Snapshot,
    prior: Option<RetainedRead>,
    cancel: &CancellationToken,
) -> Result<GeneratedPack, GitError> {
    let header = &snapshot.header;
    let entry = server
        .repositories
        .by_id(header.binding.repository)
        .ok_or(GitError::Busy)?;
    let started = Instant::now();
    verify_issuer(server, &entry, header).await?;
    let checked = Instant::now();
    if cancel.is_cancelled() {
        return Err(GitError::Cancelled);
    }
    let retained = match (prior, header.reuse) {
        (Some(retained), Some(_)) => retained,
        (None, None) => adopt(&server.content_retention, &entry.layout, &header.claim).await?,
        _ => return Err(GitError::Busy),
    };
    tracing::debug!(target: "crab_server::git::assembly",
        worker_proof_us = (checked - started).as_micros() as u64,
        reused = header.reuse.is_some(), adopt_us = checked.elapsed().as_micros() as u64, "Git worker adopted claim");
    let pack = run_pinned(&retained, cancel, async |stop| {
        let pack = generate(server, &entry, &snapshot, &stop).await?;
        let recheck = Instant::now();
        verify_issuer(server, &entry, header).await?;
        tracing::debug!(target: "crab_server::git::assembly",
            worker_recheck_us = recheck.elapsed().as_micros() as u64, "Git worker checked owner");
        Ok(pack)
    })
    .await?;
    if header.reuse.is_none() && !server.owns_repository(&header.issuer) {
        server.pack_dispatch.keep(&snapshot, retained);
    }
    Ok(pack)
}

pub(super) async fn execute(
    server: &Server,
    entry: &Repository,
    access: Access,
    view: &CapsuleRepositoryView,
    job: Prepared,
    cancel: &CancellationToken,
) -> Result<Option<GeneratedPack>, GitError> {
    run_until_stopped(cancel, &server.cancellation, async |stop| {
        // Without a peer, the local builder can use its live view. Issuing a
        // transferable claim here would make a cached clone wait on the origin.
        let Some(peer) = super::dispatch::target(server, &stop).await? else {
            return Ok(None);
        };
        let (hint, opening) = server.pack_dispatch.registration(job.binding, &peer, None, &stop).await?;
        let mut reused = hint.is_some();
        let Some(mut frame) = issue(server, entry, access, view, job.clone(), hint.clone()).await? else {
            return Ok(None);
        };
        let mut outcome = super::dispatch::offer(server, &peer, &frame, opening, &stop).await?;
        // An expired or evicted hint can miss only before confirmation. Try
        // the same selection once with its own checkpoint. Never re-adopt a
        // worker's revision or retry a failed verification.
        if reused && matches!(outcome, Outcome::Miss) && !stop.is_cancelled() {
            let (_, opening) = server.pack_dispatch.registration(job.binding, &peer, hint.as_ref(), &stop).await?;
            frame = issue(server, entry, access, view, job.clone(), None)
                .await?.ok_or(GitError::Busy)?;
            reused = false;
            outcome = super::dispatch::offer(server, &peer, &frame, opening, &stop).await?;
        }
        let frame_bytes = frame.bytes.len();
        let (pack, event) = match outcome {
            Outcome::Verified(pack) => (pack, Some(AssemblyEvent::Completed)),
            Outcome::Local if !reused => (worker(server, frame, &stop).await?, None),
            Outcome::Local | Outcome::Lost => {
                if stop.is_cancelled() {
                    return Err(GitError::Cancelled);
                }
                let fresh = issue(server, entry, access, view, job, None).await?.ok_or(GitError::Busy)?;
                (worker(server, fresh, &stop).await?, Some(AssemblyEvent::Rebuilt))
            }
            Outcome::Miss => return Err(GitError::Busy),
        };
        verify_owner(server, entry, access).await?;
        if let Some(event) = event {
            server.metrics.assembly(event);
        }
        tracing::debug!(target: "crab_server::git::assembly",
            objects = pack.object_count(), bytes = pack.size(), frame_bytes, "Git retained assembly completed");
        Ok(Some(pack))
    })
    .await
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
