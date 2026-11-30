use super::*;

#[tokio::test]
async fn configured_client_import_preserves_an_unmounted_relative_secret_reference() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let mut config = f.auth.config.clone();
    let relative = std::path::PathBuf::from(format!("unmounted-client-{}", uuid::Uuid::now_v7()));
    assert!(!relative.exists());
    config.client_secret_file = Some(relative.clone());
    let root = crate::storage_root::StorageRoot::memory(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "reference-test",
    );
    let auth = Authentication::new(config, &root, f.runtime.client.clone())
        .await
        .unwrap();
    let client = auth.original_client().clone();
    let connections::ClientConfig::Oidc {
        client_secret_file: Some(reference),
        ..
    } = client
    else {
        panic!("OIDC reference was not preserved")
    };
    assert_eq!(reference, std::env::current_dir().unwrap().join(relative));
    f.close().await;
}
