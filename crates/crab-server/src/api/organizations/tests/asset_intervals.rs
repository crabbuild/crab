use axum::http::header;
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx_core::{query_as::query_as, query_scalar::query_scalar};
use sqlx_postgres::PgPool;
use uuid::Uuid;

use crate::{repository::Repository, tests::http::Harness};

pub(super) async fn verify_checkpoint_replay(repository: &Repository, pool: &PgPool) {
    let (baseline, initial, current, step, digest): (Uuid, i64, i64, i64, String) = query_as(
        "SELECT id, source_sequence, projected_sequence, projected_step, projected_root_digest
         FROM crab_billing_payload_baselines
         WHERE repository = $1 AND ownership_epoch = $2 AND retirement_event IS NULL",
    )
    .bind(repository.id)
    .bind(i64::from(repository.ownership_epoch))
    .fetch_one(pool)
    .await
    .unwrap();
    let rows: Vec<(String, i64, i64, String, String, bool)> = query_as(
        "SELECT source, native_sequence, step, before_digest, after_digest, applied
         FROM crab_billing_payload_steps WHERE baseline = $1 ORDER BY step",
    )
    .bind(baseline)
    .fetch_all(pool)
    .await
    .unwrap();
    let [checkpoint, publication, recovered] = rows.as_slice() else {
        panic!("expected a checkpoint, a Git publication and the recovered checkpoint: {rows:?}");
    };
    assert_eq!(
        (&*checkpoint.0, checkpoint.1, checkpoint.2),
        ("root", initial, initial + 1)
    );
    assert_eq!(
        (&*publication.0, publication.1, publication.2),
        ("git", initial + 1, initial + 2)
    );
    assert_eq!(
        (&*recovered.0, recovered.1, recovered.2),
        ("root", initial + 1, initial + 3)
    );
    assert_eq!(checkpoint.4, publication.3);
    assert_eq!(publication.3, publication.4);
    assert_eq!(publication.4, recovered.3);
    assert_eq!(
        (current, step, &digest),
        (initial + 1, initial + 3, &recovered.4)
    );
    assert!(rows.iter().all(|row| row.5));
    let git_changes: i64 = query_scalar(
        "SELECT count(*) FROM crab_billing_payload_intervals
         WHERE baseline = $1 AND (opened_sequence = $2 OR closed_sequence = $2)",
    )
    .bind(baseline)
    .bind(publication.2)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(
        git_changes > 0,
        "expected the intervening Git publication to change retained intervals"
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckpointFault {
    BeforeWrite,
    AfterWrite,
}

pub(super) async fn verify_checkpoint_receipt(
    h: &Harness,
    repository: &Repository,
    pool: &PgPool,
    fault: Option<CheckpointFault>,
) {
    use std::{future::Future, pin::Pin};

    use crate::cells::repository::git_publication::{
        BillingPosition, Completion, Decide, Decision, Finish, Head, ReservedRoot, Update,
    };
    use crab_metadata::capsule_protocol::{RootRecord, RootSnapshot, load_root};
    use crab_write::capsule_protocol::RootTransitionObserver;

    struct InterruptedCheckpoint {
        observer: Box<dyn RootTransitionObserver>,
        fault: CheckpointFault,
    }

    impl RootTransitionObserver for InterruptedCheckpoint {
        fn prepare<'a>(
            &'a self,
            before: &'a RootSnapshot,
            candidate: &'a RootRecord,
        ) -> Pin<Box<dyn Future<Output = crab_write::Result<()>> + Send + 'a>> {
            Box::pin(async move {
                self.observer.prepare(before, candidate).await?;
                if self.fault == CheckpointFault::BeforeWrite {
                    return Err(crab_write::WriteError::Cancelled);
                }
                Ok(())
            })
        }

        fn committed<'a>(
            &'a self,
            _: &'a RootSnapshot,
            _: &'a RootSnapshot,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(async {})
        }
    }

    let observer = crate::billing::root_transitions::observer(&h.server, repository)
        .unwrap()
        .unwrap();
    let observer = if let Some(fault) = fault {
        Box::new(InterruptedCheckpoint { observer, fault }) as Box<dyn RootTransitionObserver>
    } else {
        observer
    };
    let before = load_root(&repository.layout).await.unwrap();
    let cells = h.server.cells().unwrap();
    let sequence = cells
        .query::<BillingPosition>(repository.id, None, ())
        .await
        .unwrap()
        .output
        .unwrap();
    let authority = cells.repository_owner(repository.id).await.unwrap();
    let refs = repository.open_ref_view().await.unwrap();
    let branch = refs.head().to_owned();
    let attempted = Decision {
        attempt: Uuid::now_v7(),
        epoch: authority.epoch,
        placement: repository.identity.placement_generation(),
        update: Update::Head(Head {
            expected: branch.clone(),
            oid: refs.refs()[&branch].clone(),
            branch,
        }),
        materialized: false,
        policy: None,
        push: None,
        kept: Default::default(),
        billing_owner: None,
        billing_acknowledged_at_ms: None,
        billing_sequence: None,
        billing_activation: None,
    };
    if fault.is_none() {
        assert!(
            cells
                .command::<Decide>(
                    repository.id,
                    crate::app::mutation_identity().unwrap(),
                    (None, attempted.clone(), Default::default())
                )
                .await
                .unwrap()
                .output
        );
        let rejected = crab_remote::checkpoint::publish_capsule_checkpoint_observed(
            &repository.layout,
            1,
            crate::integrity::MAX_CONTROL_BYTES,
            &h.server.cancellation,
            crab_remote::checkpoint::Publisher {
                observer: Some(observer.as_ref()),
                ..Default::default()
            },
        )
        .await;
        assert!(
            matches!(
                rejected,
                Err(crab_remote::checkpoint::CheckpointError::Write(
                    crab_write::WriteError::PublicationAuthority(_)
                ))
            ),
            "{rejected:?}"
        );
        assert_eq!(
            load_root(&repository.layout)
                .await
                .unwrap()
                .record()
                .digest(),
            before.record().digest()
        );
        for completion in [
            Completion::Materialized(attempted.attempt),
            Completion::PinsRetired(attempted.attempt),
        ] {
            cells
                .command::<Finish>(
                    repository.id,
                    crate::app::mutation_identity().unwrap(),
                    completion,
                )
                .await
                .unwrap();
        }
    }
    let publication = crab_remote::checkpoint::publish_capsule_checkpoint_observed(
        &repository.layout,
        1,
        crate::integrity::MAX_CONTROL_BYTES,
        &h.server.cancellation,
        crab_remote::checkpoint::Publisher {
            observer: Some(observer.as_ref()),
            ..Default::default()
        },
    )
    .await;
    let after_digest = if fault == Some(CheckpointFault::BeforeWrite) {
        assert!(matches!(
            publication,
            Err(crab_remote::checkpoint::CheckpointError::Write(
                crab_write::WriteError::Cancelled
            ))
        ));
        assert_eq!(
            load_root(&repository.layout)
                .await
                .unwrap()
                .record()
                .digest(),
            before.record().digest()
        );
        cells
            .query::<ReservedRoot>(repository.id, None, ())
            .await
            .unwrap()
            .output
            .unwrap()
            .change
            .after_digest
    } else {
        publication
            .unwrap()
            .committed
            .unwrap()
            .0
            .record()
            .digest()
            .to_owned()
    };
    let recorded = || {
        query_as::<
            _,
            (
                Vec<u8>,
                Vec<u8>,
                Option<i64>,
                Option<i64>,
                Option<i64>,
                Option<bool>,
            ),
        >(
            "SELECT before_record, after_record, prepared_sequence, observed_sequence,
                    provider_last_modified_ms, recovered FROM crab_billing_root_transitions
             WHERE repository = $1 AND ownership_epoch = $2 AND after_digest = $3",
        )
        .bind(repository.id)
        .bind(i64::from(repository.ownership_epoch))
        .bind(&after_digest)
        .fetch_one(pool)
    };
    if fault.is_some() {
        let unconfirmed = recorded().await.unwrap();
        assert_eq!(
            (unconfirmed.3, unconfirmed.4, unconfirmed.5),
            (None, None, None)
        );
        let pending = cells
            .query::<ReservedRoot>(repository.id, None, ())
            .await
            .unwrap()
            .output
            .unwrap();
        assert_eq!(pending.sequence, sequence);
        assert_eq!(pending.change.after_digest, after_digest);
        assert!(
            !cells
                .command::<Decide>(
                    repository.id,
                    crate::app::mutation_identity().unwrap(),
                    (None, attempted, Default::default())
                )
                .await
                .unwrap()
                .output
        );
        h.server
            .billing
            .as_ref()
            .unwrap()
            .capture_payloads(&h.server)
            .await
            .unwrap();
    }
    let after = load_root(&repository.layout).await.unwrap();
    assert_eq!(after.record().digest(), after_digest);
    let (old, new, prepared, observed, modified, recovered) = recorded().await.unwrap();
    let origin = repository
        .store
        .head(&repository.layout.capsule_root_path())
        .await
        .unwrap();
    assert_eq!(old, before.record().bytes().as_ref());
    assert_eq!(new, after.record().bytes().as_ref());
    assert_eq!((prepared, observed), (Some(sequence), Some(sequence)));
    assert_eq!(modified, Some(origin.last_modified.timestamp_millis()));
    assert_eq!(recovered, Some(fault.is_some()));
    assert!(
        cells
            .query::<ReservedRoot>(repository.id, None, ())
            .await
            .unwrap()
            .output
            .is_none()
    );
}

pub(super) async fn verify(
    h: &Harness,
    repository: &Repository,
    owner: &str,
    commit: &str,
    baseline: Uuid,
    pool: &PgPool,
) {
    let session = h.json("/api/session", owner).await;
    let request = |method, tail: &str| {
        h.http
            .request(
                method,
                format!(
                    "{}/api/repos/{}/{}/{tail}",
                    h.origin, repository.config.owner, repository.config.name
                ),
            )
            .header(header::COOKIE, owner)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", repository.id.to_string())
    };
    let release: Value = request(Method::POST, "releases")
        .json(&json!({
            "request_id": Uuid::now_v7(), "tag_name": "asset-interval-fixture",
            "target_oid": commit, "title": "Asset intervals", "body": "",
            "prerelease": false, "draft": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = release["number"].as_u64().unwrap();
    assert_eq!(release["version"], 1);

    let body = b"shared physical release fixture";
    let sha = format!("{:x}", Sha256::digest(body));
    let key = repository
        .layout
        .repo_path(&crate::api::release_asset_path(&sha));
    let cursor = || {
        query_scalar::<_, i64>(
            "SELECT sequence FROM crab_billing_asset_projections WHERE baseline = $1",
        )
        .bind(baseline)
        .fetch_one(pool)
    };
    assert_eq!(cursor().await.unwrap(), 1);
    let uploads = [Uuid::now_v7(), Uuid::now_v7()];
    let path = format!("releases/{number}/assets");
    for (version, upload) in (1..=2).zip(uploads) {
        let attached: Value = request(Method::POST, &path)
            .query(&[
                ("request_id", upload.to_string()),
                ("name", format!("asset-{version}.bin")),
                ("version", version.to_string()),
                ("size", body.len().to_string()),
                ("sha256", sha.clone()),
            ])
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(body.as_slice())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(attached["version"], version + 1);
    }
    let capture = || h.server.billing.as_ref().unwrap().capture_assets(&h.server);
    // This fixture uses an isolated memory store. Losing the provider record
    // must leave both publications pending at the original cursor.
    repository.store.delete(&key).await.unwrap();
    capture().await.unwrap();
    assert_eq!(cursor().await.unwrap(), 1);
    repository
        .store
        .put(&key, bytes::Bytes::from_static(body))
        .await
        .unwrap();
    capture().await.unwrap();
    assert_eq!(cursor().await.unwrap(), 3);

    let footprint = || {
        query_as::<_, (i64, i64)>(
            "SELECT (SELECT count(*) FROM crab_billing_asset_intervals
                  WHERE baseline = $1 AND object_key = $2 AND closed_sequence IS NULL),
                COALESCE(sum(encoded_bytes), 0)::bigint
         FROM crab_billing_asset_projected_objects object
         WHERE baseline = $1 AND object_key = $2 AND EXISTS (
             SELECT 1 FROM crab_billing_asset_intervals lifetime
             WHERE lifetime.baseline = object.baseline AND lifetime.object_key = object.object_key
               AND lifetime.closed_sequence IS NULL
         )",
        )
        .bind(baseline)
        .bind(key.as_ref())
        .fetch_one(pool)
    };
    assert_eq!(footprint().await.unwrap(), (2, body.len() as i64));

    request(Method::DELETE, &format!("{path}/{}", uploads[0]))
        .json(&json!({"version": 3}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    capture().await.unwrap();
    assert_eq!(footprint().await.unwrap(), (1, body.len() as i64));

    request(Method::DELETE, &format!("releases/{number}"))
        .json(&json!({"version": 4}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    capture().await.unwrap();
    capture().await.unwrap();
    assert_eq!(cursor().await.unwrap(), 5);
    assert_eq!(footprint().await.unwrap(), (0, 0));
    assert_eq!(
        repository.store.head(&key).await.unwrap().size,
        body.len() as u64
    );
    let intervals: Vec<(i64, Option<i64>)> = query_as(
        "SELECT opened_sequence, closed_sequence FROM crab_billing_asset_intervals
         WHERE baseline = $1 AND object_key = $2 ORDER BY opened_sequence",
    )
    .bind(baseline)
    .bind(key.as_ref())
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(intervals, [(2, Some(4)), (3, Some(5))]);
}

pub(super) async fn verify_payload_intervals(
    repository: &Repository,
    original: &[u8; 32],
    replacement: &[u8],
    pool: &PgPool,
) {
    let (baseline, cursor): (Uuid, i64) = query_as(
        "SELECT id, projected_sequence FROM crab_billing_payload_baselines
         WHERE repository = $1 AND source_sequence = 1",
    )
    .bind(repository.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(cursor, 3);
    let oid = Sha256::digest(replacement).into();
    let key = |oid| {
        crab_lfs::LfsObjectStore::object_path_for_prefix(repository.layout.repo_prefix(), oid)
            .to_string()
    };
    let intervals: Vec<(String, i64, Option<i64>)> = query_as(
        "SELECT i.object_key, i.opened_sequence, i.closed_sequence FROM crab_billing_payload_intervals i
         JOIN crab_billing_payload_objects o ON (o.baseline, o.capture_sequence, o.object_key) =
                                               (i.baseline, i.opened_sequence, i.object_key)
         WHERE i.baseline = $1 AND o.family = 'lfs' ORDER BY i.opened_sequence",
    ).bind(baseline).fetch_all(pool).await.unwrap();
    assert_eq!(intervals, [(key(original), 1, None), (key(&oid), 2, None)]);
}

pub(super) async fn verify_restoration(
    h: &Harness,
    repository: &Repository,
    owner: &str,
    asset_baseline: Uuid,
    pool: &PgPool,
) {
    use crab_metadata::capsule_protocol::{CapsuleRefHead, RootRecord, load_root};

    let billing = h.server.billing.as_ref().unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    billing
        .capture_retained_payloads(&h.server, repository, &cancel)
        .await
        .unwrap();
    let id = repository.id;
    let organization = repository.owning_organization().unwrap();
    let epoch = i64::from(repository.ownership_epoch);
    let (payload_baseline, sequence, root, committed_head, transaction): (_, i64, Vec<u8>, Vec<u8>, String) = query_as(
        "SELECT b.id, b.source_sequence, b.root_record, h.head_record, p.transaction_id
         FROM crab_billing_payload_baselines b
         JOIN crab_billing_payload_baseline_heads h ON h.baseline = b.id
         JOIN crab_billing_git_publications p ON p.repository = b.repository AND p.sequence = b.source_sequence
         JOIN crab_billing_git_activations a ON a.repository = p.repository AND a.sequence = p.sequence
         WHERE b.repository = $1 AND b.ownership_epoch = $2 AND b.completed_at IS NOT NULL
           AND h.ref_name = 'refs/heads/main'",
    )
    .bind(id)
    .bind(epoch)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(sequence, 1);
    let root = RootRecord::decode(root.into()).unwrap();
    assert_eq!(
        root.digest(),
        load_root(&repository.layout)
            .await
            .unwrap()
            .record()
            .digest()
    );
    let head = CapsuleRefHead::decode(&committed_head).unwrap();
    assert_eq!(head.prepared_activation_id(), None);
    assert_eq!(
        head.visible(&std::collections::BTreeSet::new())
            .transaction_id(),
        Some(transaction.as_str())
    );
    let request = Uuid::now_v7();
    let deletion = format!("/api/repositories/{id}/deletion");
    let version = h.json(&deletion, owner).await["version"].as_u64().unwrap();
    h.write(
        Method::DELETE,
        &deletion,
        owner,
        json!({
            "request_id": request, "version": version,
            "confirmation": format!("{}/{}", repository.config.owner, repository.config.name)
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    assert!(h.server.repositories.by_id(id).is_none());

    // Restore before the follower sees a tombstone. It must recover both
    // transitions from the durable catalog chain.
    h.write(
        Method::PUT,
        &format!("/api/organizations/{organization}/deleted-repositories/{id}"),
        owner,
        json!({"deletion_id": request}),
    )
    .await
    .error_for_status()
    .unwrap();
    let restored = h.server.repositories.by_id(id).unwrap();
    let restored_epoch = i64::try_from(version + 1).unwrap();
    assert_eq!(i64::from(restored.ownership_epoch), restored_epoch);
    billing.capture_assets(&h.server).await.unwrap();
    billing
        .capture_retained_payloads(&h.server, &restored, &cancel)
        .await
        .unwrap();
    let events: Vec<(String, i64, Uuid, i64)> = query_as(
        "SELECT action, ownership_epoch, event, catalog_revision
         FROM crab_billing_repository_lifecycle
         WHERE organization = $1 AND repository = $2 ORDER BY catalog_revision",
    )
    .bind(organization)
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap();
    let [deleted, restored_event] = events.as_slice() else {
        panic!("expected the exact deletion and restoration: {events:?}");
    };
    assert_eq!((&*deleted.0, deleted.1), ("deleted", epoch));
    assert_eq!(
        (&*restored_event.0, restored_event.1),
        ("restored", restored_epoch)
    );
    assert!(restored_event.3 > deleted.3);
    for (source, initial) in [
        (
            "SELECT id, ownership_epoch, retirement_event FROM crab_billing_asset_baselines
          WHERE repository = $1 AND completed_at IS NOT NULL ORDER BY ownership_epoch",
            asset_baseline,
        ),
        (
            "SELECT id, ownership_epoch, retirement_event FROM crab_billing_payload_baselines
          WHERE repository = $1 AND completed_at IS NOT NULL ORDER BY ownership_epoch",
            payload_baseline,
        ),
    ] {
        let records: Vec<(Uuid, i64, Option<Uuid>)> =
            query_as(source).bind(id).fetch_all(pool).await.unwrap();
        let [retired, active] = records.as_slice() else {
            panic!("expected separate retired and restored baselines: {records:?}");
        };
        assert_eq!(*retired, (initial, epoch, Some(deleted.2)));
        assert_ne!(active.0, initial);
        assert_eq!((active.1, active.2), (restored_epoch, None));
    }
}
