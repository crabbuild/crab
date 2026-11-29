use super::*;

#[test]
fn configured_client_import_preserves_an_unmounted_relative_secret_reference() {
    let mut auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new())));
    let relative = std::path::PathBuf::from(format!("unmounted-client-{}", uuid::Uuid::now_v7()));
    assert!(!relative.exists());
    auth.config.client_secret_file = Some(relative.clone());
    let client = auth.configured_client_for_import().unwrap();
    let connections::ClientConfig::Oidc {
        client_secret_file: Some(reference),
        ..
    } = client
    else {
        panic!("OIDC reference was not preserved")
    };
    assert_eq!(reference, std::env::current_dir().unwrap().join(relative));
}
