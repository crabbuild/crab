use std::{future::Future, pin::Pin, sync::Arc};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{MAX_ROOT_BYTES, RootRecord, RootSnapshot};
use crab_storage::{ETag, Store, StoreLayout};
use crab_write::{WriteError, capsule_protocol::RootTransitionObserver};
use futures_util::TryStreamExt;
use object_store::ObjectMeta;
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use uuid::Uuid;

use crate::{
    cells::{
        CellClient,
        repository::git_publication::{
            BillingOwner, ReleaseRoot, ReserveRoot, ReservedRoot, RootChange, RootRequest,
            RootReservation,
        },
    },
    repository::Repository,
    server::Server,
};

use super::{Billing, Error};

struct Observer {
    billing: Arc<Billing>,
    cells: Option<Arc<CellClient>>,
    repository: Uuid,
    owner: BillingOwner,
    placement: i64,
    layout: StoreLayout<Store>,
}

struct Prepared {
    before_token: ETag,
    candidate: RootRecord,
    confirmed: bool,
    superseded: bool,
}

pub(crate) fn observer(
    server: &Server,
    repository: &Repository,
) -> crate::Result<Option<Box<dyn RootTransitionObserver>>> {
    let (Some(billing), Some(organization)) =
        (server.billing.clone(), repository.owning_organization())
    else {
        return Ok(None);
    };
    Ok(Some(Box::new(Observer {
        billing,
        cells: server.cells(),
        repository: repository.id,
        owner: BillingOwner {
            organization,
            ownership_epoch: repository.ownership_epoch,
        },
        placement: placement(repository).map_err(|error| crate::Error::Billing(Box::new(error)))?,
        layout: repository.layout.clone(),
    })))
}

impl RootTransitionObserver for Observer {
    fn prepare<'a>(
        &'a self,
        before: &'a RootSnapshot,
        candidate: &'a RootRecord,
    ) -> Pin<Box<dyn Future<Output = crab_write::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.stage(before, candidate)
                .await
                .map_err(|error| WriteError::PublicationAuthority(Box::new(error)))
        })
    }

    fn committed<'a>(
        &'a self,
        before: &'a RootSnapshot,
        after: &'a RootSnapshot,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if let Err(error) = self.confirm(before, after).await {
                // The Cell reservation survives a lost acknowledgement, so
                // Git cannot publish past the unresolved checkpoint.
                tracing::warn!(root = after.record().digest(), %error, "Billing root observation deferred");
            }
        })
    }
}

impl Observer {
    fn change(&self, before: &RootRecord, after: &RootRecord) -> RootChange {
        RootChange {
            owner: self.owner,
            placement: self.placement,
            before_digest: before.digest().to_owned(),
            after_digest: after.digest().to_owned(),
        }
    }

    async fn stage(&self, before: &RootSnapshot, candidate: &RootRecord) -> Result<(), Error> {
        if !query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_accounts WHERE organization = $1)",
        )
        .bind(self.owner.organization)
        .fetch_one(&self.billing.pool)
        .await?
        {
            return Ok(());
        }
        let cells = self
            .cells
            .as_deref()
            .ok_or(crate::cells::Error::Unavailable)?;
        if !has_token(before.etag()) {
            return Err(Error::Reconcile);
        }
        validate_successor(before.record(), candidate)?;
        if let Some(pointer) = candidate.root().checkpoint()
            && before.record().root().checkpoint() != Some(pointer)
        {
            // Checkpoint compaction can introduce new packs outside Git receive.
            // Fence-only transitions must still proceed under a reduced limit.
            let checkpoint = crab_metadata::capsule_protocol::load_layered_checkpoint_control(
                &self.layout,
                pointer,
            )
            .await
            .map_err(Error::PublicationRecord)?;
            let objects = checkpoint.sources().iter().map(|source| {
                use crab_metadata::capsule_protocol::PackSourceKind;
                let key = match source.kind() {
                    PackSourceKind::CapsuleRun => self.layout.capsule_path(source.object_hash()),
                    PackSourceKind::PackLayer => {
                        self.layout.capsule_pack_layer_path(source.object_hash())
                    }
                };
                (key, source.object_size())
            });
            let mut tx = self.billing.pool.begin().await?;
            super::capacity::reserve_at(
                &mut tx,
                self.owner.organization,
                self.repository,
                self.placement,
                objects,
            )
            .await?;
            tx.commit().await?;
        }
        let change = self.change(before.record(), candidate);
        let saved = query(
            "INSERT INTO crab_billing_root_transitions AS transition
                (repository, organization, ownership_epoch, placement_generation, before_digest, after_digest,
                 before_record, after_record, before_etag, before_version)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (repository, ownership_epoch, placement_generation, after_digest)
             DO UPDATE SET after_digest = EXCLUDED.after_digest
             WHERE transition.provider_last_modified_ms IS NULL AND transition.superseded_at IS NULL
               AND (transition.organization, transition.before_digest, transition.before_record,
                    transition.after_record, transition.before_etag, transition.before_version)
               IS NOT DISTINCT FROM
                   (EXCLUDED.organization, EXCLUDED.before_digest, EXCLUDED.before_record,
                    EXCLUDED.after_record, EXCLUDED.before_etag, EXCLUDED.before_version)",
        ).bind(self.repository).bind(self.owner.organization).bind(i64::from(self.owner.ownership_epoch))
         .bind(change.placement).bind(&change.before_digest).bind(&change.after_digest)
         .bind(before.record().bytes().as_ref()).bind(candidate.bytes().as_ref())
         .bind(&before.etag().e_tag).bind(&before.etag().version)
         .execute(&self.billing.pool).await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        // Record every byte needed for recovery before reserving the Cell.
        // After the reservation, a replacement worker can finish the same CAS.
        let accepted = cells
            .command::<ReserveRoot>(
                self.repository,
                identity()?,
                RootRequest {
                    attempt: Uuid::now_v7(),
                    change,
                },
            )
            .await?;
        if accepted.output.is_none() {
            return Err(Error::RootPublicationBusy);
        }
        Ok(())
    }

    async fn confirm(&self, before: &RootSnapshot, after: &RootSnapshot) -> Result<(), Error> {
        let cells = self
            .cells
            .as_deref()
            .ok_or(crate::cells::Error::Unavailable)?;
        let expected = self.change(before.record(), after.record());
        let Some(reservation) = cells
            .query::<ReservedRoot>(self.repository, None, ())
            .await?
            .output
            .filter(|pending| pending.change == expected)
        else {
            return Ok(());
        };
        let token = after.etag();
        if !has_token(token) {
            return Err(Error::Reconcile);
        }
        let (bytes, meta) = observe_root(&self.layout, Some(token)).await?;
        if bytes != *after.record().bytes()
            || token
                .e_tag
                .as_ref()
                .is_some_and(|tag| meta.e_tag.as_ref() != Some(tag))
            || token
                .version
                .as_ref()
                .is_some_and(|version| meta.version.as_ref() != Some(version))
        {
            return Err(Error::Reconcile);
        }
        self.billing
            .finish_root(
                cells,
                self.repository,
                reservation,
                after.record(),
                meta,
                false,
            )
            .await
    }
}

impl Billing {
    pub(crate) async fn recover_root_transition(
        &self,
        server: &Server,
        repository: &Repository,
    ) -> Result<(), Error> {
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let Some(reservation) = cells
            .query::<ReservedRoot>(repository.id, None, ())
            .await?
            .output
        else {
            return Ok(());
        };
        if reservation.change.placement != placement(repository)? {
            return Err(Error::Reconcile);
        }
        let prepared = self.prepared(repository.id, &reservation.change).await?;
        if prepared.confirmed || prepared.superseded {
            return release(&cells, repository.id, reservation).await;
        }
        let layout = &repository.layout;
        let (bytes, meta) = observe_root(layout, None).await?;
        let mut live = RootRecord::decode(bytes).map_err(Error::PublicationRecord)?;
        let mut meta = meta;
        let mut token = observed_token(&meta);
        if live.digest() == reservation.change.before_digest && token == prepared.before_token {
            validate_successor(&live, &prepared.candidate)?;
            // The shared writer staged the immutable dependencies before reserving
            // this root. A concurrent GC must change the root's CAS token first.
            let attempt = layout
                .store()
                .update(
                    &layout.capsule_root_path(),
                    prepared.candidate.bytes().clone(),
                    token,
                )
                .await;
            let (bytes, observed) = observe_root(layout, attempt.as_ref().ok()).await?;
            live = RootRecord::decode(bytes).map_err(Error::PublicationRecord)?;
            meta = observed;
            token = observed_token(&meta);
            if live.digest() == reservation.change.before_digest && token == prepared.before_token {
                return Err(attempt
                    .err()
                    .map_or(Error::Reconcile, Error::PublicationStorage));
            }
        }
        if live.bytes() == prepared.candidate.bytes() && has_token(&token) {
            return self
                .finish_root(&cells, repository.id, reservation, &live, meta, true)
                .await;
        }
        if !predecessor_fenced(&prepared.before_token, &token) {
            return Err(Error::Reconcile);
        }
        // A different provider token fences any late CAS using the original
        // predecessor. Preserve this unconfirmed receipt for reconciliation.
        let change = &reservation.change;
        query(
            "UPDATE crab_billing_root_transitions SET superseded_at = statement_timestamp()
             WHERE repository = $1 AND ownership_epoch = $2 AND placement_generation = $3
               AND organization = $4 AND after_digest = $5 AND provider_last_modified_ms IS NULL
               AND superseded_at IS NULL",
        )
        .bind(repository.id)
        .bind(i64::from(change.owner.ownership_epoch))
        .bind(change.placement)
        .bind(change.owner.organization)
        .bind(&change.after_digest)
        .execute(&self.pool)
        .await?;
        release(&cells, repository.id, reservation).await
    }

    async fn prepared(&self, repository: Uuid, change: &RootChange) -> Result<Prepared, Error> {
        let (before, candidate, before_etag, before_version, confirmed, superseded): (
            Vec<u8>,
            Vec<u8>,
            Option<String>,
            Option<String>,
            bool,
            bool,
        ) = query_as(
            "SELECT before_record, after_record, before_etag, before_version,
                        provider_last_modified_ms IS NOT NULL, superseded_at IS NOT NULL
                 FROM crab_billing_root_transitions WHERE repository = $1 AND ownership_epoch = $2
                   AND placement_generation = $3 AND organization = $4 AND after_digest = $5
                   AND before_digest = $6",
        )
        .bind(repository)
        .bind(i64::from(change.owner.ownership_epoch))
        .bind(change.placement)
        .bind(change.owner.organization)
        .bind(&change.after_digest)
        .bind(&change.before_digest)
        .fetch_one(&self.pool)
        .await?;
        let before = RootRecord::decode(before.into()).map_err(Error::PublicationRecord)?;
        let candidate = RootRecord::decode(candidate.into()).map_err(Error::PublicationRecord)?;
        if before.digest() != change.before_digest || candidate.digest() != change.after_digest {
            return Err(Error::Reconcile);
        }
        let before_token = ETag {
            e_tag: before_etag,
            version: before_version,
        };
        if !has_token(&before_token) {
            return Err(Error::Reconcile);
        }
        Ok(Prepared {
            before_token,
            candidate,
            confirmed,
            superseded,
        })
    }

    async fn finish_root(
        &self,
        cells: &CellClient,
        repository: Uuid,
        reservation: RootReservation,
        after: &RootRecord,
        meta: ObjectMeta,
        recovered: bool,
    ) -> Result<(), Error> {
        let change = &reservation.change;
        let saved = query(
            "UPDATE crab_billing_root_transitions
             SET prepared_sequence = $5, observed_sequence = $5, provider_etag = $6, provider_version = $7,
                 provider_last_modified_ms = $8, recovered = $9
             WHERE repository = $1 AND ownership_epoch = $2 AND placement_generation = $3
               AND organization = $4 AND after_digest = $10 AND after_record = $11
               AND provider_last_modified_ms IS NULL AND superseded_at IS NULL",
        ).bind(repository).bind(i64::from(change.owner.ownership_epoch)).bind(change.placement)
         .bind(change.owner.organization).bind(reservation.sequence).bind(meta.e_tag).bind(meta.version)
         .bind(meta.last_modified.timestamp_millis()).bind(recovered).bind(after.digest())
         .bind(after.bytes().as_ref()).execute(&self.pool).await?;
        if saved.rows_affected() == 0 && !self.prepared(repository, change).await?.confirmed {
            return Err(Error::Reconcile);
        }
        release(cells, repository, reservation).await
    }
}

pub(super) fn validate_successor(before: &RootRecord, candidate: &RootRecord) -> Result<(), Error> {
    let old = before.root();
    let new = candidate.root();
    if new.parent_root_digest() != Some(before.digest())
        || new.repository_id() != old.repository_id()
        || new.ref_epoch() != old.ref_epoch()
    {
        return Err(Error::Reconcile);
    }
    // Fence entry and exit preserve the full retained state. Within the
    // fence, only the authenticated history pointer may change.
    let expected = match (old.gc_fence(), new.gc_fence()) {
        (None, None) => return Ok(()),
        (None, Some(fence)) => old.begin_gc(before.digest(), fence.clone()),
        (Some(fence), None) => old.end_gc(before.digest(), fence.id()),
        (Some(_), Some(_)) => {
            let history = new.history().ok_or(Error::Reconcile)?;
            old.replace_history(before.digest(), history.clone())
        }
    }
    .and_then(RootRecord::encode)
    .map_err(Error::PublicationRecord)?;
    if expected.bytes() != candidate.bytes() {
        return Err(Error::Reconcile);
    }
    Ok(())
}

pub(super) fn placement(repository: &Repository) -> Result<i64, Error> {
    i64::try_from(repository.identity.placement_generation()).map_err(|_| Error::Reconcile)
}

fn identity() -> Result<crate::cells::application::MutationIdentity, Error> {
    crate::app::mutation_identity().map_err(|error| Error::RootMutation(Box::new(error)))
}

async fn release(
    cells: &CellClient,
    repository: Uuid,
    reservation: RootReservation,
) -> Result<(), Error> {
    cells
        .command::<ReleaseRoot>(repository, identity()?, reservation)
        .await?;
    Ok(())
}

fn has_token(token: &ETag) -> bool {
    etag_of(token).is_some() || version_of(token).is_some()
}

fn etag_of(token: &ETag) -> Option<&str> {
    token.e_tag.as_deref().filter(|etag| !etag.is_empty())
}

fn version_of(token: &ETag) -> Option<&str> {
    token
        .version
        .as_deref()
        .filter(|version| !version.is_empty() && *version != "null")
}

fn predecessor_fenced(before: &ETag, current: &ETag) -> bool {
    // S3 and Azure use the ETag for conditional writes, while GCS uses
    // the generation. A different value in only one field is insufficient.
    let changed = |old: Option<&str>, new: Option<&str>| {
        old.is_none_or(|old| new.is_some_and(|new| new != old))
    };
    has_token(before)
        && changed(etag_of(before), etag_of(current))
        && changed(version_of(before), version_of(current))
}

fn observed_token(meta: &ObjectMeta) -> ETag {
    ETag {
        e_tag: meta.e_tag.clone(),
        version: meta.version.clone(),
    }
}

async fn observe_root(
    layout: &StoreLayout<Store>,
    token: Option<&ETag>,
) -> Result<(Bytes, ObjectMeta), Error> {
    let path = layout.capsule_root_path();
    let store = layout.store();
    if let Some(version) = token
        .and_then(|token| token.version.as_deref())
        .filter(|version| *version != "null")
    {
        return store
            .get_version_bounded(&path, version, MAX_ROOT_BYTES)
            .await
            .map_err(Error::PublicationStorage);
    }
    let (meta, _, stream) = store
        .get_stream(&path, None)
        .await
        .map_err(Error::PublicationStorage)?;
    if meta.size > MAX_ROOT_BYTES {
        return Err(Error::Reconcile);
    }
    let body = stream
        .try_fold(Vec::new(), |mut bytes, chunk| async move {
            bytes.extend_from_slice(&chunk);
            Ok(bytes)
        })
        .await
        .map_err(Error::PublicationStorage)?;
    Ok((Bytes::from(body), meta))
}

#[test]
fn root_predecessor_requires_each_cas_identifier_to_change() {
    let both = |etag: &str, version: &str| ETag {
        e_tag: Some(etag.to_owned()),
        version: Some(version.to_owned()),
    };
    let before = both("same-body", "original-version");
    assert!(!predecessor_fenced(
        &before,
        &both("same-body", "new-version")
    ));
    assert!(!predecessor_fenced(
        &before,
        &both("other-body", "original-version")
    ));
    assert!(!predecessor_fenced(&before, &both("other-body", "null")));
    assert!(predecessor_fenced(
        &before,
        &both("other-body", "new-version")
    ));
    assert!(predecessor_fenced(
        &both("old", "null"),
        &both("new", "null")
    ));
}
