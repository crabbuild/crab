use super::{Bucket, Host, ShutdownMode, Uuid};
use crate::{
    cells::repository::git_publication::{self as cell, Decision},
    git::receive::{fence, hold_activation_commit},
    storage_root::StorageRoot,
};
use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
use crab_write::capsule_protocol::{
    coordinate_prepared_publication, materialize_coordinated_publication, open_root,
    prepare_publication,
};
use tokio_util::sync::CancellationToken;

/// Hold the writer admission a publication scope lends to its decision.
async fn writer_leases(
    repo: &crate::repository::Repository,
) -> crab_remote::publication::PublicationLeases {
    crab_remote::publication::acquire_leases(
        &repo.store,
        &repo.layout,
        std::iter::empty(),
        crab_remote::publication::LeaseOptions::renewing(std::time::Duration::from_secs(30)),
        &CancellationToken::new(),
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn git_publication_decisions_survive_handoff_and_reject_displaced_epoch() {
    let local = tempfile::tempdir().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("cellar.sqlite")).unwrap();
    let buckets = (bucket.clone(), bucket);
    let files = crate::tests::tls::IdentityFiles::generate();
    let durability = crate::CellDurabilityMode::Object;
    let (store, provider) = hold_activation_commit();
    let root = StorageRoot::memory(store, "git-publication-handoff");
    let first = Host::start_with_catalog(
        local.path(),
        "publishing-owner",
        &files,
        buckets.clone(),
        durability,
        Some(root.clone()),
        None,
    )
    .await;
    let server = first.server.as_ref().unwrap();
    let catalog = server.catalog().unwrap();
    let mut fixtures = Vec::new();
    for ref_count in [1, 2, 3, 4] {
        let name = format!("publication-{ref_count}");
        let record = catalog
            .create_repository(
                "team".into(),
                name.clone(),
                format!("team/{name}"),
                "main".into(),
                String::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        catalog.initialize_repository(record.id).await.unwrap();
        server
            .install_catalog(catalog.load().await.unwrap().0)
            .await
            .unwrap();
        let repo = server.repositories.by_id(record.id).unwrap();
        let base = open_root(&repo.layout).await.unwrap();
        let epoch = first
            .cells
            .client
            .repository_owner(repo.id)
            .await
            .unwrap()
            .epoch;
        let edits = (0..ref_count)
            .map(|index| {
                CapsuleRefEdit::new(
                    format!("refs/heads/branch-{index}"),
                    None,
                    Some(format!("{:040x}", index + 1)),
                    None,
                )
            })
            .collect();
        let plan = blake3::hash(Uuid::now_v7().as_bytes()).to_hex().to_string();
        let transaction =
            CapsuleTransaction::for_plan_attempt(base.record().digest(), &plan, edits).unwrap();
        let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
        let prepared = prepare_publication(&repo.layout, base, &transaction, capsule)
            .await
            .unwrap();
        let fence = fence::Fence::start(server, None, &repo, &CancellationToken::new())
            .await
            .unwrap()
            .unwrap();
        let leases = writer_leases(&repo).await;
        assert!(
            fence.authorizer(server, &repo, &leases.gc_writers())(
                prepared.coordinated_publication().unwrap()
            )
            .await
            .unwrap()
        );
        // Only the pin, not writer admission, may hold GC after the decision.
        leases.release().await;
        let mut decision = first
            .cells
            .client
            .query::<cell::Get>(repo.id, None, ())
            .await
            .unwrap()
            .output
            .unwrap();
        assert!(matches!(
            crab_coordination::GcFenceLease::acquire_sweep(
                repo.store.inner(),
                repo.layout.repo_prefix(),
                std::time::Duration::from_secs(30),
            )
            .await,
            Err(crab_coordination::CoordinationError::Configuration { .. })
        ));
        // Exercise loss before provider writes, after materialization, and
        // while the provider holds a visibility CAS from the displaced owner.
        let delayed = if ref_count == 1 {
            None
        } else {
            let prepared = coordinate_prepared_publication(&repo.layout, prepared)
                .await
                .unwrap();
            if ref_count != 3 {
                materialize_coordinated_publication(&repo.layout, prepared)
                    .await
                    .unwrap();
                None
            } else {
                provider.arm();
                let layout = repo.layout.clone();
                let request = tokio::spawn(async move {
                    materialize_coordinated_publication(&layout, prepared).await
                });
                provider.reached().await;
                Some(request)
            }
        };
        if ref_count == 4 {
            fence.finished(server, &repo).await;
            let retarget = fence::Fence::start(server, None, &repo, &CancellationToken::new())
                .await
                .unwrap()
                .unwrap();
            let head = cell::Head {
                expected: "refs/heads/main".into(),
                branch: transaction.edits()[0].ref_name().to_owned(),
                oid: transaction.edits()[0].new_oid().unwrap().to_owned(),
            };
            let leases = writer_leases(&repo).await;
            assert!(
                retarget
                    .decide(
                        server,
                        &repo,
                        &leases.gc_writers(),
                        cell::Update::Head(head)
                    )
                    .await
                    .unwrap()
            );
            leases.release().await;
            decision = first
                .cells
                .client
                .query::<cell::Get>(repo.id, None, ())
                .await
                .unwrap()
                .output
                .unwrap();
        }
        fixtures.push((repo.id, epoch, decision, transaction, plan, delayed));
    }
    let second = Host::start_with_catalog(
        local.path(),
        "replacement-owner",
        &files,
        buckets,
        durability,
        Some(root),
        None,
    )
    .await;
    let replica = second.server.as_ref().unwrap();
    let remote = replica.repositories.by_id(fixtures[0].0).unwrap();
    assert!(
        fence::Fence::start(replica, None, &remote, &CancellationToken::new())
            .await
            .is_err()
    );
    first.stop(ShutdownMode::Handoff).await;
    let server = second.server.as_ref().unwrap();
    for (repository, epoch, decision, transaction, plan, delayed) in fixtures {
        let repo = server.repositories.by_id(repository).unwrap();
        let client = &second.cells.client;
        let owner = client.repository_owner(repository).await.unwrap();
        assert_ne!(owner.epoch, epoch);
        assert_eq!(owner.node.name, "replacement-owner");
        let stale = Decision {
            attempt: Uuid::now_v7(),
            ..decision.clone()
        };
        assert!(
            !client
                .command::<cell::Decide>(
                    repository,
                    crate::app::mutation_identity().unwrap(),
                    stale.clone(),
                )
                .await
                .unwrap()
                .output
        );
        client
            .command::<cell::Finish>(
                repository,
                crate::app::mutation_identity().unwrap(),
                cell::Completion::PinsRetired(stale.attempt),
            )
            .await
            .unwrap();
        assert_eq!(
            client
                .query::<cell::Get>(repository, None, ())
                .await
                .unwrap()
                .output,
            Some(decision.clone())
        );
        fence::recover(server, &repo, &CancellationToken::new())
            .await
            .unwrap();
        if let Some(delayed) = delayed {
            provider.resume();
            assert!(delayed.await.unwrap().is_err());
        }
        fence::recover(server, &repo, &CancellationToken::new())
            .await
            .unwrap();
        crab_coordination::GcFenceLease::acquire_sweep(
            repo.store.inner(),
            repo.layout.repo_prefix(),
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap()
        .release()
        .await
        .unwrap();
        assert!(
            client
                .query::<cell::Get>(repository, None, ())
                .await
                .unwrap()
                .output
                .is_none()
        );
        let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
            &repo.store,
            &repo.layout,
            &plan,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(receipt.transaction(), &transaction);
        for edit in transaction.edits() {
            assert_eq!(
                repo.ref_oid(edit.ref_name()).await.unwrap().as_deref(),
                edit.new_oid()
            );
        }
        if let cell::Update::Head(change) = decision.update {
            assert_eq!(repo.open_ref_view().await.unwrap().head(), change.branch);
        }
    }
    second.stop(ShutdownMode::Preserve).await;
}
