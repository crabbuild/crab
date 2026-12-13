use super::*;

#[test]
fn setup_retains_credentials_and_recreates_client_exports() {
    let directory = tempfile::tempdir().unwrap();
    let first = prepare(directory.path(), "backing-bucket").unwrap();
    let client_path = directory.path().join("client.env");
    let client = fs::read(&client_path).unwrap();
    fs::remove_file(&client_path).unwrap();
    let second = prepare(directory.path(), "backing-bucket").unwrap();
    assert!(
        first.credentials[0].access_key == second.credentials[0].access_key
            && fs::read(client_path).unwrap() == client
    );
}

#[test]
fn setup_uses_canonical_config_and_authentication() {
    let directory = tempfile::tempdir().unwrap();
    prepare(directory.path(), "backing-bucket").unwrap();
    let config = Config::read(&directory.path().join("gateway.toml")).unwrap();
    crate::auth::GatewayAuth::load(&config).unwrap();
    assert!(
        config.repositories[0].name == "repository"
            && config.repositories[0].prefix == "repositories/default"
            && config.repositories[0].bucket == "backing-bucket"
            && config.management_listen.ip().is_loopback()
    );
}

#[test]
fn setup_rejects_retargeting_existing_state() {
    let directory = tempfile::tempdir().unwrap();
    prepare(directory.path(), "first-bucket").unwrap();
    assert!(prepare(directory.path(), "other-bucket").is_err());
}

#[test]
fn concurrent_setups_bind_one_bucket() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let barrier = &std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = ["first-bucket", "other-bucket"]
            .into_iter()
            .map(|bucket| {
                scope.spawn(move || {
                    barrier.wait();
                    prepare(directory, bucket)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap().is_ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        results.into_iter().filter(|succeeded| *succeeded).count(),
        1
    );
}

#[cfg(unix)]
#[test]
fn setup_keeps_generated_files_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    prepare(directory.path(), "backing-bucket").unwrap();
    for name in ["secret-key", "gateway.toml", "client.env"] {
        let mode = fs::metadata(directory.path().join(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}
