//! Independent serving processes against one disposable Fleet and repository.
use super::*;
use crate::tests::{
    http::{Harness, rustfs_bucket},
    tls::IdentityFiles,
};
use crab_storage::Store;
use tokio::{process::Command, sync::oneshot};

fn store(bucket: &Store, prefix: String) -> Store {
    Store::new(Arc::new(object_store::prefix::PrefixStore::new(
        Arc::clone(bucket.inner()),
        prefix,
    )))
}

pub(crate) async fn run(
    test: impl AsyncFnOnce(Harness, Vec<String>, oneshot::Sender<oneshot::Sender<()>>),
) {
    let local = tempfile::tempdir().unwrap();
    let (bucket, prefix) = rustfs_bucket("lance-hosts");
    let files = IdentityFiles::generate();
    let id = Uuid::now_v7();
    let first = Host::start(
        local.path(),
        "lance-owner",
        &files,
        named_buckets(id)(),
        crate::CellDurabilityMode::Fleet,
    )
    .await;
    let fleet = crate::iceberg::scheduler::Fleet::new(
        first.cells.fleet.clone(),
        first.cells.owner.clone(),
        first.transport.stream_http.clone(),
    );
    let h = Harness::with_query_fleet(
        first.cells.client.clone(),
        fleet,
        store(&bucket, prefix.clone()),
        None,
    )
    .await;
    let repo = h.server.repositories.values()[0].id;
    let mut peers = Vec::new();
    let mut origins = Vec::new();
    for i in 0..2 {
        let ready = local.path().join(format!("ready-{i}"));
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "server::peer_e2e_tests::lance_fleet::replica_process",
                "--nocapture",
            ])
            .env("CRAB_TEST_LANCE_ISSUER", &h.provider.issuer)
            .env("CRAB_TEST_LANCE_READY", &ready)
            .env("CRAB_TEST_LANCE_PREFIX", &prefix)
            .env("CRAB_TEST_LANCE_RUN", id.to_string())
            .env("CRAB_TEST_LANCE_TLS", files.ca.parent().unwrap())
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            while !ready.exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "replica exited before readiness"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        origins.push(std::fs::read_to_string(ready).unwrap());
        peers.push(child);
    }
    let (trigger, receive) = oneshot::channel::<oneshot::Sender<()>>();
    let lose_owner = async {
        if let Ok(done) = receive.await {
            let owner = first.cells.client.repository_owner(repo).await.unwrap();
            assert_eq!(owner.node, first.cells.owner);
            first.crash().await;
            done.send(()).unwrap();
        } else {
            first.stop(ShutdownMode::Preserve).await;
        }
    };
    tokio::join!(test(h, origins, trigger), lose_owner);
    for mut peer in peers {
        drop(peer.stdin.take());
        assert!(
            tokio::time::timeout(Duration::from_secs(60), peer.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "child of the Lance owner-loss qualification"]
async fn replica_process() {
    let Ok(ready) = std::env::var("CRAB_TEST_LANCE_READY") else {
        return;
    };
    let ready = std::path::PathBuf::from(ready);
    let id = std::env::var("CRAB_TEST_LANCE_RUN")
        .unwrap()
        .parse()
        .unwrap();
    let prefix = std::env::var("CRAB_TEST_LANCE_PREFIX").unwrap();
    let (bucket, _) = rustfs_bucket("lance-hosts");
    let root = crate::storage_root::StorageRoot::memory(store(&bucket, prefix), "query-fleet");
    let tls = std::path::PathBuf::from(std::env::var_os("CRAB_TEST_LANCE_TLS").unwrap());
    let mut files = IdentityFiles::generate();
    files.ca = tls.join("ca.crt");
    files.certificate = tls.join("peer.crt");
    files.private_key = tls.join("peer.key");
    let local = tempfile::tempdir().unwrap();
    let name = format!("lance-peer-{}", std::process::id());
    let host = Host::configured(
        local.path(),
        &name,
        &files,
        named_buckets(id)(),
        crate::CellDurabilityMode::Fleet,
        Some((root, None)),
        HostOptions {
            external_fixture: true,
            ..Default::default()
        },
    )
    .await;
    let pending = ready.with_extension("tmp");
    std::fs::write(&pending, &host.origin).unwrap();
    std::fs::rename(pending, ready).unwrap();
    tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new()))
        .await
        .unwrap()
        .unwrap();
    host.stop(ShutdownMode::Preserve).await;
}
