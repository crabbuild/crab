use super::*;

#[test]
fn setup_refreshes_object_config_without_changing_peer_identity() {
    let directory = tempfile::tempdir().unwrap();
    prepare(directory.path(), "first-bucket", "eu-central-1").unwrap();
    let identity = fs::read(directory.path().join("peer/peer.key")).unwrap();
    let path = directory.path().join("server.toml");
    let generated = fs::read_to_string(&path).unwrap();
    let previous = generated.replace(r#"durability = "bucket""#, r#"durability = "object""#);
    assert_ne!(previous, generated);
    fs::write(&path, previous).unwrap();
    prepare(directory.path(), "first-bucket", "eu-central-1").unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), generated);
    assert_eq!(
        fs::read(directory.path().join("peer/peer.key")).unwrap(),
        identity
    );
}

#[test]
fn setup_rejects_retargeting_its_state_volume() {
    let directory = tempfile::tempdir().unwrap();
    prepare(directory.path(), "first-bucket", "eu-central-1").unwrap();
    assert!(prepare(directory.path(), "other-bucket", "eu-central-1").is_err());
}

#[test]
fn setup_fails_closed_on_partial_identity() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("peer")).unwrap();
    assert!(prepare(directory.path(), "test-bucket", "us-east-1").is_err());
}

#[test]
fn bucket_names_cannot_inject_configuration_or_urls() {
    for name in [
        "bad/bucket",
        "bad\"bucket",
        "bad\nbucket",
        "a..b",
        "UPPER",
        "ab",
    ] {
        assert!(validate_bucket(name).is_err(), "{name:?}");
    }
}

#[test]
fn generated_config_retains_region_and_local_trust_boundary() {
    let directory = tempfile::tempdir().unwrap();
    prepare(directory.path(), "test-bucket", "eu-central-1").unwrap();
    let config = Config::read(&directory.path().join("server.toml")).unwrap();
    assert!(
        config.storage.region.as_deref() == Some("eu-central-1")
            && config.listen.ip().is_loopback()
            && config.management_listen.ip().is_loopback()
            && config.auth.is_none()
            && config.cells.durability == crab_server::CellDurabilityMode::Bucket
    );
}
