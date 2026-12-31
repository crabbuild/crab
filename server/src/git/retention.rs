//! Transfer one private claim to a worker. Only the issuing Cell owner can serve the result.

use std::{sync::Arc, time::Duration};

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
    let capture = Capture::observe(server, layout).await?;
    if !view.git_capture_is_current(layout, MAX_HEADS).await? {
        return Ok(None);
    }
    let lookup = view.pointer_catalog_lookup(layout, MAX_CATALOG_BYTES)?;
    let (owner, lease) = capture.checkpoint(layout, view, &lookup).await?;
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
) -> Result<Option<Frame>, GitError> {
    if view.capsule_run_pointers().len() > MAX_RUNS {
        return Ok(None);
    }
    let placement = entry.identity.placement_generation();
    let (binding, selection) = job
        .into_wire(access, placement, view.git_capture_digest())
        .ok_or(GitError::Busy)?;
    let issuer = verify_owner(server, entry, access).await?;
    let selected = view.clone();
    let sources =
        tokio::task::spawn_blocking(move || Sources::encode(&selected, &selection)).await??;
    let Some(sources) = sources else {
        return Ok(None);
    };
    let Some(claim) = checkpoint(server, &entry.layout, view).await? else {
        return Ok(None);
    };
    Ok(Some(sources.seal(
        binding,
        issuer,
        entry.ownership_epoch,
        claim,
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
    build(server, snapshot, cancel).await
}

pub(super) async fn build(
    server: &Server,
    snapshot: Snapshot,
    cancel: &CancellationToken,
) -> Result<GeneratedPack, GitError> {
    let header = &snapshot.header;
    let entry = server
        .repositories
        .by_id(header.binding.repository)
        .ok_or(GitError::Busy)?;
    verify_issuer(server, &entry, header).await?;
    if cancel.is_cancelled() {
        return Err(GitError::Cancelled);
    }
    let retained = adopt(&server.content_retention, &entry.layout, &header.claim).await?;
    run_pinned(&retained, cancel, async |stop| {
        let pack = generate(server, &entry, &snapshot, &stop).await?;
        verify_issuer(server, &entry, header).await?;
        Ok(pack)
    })
    .await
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
        let Some(frame) = issue(server, entry, access, view, job.clone()).await? else {
            return Ok(None);
        };
        let frame_bytes = frame.bytes.len();
        let (pack, event) = match super::dispatch::offer(server, &frame, &stop).await? {
            Outcome::Verified(pack) => (pack, Some(AssemblyEvent::Completed)),
            Outcome::Local => (worker(server, frame, &stop).await?, None),
            Outcome::Lost => {
                // Confirmation may have raced the disconnect. Never reuse
                // that claim or switch to a newer capture on a retry.
                if stop.is_cancelled() {
                    return Err(GitError::Cancelled);
                }
                let fresh = issue(server, entry, access, view, job).await?.ok_or(GitError::Busy)?;
                (worker(server, fresh, &stop).await?, Some(AssemblyEvent::Rebuilt))
            }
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
