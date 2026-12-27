use std::{future::Future, pin::Pin};

use axum::http::header;
use crab_metadata::capsule_protocol::{
    GcFence, MAX_HISTORY_CHAIN_BYTES, MAX_HISTORY_CHAIN_SEGMENTS, RootRecord, RootSnapshot,
    load_history_chain, load_root,
};
use crab_write::capsule_protocol::{RootTransitionObserver, begin_gc_observed};
use object_store::{GetOptions, ObjectStoreExt as _, path::Path};
use serde_json::{Value, json};
use sqlx_core::query_as::query_as;

use crate::{
    StorageConfig,
    storage_root::StorageRoot,
    tests::http::{Harness, organizations},
};

use super::{
    restoration::{billing_config, billing_harness, publish_file},
    *,
};

#[tokio::test]
#[ignore = "requires disposable versioned AWS S3, PostgreSQL, and Stripe test credentials"]
async fn aws_s3_billing_clock_matches_exact_native_versions() {
    let (harness, region) = versioned_billing_harness().await;
    exercise_billing_clock(harness, Some(&region)).await;
}

#[tokio::test]
#[ignore = "requires disposable versioned AWS S3, PostgreSQL, and Stripe test credentials"]
async fn aws_s3_billing_reclaims_only_retired_lfs_incarnations() {
    let (harness, _) = versioned_billing_harness().await;
    super::exercise_retired_payloads(harness, true, false).await;
}

#[tokio::test]
#[ignore = "requires disposable versioned AWS S3, PostgreSQL, and Stripe test credentials"]
async fn aws_s3_billing_expires_unlinked_lfs_uploads() {
    let (harness, _) = versioned_billing_harness().await;
    exercise_unlinked_lfs(harness, true).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn unlinked_lfs_uploads_expire_without_history_retirement() {
    exercise_unlinked_lfs(billing_harness().await, false).await;
}

async fn exercise_unlinked_lfs(harness: Harness, versioned: bool) {
    use crab_coordination::{DEFAULT_GC_FENCE_TTL, GcFenceLease};
    use sha2::Digest as _;

    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(organization, actor).await.unwrap();
    query(
        "UPDATE crab_billing_accounts SET payment_ready=true,activated_at=$2 WHERE organization=$1",
    )
    .bind(organization)
    .bind(now())
    .execute(&billing.pool)
    .await
    .unwrap();
    billing.seed_service(organization).await;
    let created: Value = harness
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"upload-expiry","description":"",
               "visibility":"private","add_readme":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = serde_json::from_value(created["id"].clone()).unwrap();
    let repository = harness.server.repositories.by_id(id).unwrap();
    let layout = &repository.layout;
    let store = layout.store();
    let cancel = &harness.server.cancellation;
    let lfs = crab_lfs::LfsObjectStore::new(store.clone(), layout.repo_prefix());
    let credential: Value = harness.write(reqwest::Method::POST, "/api/git-token", &owner, json!({
        "owner":repository.config.owner,"repository":repository.config.name,"access":"write",
    })).await.error_for_status().unwrap().json().await.unwrap();
    let lfs_url = format!(
        "{}/git/{}/{}.git/info/lfs/objects",
        harness.origin, repository.config.owner, repository.config.name
    );
    let upload = async |bytes: &'static str| {
        let oid: [u8; 32] = Sha256::digest(bytes.as_bytes()).into();
        harness
            .http
            .put(format!(
                "{lfs_url}/{}?size={}",
                crab_git::lfs_pointer::hex_encode(&oid),
                bytes.len()
            ))
            .basic_auth("crab", credential["token"].as_str())
            .body(bytes)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        oid
    };
    let abandoned = "uploaded and abandoned after the client exited";
    let before_upload = billing
        .storage_limit(organization)
        .await
        .unwrap()
        .reserved_bytes;
    let oid = &upload(abandoned).await;
    let pending = &upload("uploaded recently and waiting for its Git ref").await;
    let after_upload = billing
        .storage_limit(organization)
        .await
        .unwrap()
        .reserved_bytes;
    assert!(after_upload > before_upload + abandoned.len() as i64);
    let origin = lfs.head(oid).await.unwrap();
    let key = origin.location.as_ref();
    use crate::cells::billing::lfs::{Age, Status};
    let scope = crate::billing::capacity::target(&repository).unwrap();
    let set_due = || crate::billing::write::<Age>(&billing.cells, (scope, Some(key.to_string())));
    let expiry_due = || billing.read::<Status>((scope, Some(key.to_string())));
    assert_eq!(set_due().await.unwrap().output, 1);

    billing
        .capture_retained_payloads(&harness.server, &repository, cancel)
        .await
        .unwrap();
    assert_eq!(expiry_due().await.unwrap(), Some(false));
    assert!(
        lfs.head(oid).await.is_ok(),
        "the origin timestamp is still within grace"
    );
    set_due().await.unwrap();
    let writer =
        GcFenceLease::acquire_writer(store.inner(), layout.repo_prefix(), DEFAULT_GC_FENCE_TTL)
            .await
            .unwrap();
    billing
        .expire_aged_lfs_fixture(&harness.server, &repository, cancel)
        .await
        .unwrap();
    assert!(
        lfs.head(oid).await.is_ok(),
        "exclusive sweep must defer to an active writer"
    );
    writer.release().await.unwrap();

    let position: (Option<String>, Option<i64>) = query_as(
        "SELECT projected_root_digest,projected_sequence FROM crab_billing_payload_baselines
         WHERE repository=$1 AND retirement_event IS NULL",
    )
    .bind(id)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    query(
        "UPDATE crab_billing_payload_baselines SET projected_root_digest=repeat('e',64)
        WHERE repository=$1 AND retirement_event IS NULL",
    )
    .bind(id)
    .execute(&billing.pool)
    .await
    .unwrap();
    billing
        .expire_aged_lfs_fixture(&harness.server, &repository, cancel)
        .await
        .unwrap();
    assert!(
        lfs.head(oid).await.is_ok(),
        "an unmatched projection cannot authorize deletion"
    );
    query(
        "UPDATE crab_billing_payload_baselines SET projected_root_digest=$2
        WHERE repository=$1 AND retirement_event IS NULL",
    )
    .bind(id)
    .bind(&position.0)
    .execute(&billing.pool)
    .await
    .unwrap();

    billing
        .expire_aged_lfs_fixture(&harness.server, &repository, cancel)
        .await
        .unwrap();
    assert_eq!(
        billing
            .storage_limit(organization)
            .await
            .unwrap()
            .reserved_bytes,
        after_upload - abandoned.len() as i64
    );
    assert!(matches!(
        lfs.head(oid).await,
        Err(crab_lfs::LfsError::Storage {
            source: crab_storage::StorageError::NotFound { .. }
        })
    ));
    assert!(lfs.head(pending).await.is_ok());
    assert_eq!(expiry_due().await.unwrap(), None);
    let jobs: i64 =
        query_scalar("SELECT count(*) FROM crab_billing_history_retirements WHERE repository=$1")
            .bind(id)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    let baselines: Vec<Uuid> =
        query_scalar("SELECT id FROM crab_billing_payload_baselines WHERE repository=$1")
            .bind(id)
            .fetch_all(&billing.pool)
            .await
            .unwrap();
    let mut lfs_count = 0;
    for baseline in baselines {
        lfs_count += billing
            .payload_objects(baseline, crate::cells::billing::payload::View::Captured)
            .await
            .unwrap()
            .iter()
            .filter(|r| r.metadata.family == "lfs")
            .count();
    }
    let counts = (jobs, lfs_count);
    assert_eq!(counts, (0, 0));
    assert_eq!(
        load_root(layout).await.unwrap().record().digest(),
        position.0.unwrap()
    );
    if versioned {
        let recovered =
            versioned_get(store, &origin.location, origin.version.as_deref().unwrap()).await;
        assert_eq!(
            recovered.bytes().await.unwrap().as_ref(),
            abandoned.as_bytes()
        );
    }
    harness.close().await;
}

pub(super) async fn versioned_billing_harness() -> (Harness, String) {
    let bucket = std::env::var("CRAB_BILLING_TEST_S3_BUCKET").unwrap();
    let region = std::env::var("CRAB_BILLING_TEST_S3_REGION").unwrap();
    let suffix = bucket.strip_prefix("crab-billing-qual-").unwrap();
    assert_eq!(Uuid::parse_str(suffix).unwrap().to_string(), suffix);
    assert!(crab_storage::s3_endpoint_from_env().is_none());
    let root = StorageRoot::build(&StorageConfig {
        url: format!("s3://{bucket}/clock-{}", Uuid::now_v7()),
        lfs_transfer_origin: None,
        region: Some(region.clone()),
        #[cfg(feature = "provider-cdn")]
        cdn: Default::default(),
    })
    .unwrap();
    (
        Harness::with_billing_on_root(billing_config(), root).await,
        region,
    )
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn billing_clock_fixture_replays_retirement_before_provider_qualification() {
    exercise_billing_clock(billing_harness().await, None).await;
}

async fn exercise_billing_clock(harness: Harness, qualified_region: Option<&str>) {
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(organization, actor).await.unwrap();
    // A paid fixture starts with an empty inception baseline. A setup-only
    // account would snapshot the latest root and skip replay of earlier steps.
    query(
        "UPDATE crab_billing_accounts SET payment_ready=true,activated_at=$2 WHERE organization=$1",
    )
    .bind(organization)
    .bind(now())
    .execute(&billing.pool)
    .await
    .unwrap();
    billing.seed_service(organization).await;

    let catalog = harness.server.catalog().unwrap();
    let clock = || sample_clock(catalog.root(), qualified_region.is_some());
    let maintenance = &harness.server.maintenance_admission;
    let capacity = u32::try_from(maintenance.available_permits()).unwrap();
    assert!(capacity > 0);
    // The test owns explicit checkpoint boundaries. Native writes still
    // publish normally while automatic maintenance defers at admission.
    let manual_checkpointing = maintenance.acquire_many(capacity).await.unwrap();
    let started = clock().await;
    let created: Value = harness
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"clock","description":"",
               "visibility":"private","add_readme":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let first_finished = clock().await;
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let repository = harness.server.repositories.by_id(id).unwrap();
    let layout = &repository.layout;
    let cancellation = &harness.server.cancellation;
    let observer = super::super::root_transitions::observer(&harness.server, &repository)
        .unwrap()
        .unwrap();

    let checkpoint = async |observer: &dyn RootTransitionObserver| {
        crate::git::receive::fence::recover_on_owner(&harness.server, &repository, cancellation)
            .await
            .unwrap();
        let before = load_root(layout).await.unwrap();
        let started = clock().await;
        let published = crab_remote::checkpoint::publish_capsule_checkpoint_observed(
            layout,
            1,
            crate::integrity::MAX_CONTROL_BYTES,
            cancellation,
            crab_remote::checkpoint::Publisher {
                observer: Some(observer),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let finished = clock().await;
        assert!(published.work.published);
        let after = load_root(layout).await.unwrap();
        assert_ne!(before.record().digest(), after.record().digest());
        (after, started, finished)
    };

    let (recovered_root, recovery_started, recovery_finished) =
        checkpoint(&WithoutAcknowledgement(observer.as_ref())).await;
    use crate::cells::billing::roots::{Find, Lookup};
    let target = crate::billing::capacity::target(&repository).unwrap();
    let pending = billing
        .read::<Lookup>((
            target,
            Find::After(recovered_root.record().digest().to_owned()),
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(pending.observation.is_none() && !pending.superseded);
    // Separate recovery from publication at S3's one-second precision.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let recovery_ack = clock().await;
    billing
        .recover_root_transition(&harness.server, &repository)
        .await
        .unwrap();

    let second_started = clock().await;
    publish_file(&harness, &repository, &owner, "before.txt", "Earlier write").await;
    let second_finished = clock().await;
    let (observed_root, observed_started, observed_finished) = checkpoint(observer.as_ref()).await;
    drop(manual_checkpointing);
    billing
        .capture_retained_payloads(&harness.server, &repository, cancellation)
        .await
        .unwrap();

    // Advance the checkpoint history before pruning while keeping one entry.
    let manual_checkpointing = maintenance.acquire_many(capacity).await.unwrap();
    let third_started = clock().await;
    publish_file(&harness, &repository, &owner, "after.txt", "Current write").await;
    let third_finished = clock().await;
    let (latest_root, latest_started, latest_finished) = checkpoint(observer.as_ref()).await;
    drop(manual_checkpointing);
    billing
        .capture_retained_payloads(&harness.server, &repository, cancellation)
        .await
        .unwrap();
    let (projected, version): (i64, String) = query_as(
        "SELECT projected_step,projected_root_digest FROM crab_billing_payload_baselines WHERE repository=$1",
    ).bind(id).fetch_one(&billing.pool).await.unwrap();
    assert_eq!(
        (projected, version.as_str()),
        (6, latest_root.record().digest())
    );
    let history = load_history_chain(
        layout,
        latest_root.record().root().history().unwrap(),
        MAX_HISTORY_CHAIN_SEGMENTS,
        MAX_HISTORY_CHAIN_BYTES,
    )
    .await
    .unwrap();
    assert!(
        history.len() > 1,
        "fixture must retain history before it can retire it"
    );

    let retirement_started = clock().await;
    billing
        .queue_history_retirement(
            &harness.server,
            &repository,
            super::super::history_retirement::Request {
                expected_root: latest_root.record().digest().to_owned(),
                keep_last: 1,
            },
        )
        .await
        .unwrap();
    billing
        .capture_retained_payloads(&harness.server, &repository, cancellation)
        .await
        .unwrap();
    let retirement_finished = clock().await;
    let (entered, retired, released, retirement_state, captures_pruned): (
        String,
        String,
        String,
        String,
        bool,
    ) = query_as(
        "SELECT entered_digest,retired_digest,released_digest,state,captures_pruned_at IS NOT NULL
         FROM crab_billing_history_retirements WHERE repository=$1",
    )
    .bind(id)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(retirement_state, "applied");
    assert!(captures_pruned);
    layout
        .store()
        .head(&layout.capsule_source_floor_path())
        .await
        .unwrap();
    let after_retirement = load_root(layout).await.unwrap();
    assert_eq!(after_retirement.record().digest(), released);
    assert!(after_retirement.record().root().gc_fence().is_none());
    let downloaded = harness
        .http
        .get(format!(
            "{}/api/repos/{}/{}/blob?rev=refs%2Fheads%2Fmain&path_hex=61667465722e747874",
            harness.origin, repository.config.owner, repository.config.name,
        ))
        .header(header::COOKIE, &owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(downloaded, "Current write");

    let baseline: Uuid =
        query_scalar("SELECT id FROM crab_billing_payload_baselines WHERE repository=$1")
            .bind(id)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    let applied = billing
        .payload_steps(baseline)
        .await
        .into_iter()
        .filter(|(_, ok)| *ok)
        .map(|(s, _)| (s.source, s.native_sequence))
        .collect::<Vec<_>>();
    assert_eq!(
        applied,
        [
            ("git".into(), 1),
            ("root".into(), 1),
            ("git".into(), 2),
            ("root".into(), 2),
            ("git".into(), 3),
            ("root".into(), 3),
            ("root".into(), 3),
            ("root".into(), 3),
            ("root".into(), 3),
        ]
    );
    let retired_path = layout.capsule_history_segment_path(history[1].hash());
    let reclaimed_bytes = reclaim_retired_history(
        &harness,
        &repository,
        &owner,
        &retired_path,
        qualified_region.is_some(),
    )
    .await;
    let Some(region) = qualified_region else {
        harness.close().await;
        return;
    };

    type GitActivation = (i64, String, Vec<u8>, String, String, i64, i64);
    use crate::cells::billing::publication;
    let mut activations: Vec<GitActivation> = Vec::new();
    let (last, observed) = billing.read::<publication::Position>(id).await.unwrap();
    assert!(observed);
    for sequence in 1..=last {
        let (_, o) = billing
            .read::<publication::Lookup>((id, sequence))
            .await
            .unwrap()
            .unwrap();
        let o = o.unwrap();
        activations.push((
            sequence,
            o.activation,
            o.record,
            o.version.unwrap(),
            o.etag.unwrap(),
            o.modified_ms,
            o.marker_ms,
        ));
    }
    assert_eq!(
        activations
            .iter()
            .map(|receipt| receipt.0)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    for ((_, activation, bytes, version, etag, clock, marker_clock), (before, after)) in
        activations.into_iter().zip([
            (started, first_finished),
            (second_started, second_finished),
            (third_started, third_finished),
        ])
    {
        let payload = versioned_get(
            layout.store(),
            &layout.capsule_transaction_path(&activation),
            &version,
        )
        .await;
        assert_eq!(payload.meta.e_tag.as_deref(), Some(etag.as_str()));
        assert_eq!(payload.meta.last_modified.timestamp_millis(), clock);
        assert_eq!(payload.bytes().await.unwrap().as_ref(), bytes);
        let path = layout.capsule_committed_transaction_path(&activation);
        let marker = layout.store().inner().get(&path).await.unwrap();
        assert_eq!(marker.meta.last_modified.timestamp_millis(), marker_clock);
        assert_eq!(marker.bytes().await.unwrap().as_ref(), bytes);
        assert!(clock <= marker_clock);
        assert_in_window(clock, before, after);
        assert_in_window(marker_clock, before, after);
    }

    let mut versions = std::collections::BTreeSet::new();
    let mut last_clock = 0;
    for (digest, started, finished, recovered, position) in [
        (
            recovered_root.record().digest(),
            recovery_started,
            recovery_finished,
            true,
            1,
        ),
        (
            observed_root.record().digest(),
            observed_started,
            observed_finished,
            false,
            2,
        ),
        (
            latest_root.record().digest(),
            latest_started,
            latest_finished,
            false,
            3,
        ),
        (
            entered.as_str(),
            retirement_started,
            retirement_finished,
            false,
            3,
        ),
        (
            retired.as_str(),
            retirement_started,
            retirement_finished,
            false,
            3,
        ),
        (
            released.as_str(),
            retirement_started,
            retirement_finished,
            false,
            3,
        ),
    ] {
        let receipt = billing
            .read::<Lookup>((target, Find::After(digest.to_owned())))
            .await
            .unwrap()
            .unwrap();
        let bytes = billing
            .root_bytes(id, digest, receipt.proposal.after_size)
            .await
            .unwrap();
        let r = receipt.observation.unwrap();
        let (version, etag, clock) = (
            r.provider_version.unwrap(),
            r.provider_etag.unwrap(),
            r.observed_at_ms,
        );
        let (was_recovered, prepared, observed) =
            (r.recovered, r.prepared.unwrap(), r.observed.unwrap());
        assert_eq!(
            (was_recovered, prepared, observed),
            (recovered, position, position)
        );
        let payload = versioned_get(layout.store(), &layout.capsule_root_path(), &version).await;
        assert_eq!(payload.meta.e_tag.as_deref(), Some(etag.as_str()));
        assert_eq!(payload.meta.last_modified.timestamp_millis(), clock);
        let actual = payload.bytes().await.unwrap();
        assert_eq!(actual.as_ref(), bytes);
        assert_eq!(RootRecord::decode(actual).unwrap().digest(), digest);
        assert!(clock >= last_clock);
        assert!(versions.insert(version));
        last_clock = clock;
        assert_in_window(clock, started, finished);
        if recovered {
            assert!(
                clock < recovery_ack - 1000,
                "recovery time was used for the root commit"
            );
        }
    }

    println!(
        "{}",
        json!({"provider":"aws-s3","region":region,"versioning":"enabled",
        "verified_git_commits":3,"verified_root_commits":versions.len(),"late_root_recovery_verified":true,
        "history_retirement_applied":true,"verified_retired_history_bytes":reclaimed_bytes})
    );
    harness.close().await;
}

async fn reclaim_retired_history(
    harness: &Harness,
    repository: &crate::repository::Repository,
    owner: &str,
    retired_path: &Path,
    versioned: bool,
) -> u64 {
    use crab_coordination::{DEFAULT_GC_FENCE_TTL, GcFenceLease};

    let layout = &repository.layout;
    let store = layout.store();
    let retired = store.head(retired_path).await.unwrap();
    let billing = harness.server.billing.as_ref().unwrap();
    let cancel = &harness.server.cancellation;
    assert!(
        !billing
            .queue_history_sweep(&harness.server, repository, cancel)
            .await
            .unwrap()
    );
    // Age the fixture's capture acknowledgement without changing any of the
    // provider receipts checked below.
    query("UPDATE crab_billing_history_retirements SET captures_pruned_at=clock_timestamp()-interval '2 days'
           WHERE repository=$1 AND captures_pruned_at IS NOT NULL")
        .bind(repository.id).execute(&billing.pool).await.unwrap();
    assert!(
        billing
            .queue_history_sweep(&harness.server, repository, cancel)
            .await
            .unwrap()
    );
    let scheduled: String = query_scalar(
        "SELECT reclamation::text FROM crab_billing_history_retirements WHERE repository=$1 AND reclamation IS NOT NULL",
    ).bind(repository.id).fetch_one(&billing.pool).await.unwrap();
    let scheduled: Value = serde_json::from_str(&scheduled).unwrap();
    let fence: GcFence = serde_json::from_value(scheduled["fence"].clone()).unwrap();
    let interrupted =
        GcFenceLease::acquire_sweep(store.inner(), layout.repo_prefix(), DEFAULT_GC_FENCE_TTL)
            .await
            .unwrap();
    let base = load_root(layout).await.unwrap();
    assert_eq!(scheduled["before"], base.record().digest());
    let observer = super::super::root_transitions::observer(&harness.server, repository)
        .unwrap()
        .unwrap();
    let interrupted_observer = WithoutAcknowledgement(observer.as_ref());
    let fenced = begin_gc_observed(layout, base, fence, Some(&interrupted_observer))
        .await
        .unwrap();
    assert_eq!(scheduled["entered"], fenced.record().digest());
    assert!(matches!(
        super::super::history_retirement::require_idle(&harness.server, repository.id).await,
        Err(crate::app::Error::Conflict)
    ));
    // The replacement cannot use the previous worker's live provider lease.
    // This interruption sent no deletes, so the fixture can drain the lease.
    interrupted.read_retention_time().await.unwrap();
    billing
        .resume_aged_history_sweep_fixture(&harness.server, repository, cancel)
        .await
        .unwrap();
    assert!(store.head(retired_path).await.is_ok());
    interrupted.release().await.unwrap();
    billing
        .resume_aged_history_sweep_fixture(&harness.server, repository, cancel)
        .await
        .unwrap();
    let complete: bool = query_scalar(
        "SELECT reclaimed_at IS NOT NULL AND reclamation IS NULL
         FROM crab_billing_history_retirements WHERE repository=$1",
    )
    .bind(repository.id)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert!(complete);
    assert!(matches!(
        store.head(retired_path).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    if versioned {
        let preserved =
            versioned_get(store, retired_path, retired.version.as_deref().unwrap()).await;
        assert_eq!(preserved.meta.size, retired.size);
    }
    billing
        .capture_retained_payloads(&harness.server, repository, cancel)
        .await
        .unwrap();
    let released = load_root(layout).await.unwrap();
    assert_eq!(scheduled["released"], released.record().digest());
    assert!(released.record().root().gc_fence().is_none());
    super::super::history_retirement::require_idle(&harness.server, repository.id)
        .await
        .unwrap();
    let downloaded = harness
        .http
        .get(format!(
            "{}/api/repos/{}/{}/blob?rev=refs%2Fheads%2Fmain&path_hex=6265666f72652e747874",
            harness.origin, repository.config.owner, repository.config.name,
        ))
        .header(header::COOKIE, owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(downloaded, "Earlier write");
    retired.size
}

struct WithoutAcknowledgement<'a>(&'a dyn RootTransitionObserver);

impl RootTransitionObserver for WithoutAcknowledgement<'_> {
    fn prepare<'a>(
        &'a self,
        before: &'a RootSnapshot,
        candidate: &'a RootRecord,
    ) -> Pin<Box<dyn Future<Output = crab_write::Result<()>> + Send + 'a>> {
        self.0.prepare(before, candidate)
    }

    fn committed<'a>(
        &'a self,
        _: &'a RootSnapshot,
        _: &'a RootSnapshot,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

pub(super) async fn versioned_get(
    store: &crab_storage::Store,
    path: &Path,
    version: &str,
) -> object_store::GetResult {
    assert!(!version.is_empty() && version != "null");
    let result = store
        .inner()
        .get_opts(
            path,
            GetOptions {
                version: Some(version.to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(result.meta.version.as_deref(), Some(version));
    result
}

pub(super) async fn sample_clock(root: &StorageRoot, provider: bool) -> i64 {
    if !provider {
        return (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
            .try_into()
            .unwrap();
    }
    // An independent single-part write brackets the change on the provider's
    // clock. The runner's wall clock can drift across S3's second boundary.
    let probe = root.path(".crab/qualification/billing-clock");
    root.store
        .put_overwrite(&probe, Bytes::new())
        .await
        .unwrap();
    root.store
        .head(&probe)
        .await
        .unwrap()
        .last_modified
        .timestamp_millis()
}

pub(super) fn assert_in_window(clock: i64, before: i64, after: i64) {
    assert!(
        (before - 1000..=after + 1000).contains(&clock),
        "provider clock {clock} outside {before}..{after}"
    );
}
