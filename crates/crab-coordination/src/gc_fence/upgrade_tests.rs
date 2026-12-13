use super::*;
use object_store::{ObjectStoreExt, memory::InMemory};

fn retired(version: u32) -> serde_json::Value {
    let mut value = serde_json::json!({ "schema_version":version, "epoch":12, "writer_epoch":8, "writers":[], "sweep":null, "quarantine":[], "quarantine_block_until_backend":null });
    if version == 2 {
        value["incarnation"] = uuid::Uuid::now_v7().to_string().into();
    }
    value
}

#[tokio::test]
async fn migration_is_explicit_idempotent_and_preserves_writer_history() {
    for version in [1, 2] {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let path = gc_fence_path("repo").unwrap();
        let old = retired(version);
        let body = encode(&path, &old).unwrap();
        store
            .put(&Path::from(path.as_str()), body.clone().into())
            .await
            .unwrap();
        assert!(
            GcFenceLease::acquire_writer(&store, "repo", Duration::from_secs(30))
                .await
                .is_err()
        );
        assert!(!upgrade_gc_fence(&store, "repo", false).await.unwrap());
        assert_eq!(
            store
                .get(&Path::from(path.as_str()))
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap(),
            body
        );
        assert!(upgrade_gc_fence(&store, "repo", true).await.unwrap());
        let (control, _) = load_control(&store, &path).await.unwrap();
        if version == 2 {
            assert_eq!(control.incarnation, old["incarnation"].as_str().unwrap());
        }
        assert_eq!((control.epoch, control.writer_epoch), (4, 8));
        assert!(!upgrade_gc_fence(&store, "repo", true).await.unwrap());
        let sweep = GcFenceLease::acquire_sweep(&store, "repo", Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(sweep.writer_epoch().unwrap().epoch, 8);
        sweep.release().await.unwrap();
        let writer = GcFenceLease::acquire_writer(&store, "repo", Duration::from_secs(30))
            .await
            .unwrap();
        writer.release().await.unwrap();
        let sweep = GcFenceLease::acquire_sweep(&store, "repo", Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(sweep.writer_epoch().unwrap().epoch, 10);
        sweep.release().await.unwrap();
    }
}

#[tokio::test]
async fn migration_refuses_uncertain_or_malformed_state_without_writes() {
    for version in [1, 2] {
        for (key, value) in [
            (
                "writers",
                serde_json::json!([{"holder":"old", "expires_at_backend":1, "lease_secs":30}]),
            ),
            (
                "sweep",
                serde_json::json!({"holder":"old", "expires_at_backend":1, "lease_secs":30}),
            ),
            ("quarantine", serde_json::json!([{"holder":"old"}])),
            ("quarantine_block_until_backend", 2.into()),
            ("writer_epoch", u64::MAX.into()),
            ("schema_version", 99.into()),
            ("unexpected", true.into()),
        ] {
            let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
            let path = gc_fence_path("repo").unwrap();
            let mut old = retired(version);
            old[key] = value;
            let body = encode(&path, &old).unwrap();
            store
                .put(&Path::from(path.as_str()), body.clone().into())
                .await
                .unwrap();
            assert!(
                upgrade_gc_fence(&store, "repo", true).await.is_err(),
                "{version}:{key}"
            );
            assert_eq!(
                store
                    .get(&Path::from(path.as_str()))
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap(),
                body
            );
        }
    }
}
