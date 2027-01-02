//! A disposable Fleet on RustFS. Only the crash test exchanges a frame
//! through fixture files so it can stop precisely after claim adoption.
use super::*;
use crate::{
    server::peer_e2e_tests::{Host, named_buckets},
    storage_root::StorageRoot,
    tests::{http::rustfs_bucket, tls::IdentityFiles},
};
use cellule::sdk::ShutdownMode;
use std::path::{Path, PathBuf};
use tokio::process::Command;
use uuid::Uuid;

async fn host(directory: &Path, name: &str, tls: &IdentityFiles, id: Uuid, prefix: &str) -> Host {
    let (bucket, _) = rustfs_bucket("pack-worker");
    let store = Store::new(Arc::new(object_store::prefix::PrefixStore::new(
        Arc::clone(bucket.inner()),
        prefix.to_owned(),
    )));
    Host::start_with_catalog(
        directory,
        name,
        tls,
        named_buckets(id)(),
        crate::CellDurabilityMode::Fleet,
        Some(StorageRoot::memory(store, "pack-worker")),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "child of the retained Git assembly qualification"]
async fn issuer_process() {
    let Some(directory) = std::env::var_os("CRAB_TEST_ASSEMBLY_DIR") else {
        return;
    };
    let directory = PathBuf::from(directory);
    let tls = PathBuf::from(std::env::var_os("CRAB_TEST_ASSEMBLY_TLS").unwrap());
    let mut files = IdentityFiles::generate();
    files.ca = tls.join("ca.crt");
    files.certificate = tls.join("peer.crt");
    files.private_key = tls.join("peer.key");
    let id = std::env::var("CRAB_TEST_ASSEMBLY_RUN")
        .unwrap()
        .parse()
        .unwrap();
    let prefix = std::env::var("CRAB_TEST_ASSEMBLY_PREFIX").unwrap();
    let issuer = host(&directory, "pack-issuer", &files, id, &prefix).await;
    let record = issuer.create_repository("retained").await;
    let server = issuer.server.as_ref().unwrap();
    let entry = server.repositories.by_id(record.id).unwrap();
    let proof = server
        .cells()
        .unwrap()
        .repository_owner(entry.id)
        .await
        .unwrap();
    let access = Access::Owner {
        repository: entry.id,
        epoch: proof.epoch,
    };
    let objects = publish(&entry.layout).await;
    let view = open(&entry.layout).await;
    let job = prepare(&entry, access, &view, objects).await;
    if directory.join("dispatch").exists() {
        tokio::fs::write(directory.join("ready"), []).await.unwrap();
        let fleet = server.iceberg.fleet.as_ref().unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            while fleet.peers().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap();
        let frame = issue(server, &entry, access, &view, job, None)
            .await
            .unwrap()
            .unwrap();
        let cancel = CancellationToken::new();
        let target = crate::git::dispatch::target(server, &cancel)
            .await
            .unwrap()
            .unwrap();
        let Outcome::Verified(pack) =
            crate::git::dispatch::offer(server, &target, &frame, None, &cancel)
                .await
                .unwrap()
        else {
            panic!("a peer must complete this job")
        };
        // A local fallback cannot satisfy this gate. The remote worker must
        // have consumed the claim and returned a Git-installable pack.
        assert!(worker(server, frame, &cancel).await.is_err());
        let index = Command::new("git")
            .arg("index-pack")
            .arg("--strict")
            .arg("-o")
            .arg(directory.join("verified.idx"))
            .arg(pack.path())
            .current_dir(&directory)
            .output()
            .await
            .unwrap();
        assert!(
            index.status.success(),
            "{}",
            String::from_utf8_lossy(&index.stderr)
        );
        drop(pack);
        verify_owner(server, &entry, access).await.unwrap();
        tokio::fs::write(directory.join("verified"), [])
            .await
            .unwrap();
        issuer.stop(ShutdownMode::Preserve).await;
        return;
    }
    let frame = issue(server, &entry, access, &view, job, None)
        .await
        .unwrap()
        .unwrap();
    tokio::fs::write(directory.join("frame"), frame.bytes)
        .await
        .unwrap();
    tokio::fs::write(directory.join("digest"), frame.expected.as_bytes())
        .await
        .unwrap();
    tokio::fs::rename(directory.join("digest"), directory.join("ready"))
        .await
        .unwrap();
    // No graceful shutdown. The parent kills this process only after adoption.
    tokio::time::sleep(Duration::from_secs(180)).await;
    panic!("worker never adopted the issuer's claim");
}

async fn start_pair(directory: &Path, files: &IdentityFiles) -> (tokio::process::Child, Host) {
    let id = Uuid::now_v7();
    let (_, prefix) = rustfs_bucket("pack-worker");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "git::retention::tests::process::issuer_process",
            "--nocapture",
        ])
        .env("CRAB_TEST_ASSEMBLY_DIR", directory)
        .env("CRAB_TEST_ASSEMBLY_TLS", files.ca.parent().unwrap())
        .env("CRAB_TEST_ASSEMBLY_RUN", id.to_string())
        .env("CRAB_TEST_ASSEMBLY_PREFIX", &prefix)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let ready = directory.join("ready");
    tokio::time::timeout(Duration::from_secs(60), async {
        while !ready.exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "issuer exited before dispatch"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let peer = host(directory, "pack-worker", files, id, &prefix).await;
    (child, peer)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an isolated RustFS test bucket and CRAB_HTTP_CELL_TEST_* settings"]
async fn rustfs_peer_executes_an_owner_job_over_mutual_tls() {
    let directory = tempfile::tempdir().unwrap();
    let files = IdentityFiles::generate();
    tokio::fs::write(directory.path().join("dispatch"), [])
        .await
        .unwrap();
    let (mut child, peer) = start_pair(directory.path(), &files).await;
    let status = tokio::time::timeout(Duration::from_secs(180), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success() && directory.path().join("verified").exists());
    let server = peer.server.as_ref().unwrap();
    assert_eq!(
        server.transfer_admission.available_permits(),
        server.transfer_admission.local_capacity()
    );
    server.content_retention.shutdown().await.unwrap();
    peer.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an isolated RustFS test bucket and CRAB_HTTP_CELL_TEST_* settings"]
async fn rustfs_worker_keeps_sources_but_rejects_output_after_issuer_death() {
    let directory = tempfile::tempdir().unwrap();
    let files = IdentityFiles::generate();
    let (mut child, peer) = start_pair(directory.path(), &files).await;
    let ready = directory.path().join("ready");
    let bytes = tokio::fs::read(directory.path().join("frame"))
        .await
        .unwrap();
    let expected =
        blake3::Hash::from_bytes(tokio::fs::read(ready).await.unwrap().try_into().unwrap());
    let snapshot = Frame { bytes, expected }.decode().unwrap();
    let header = &snapshot.header;
    let server = peer.server.as_ref().unwrap();
    let entry = server
        .repositories
        .by_id(header.binding.repository)
        .unwrap();
    verify_issuer(server, &entry, header).await.unwrap();
    assert!(!server.owns_repository(&header.issuer));
    let layout = &entry.layout;
    let retained = adopt(&server.content_retention, layout, &header.claim)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let path = run_pinned(&retained, &cancel, async |stop| {
        child.kill().await.unwrap();
        let client = server.cells().unwrap();
        tokio::time::timeout(Duration::from_secs(75), async {
            loop {
                if let Ok(proof) = client.repository_owner(entry.id).await
                    && proof.epoch != header.issuer.epoch
                    && server.owns_repository(&proof)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap();

        // Maintenance uses the new owner's view. The worker must still open
        // the earlier run from the frame after the checkpoint replaces it.
        let before = open(layout).await;
        let path = layout.capsule_path(before.capsule_run_pointers()[0].hash());
        repack(layout, &stop).await;
        assert!(
            !before
                .git_capture_is_current(layout, MAX_HEADS)
                .await
                .unwrap()
        );
        assert!(!collectible(layout, &path).await);
        let pack = generate(server, &entry, &snapshot, &stop).await?;
        assert_eq!(
            pack.object_count() as usize,
            snapshot.selection.objects.len()
        );
        assert!(matches!(
            verify_issuer(server, &entry, header).await,
            Err(GitError::Busy)
        ));
        Ok(path)
    })
    .await
    .unwrap();
    drop(retained);
    server.content_retention.shutdown().await.unwrap();
    assert!(collectible(layout, &path).await);
    peer.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_refusal_keeps_local_admission_and_disconnect_drains_storage() {
    use crate::{git::dispatch, tests::requests::Requests};
    use cellule::bucket::Bucket;

    let directory = tempfile::tempdir().unwrap();
    let files = IdentityFiles::generate();
    let bucket = Bucket::open_dev(&directory.path().join("nodes.sqlite")).unwrap();
    let start = async |name: &str, store| {
        Host::start_with_catalog(
            directory.path(),
            name,
            &files,
            (bucket.clone(), bucket.clone()),
            crate::CellDurabilityMode::Bucket,
            Some(StorageRoot::memory(store, "assembly")),
        )
        .await
    };
    let requests = Arc::new(Requests::default());
    let owner_reads = requests.peer();
    let issuer = start("issuer", Store::new(owner_reads.clone())).await;
    let record = issuer.create_repository("retained").await;
    let server = issuer.server.as_ref().unwrap();
    let entry = server.repositories.by_id(record.id).unwrap();
    let proof = server
        .cells()
        .unwrap()
        .repository_owner(record.id)
        .await
        .unwrap();
    let access = Access::Owner {
        repository: record.id,
        epoch: proof.epoch,
    };
    let objects = publish(&entry.layout).await;
    let view = open(&entry.layout).await;
    let count = objects.len() as u32;
    let smaller = prepare(&entry, access, &view, objects[1..].to_vec()).await;
    let job = prepare(&entry, access, &view, objects).await;
    let peer = start("worker", Store::new(requests.clone())).await;
    let worker_server = peer.server.as_ref().unwrap();
    let fleet = server.iceberg.fleet.as_ref().unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while fleet.peers().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();

    let transfers = &worker_server.transfer_admission;
    let capacity = transfers.local_capacity();
    let full = transfers.local.try_acquire_many(capacity as u32).unwrap();
    let frame = issue(server, &entry, access, &view, job.clone(), None)
        .await
        .unwrap()
        .unwrap();
    let cancel = CancellationToken::new();
    let target = dispatch::target(server, &cancel).await.unwrap().unwrap();
    assert!(matches!(
        dispatch::offer(server, &target, &frame, None, &cancel)
            .await
            .unwrap(),
        Outcome::Local
    ));
    drop(full);
    // Leave the owner's object cache cold until after the remote success.
    let declined = frame;

    let frame = issue(server, &entry, access, &view, job.clone(), None)
        .await
        .unwrap()
        .unwrap();
    let before = worker_server.local_staging.available_bytes();
    requests.take();
    requests.hold_reads("v2/capsules/");
    let disconnect = async {
        tokio::time::timeout(
            Duration::from_secs(10),
            requests.arrival("GET", "v2/capsules/"),
        )
        .await
        .unwrap();
        assert!(transfers.available_permits() < capacity);
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(
        dispatch::offer(server, &target, &frame, None, &cancel),
        disconnect
    );
    assert!(matches!(result, Err(GitError::Cancelled)));
    requests.release();
    tokio::time::timeout(Duration::from_secs(10), async {
        while transfers.available_permits() != capacity
            || worker_server.local_staging.available_bytes() != before
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    let run = entry
        .layout
        .capsule_path(view.capsule_run_pointers()[0].hash());
    let read_run = |reads: &[(&str, String)]| {
        reads
            .iter()
            .any(|(verb, path)| *verb == "GET" && path.ends_with(run.as_ref()))
    };
    owner_reads.take();
    // Race two selections while the first worker is still reading the source.
    // They must create one claim but verify two different packs.
    requests.take();
    requests.hold_reads("v2/capsules/");
    let release = async {
        tokio::time::timeout(
            Duration::from_secs(10),
            requests.arrival("GET", "v2/capsules/"),
        )
        .await
        .unwrap();
        requests.release();
    };
    let (full, partial, ()) = tokio::join!(
        execute(server, &entry, access, &view, job.clone(), &cancel),
        execute(server, &entry, access, &view, smaller, &cancel),
        release,
    );
    assert_eq!(full.unwrap().unwrap().object_count(), count);
    assert_eq!(partial.unwrap().unwrap().object_count(), count - 1);
    let reads = owner_reads.take();
    assert!(
        !read_run(&reads),
        "owner read the source pack during remote assembly"
    );
    assert_eq!(
        reads
            .iter()
            .filter(|(verb, path)| {
                *verb == "PUT" && path.contains("/v2/readers/") && path.ends_with("/claim")
            })
            .count(),
        1
    );
    let report = server.metrics.render(Default::default());
    assert!(
        report
            .lines()
            .any(|line| line == r#"crab_git_assembly_events_total{event="completed_remote"} 2"#)
    );
    assert!(
        report
            .lines()
            .any(|line| line == r#"crab_git_assembly_events_total{event="rebuilt_local"} 0"#)
    );
    // Another authenticated job can borrow this worker's live lease, but
    // must not adopt the same provider revision again, even after eviction.
    let hint = server
        .pack_dispatch
        .registration(job.binding, &target, None, &cancel)
        .await
        .unwrap()
        .0
        .unwrap();
    let mut other_epoch = job.binding;
    other_epoch.epoch += 1;
    assert!(
        server
            .pack_dispatch
            .registration(other_epoch, &target, None, &cancel)
            .await
            .unwrap()
            .0
            .is_none()
    );
    let offer = async || {
        issue(
            server,
            &entry,
            access,
            &view,
            job.clone(),
            Some(hint.clone()),
        )
        .await
        .unwrap()
        .unwrap()
    };
    requests.take();
    owner_reads.take();
    let second = offer().await;
    let third = offer().await;
    assert_ne!(second.expected, third.expected);
    assert!(matches!(
        dispatch::offer(server, &target, &second, None, &cancel)
            .await
            .unwrap(),
        Outcome::Verified(_)
    ));
    assert!(worker(server, second, &cancel).await.is_err());
    for (verb, path) in owner_reads.take().into_iter().chain(requests.take()) {
        assert!(
            !(verb == "PUT" && path.contains("/v2/readers/")),
            "unexpected registration"
        );
    }
    let mut wrong = hint.clone();
    wrong.owner = blake3::hash(b"absent").to_hex().to_string();
    let missing = issue(server, &entry, access, &view, job.clone(), Some(wrong))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        dispatch::offer(server, &target, &missing, None, &cancel)
            .await
            .unwrap(),
        Outcome::Miss
    ));
    // The unconfirmed job still allows local adoption. This positive
    // control also proves the recorder would see an owner rebuild.
    drop(worker(server, declined, &cancel).await.unwrap());
    assert!(read_run(&owner_reads.take()));
    worker_server.content_retention.shutdown().await.unwrap();
    peer.stop(ShutdownMode::Preserve).await;
    issuer.stop(ShutdownMode::Preserve).await;
}
