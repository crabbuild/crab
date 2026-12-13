use super::*;

#[tokio::test]
async fn downloaded_archive_digest_preserves_sha256_hex_encoding() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut connection, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(connection.read_u8().await.unwrap());
            assert!(request.len() < 8192);
        }
        connection
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
            .await
            .unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("archive");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let result = download_bounded(
        &client,
        &format!("http://{address}/archive"),
        &destination,
        3,
    )
    .await
    .unwrap();
    server.await.unwrap();
    assert_eq!(
        result,
        (
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_owned()
        )
    );
}

fn manifest(version: &str) -> ReleaseManifest {
    ReleaseManifest {
        schema: RELEASE_MANIFEST_SCHEMA.to_owned(),
        version: version.to_owned(),
        tag: format!("v{version}"),
        artifacts: PUBLISHED_TARGETS
            .iter()
            .map(|target| ReleaseArtifact {
                target: target.triple.to_owned(),
                archive: target.archive.to_owned(),
                sha256: "a".repeat(64),
                bytes: 42,
            })
            .collect(),
    }
}

#[test]
fn version_policy_upgrades_only_to_a_newer_release() {
    let current = Version::new(1, 2, 3);
    assert_eq!(
        version_decision(&current, &Version::new(1, 2, 4)),
        VersionDecision::Upgrade
    );
    assert_eq!(
        version_decision(&current, &Version::new(1, 2, 3)),
        VersionDecision::Current
    );
    assert_eq!(
        version_decision(&current, &Version::new(1, 2, 2)),
        VersionDecision::Newer
    );
}

#[test]
fn published_targets_map_to_release_archives() {
    let expected = [
        ("aarch64-apple-darwin", "crab-darwin-aarch64.tar.gz"),
        ("aarch64-pc-windows-msvc", "crab-windows-aarch64.zip"),
        ("aarch64-unknown-linux-gnu", "crab-linux-aarch64.tar.gz"),
        ("x86_64-apple-darwin", "crab-darwin-x86_64.tar.gz"),
        ("x86_64-pc-windows-msvc", "crab-windows-x86_64.zip"),
        ("x86_64-unknown-linux-gnu", "crab-linux-x86_64.tar.gz"),
    ];
    for (triple, archive) in expected {
        assert_eq!(
            published_target(triple).map(|target| target.archive),
            Some(archive)
        );
    }
    assert!(published_target("x86_64-unknown-linux-musl").is_none());
}

#[test]
fn release_manifest_selects_the_exact_target() {
    let target = published_target("aarch64-apple-darwin").expect("published target");
    let plan = release_plan(manifest("1.2.3"), target).expect("valid manifest");
    assert_eq!(plan.version, Version::new(1, 2, 3));
    assert_eq!(plan.tag, "v1.2.3");
    assert_eq!(plan.archive, "crab-darwin-aarch64.tar.gz");
    assert_eq!(plan.sha256, "a".repeat(64));
    assert_eq!(plan.bytes, 42);
}

#[test]
fn release_manifest_rejects_prerelease_tag_and_duplicate_target() {
    let target = published_target("aarch64-apple-darwin").expect("published target");
    assert!(release_plan(manifest("1.2.4-beta.1"), target).is_err());

    let mut mismatched = manifest("1.2.3");
    mismatched.tag = "v1.2.4".to_owned();
    assert!(release_plan(mismatched, target).is_err());

    let mut duplicate = manifest("1.2.3");
    duplicate.artifacts[5].target = duplicate.artifacts[0].target.clone();
    duplicate.artifacts[5].archive = duplicate.artifacts[0].archive.clone();
    assert!(release_plan(duplicate, target).is_err());
}

#[test]
fn release_manifest_rejects_missing_or_mismatched_archive() {
    let target = published_target("aarch64-apple-darwin").expect("published target");
    let mut missing = manifest("1.2.3");
    missing
        .artifacts
        .retain(|artifact| artifact.target != target.triple);
    assert!(release_plan(missing, target).is_err());

    let mut mismatched = manifest("1.2.3");
    mismatched.artifacts[0].archive = "crab-linux-x86_64.tar.gz".to_owned();
    assert!(release_plan(mismatched, target).is_err());
}

#[test]
fn checksum_requires_an_exact_digest() {
    assert!(verify_digest(&"a".repeat(64), &"A".repeat(64)).is_ok());
    assert!(verify_digest(&"a".repeat(64), &"b".repeat(64)).is_err());
}

#[test]
fn archive_paths_are_single_relative_names() {
    assert!(validate_archive_path(Path::new("crab")).is_ok());
    assert!(validate_archive_path(Path::new("bin/crab")).is_err());
    assert!(validate_archive_path(Path::new("../crab")).is_err());
    assert!(validate_archive_path(Path::new("/crab")).is_err());
}

#[cfg(unix)]
#[test]
fn staged_executable_must_report_the_release_version() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().expect("temporary directory");
    let candidate = temporary.path().join("crab");
    fs::write(&candidate, "#!/bin/sh\necho 'crab 1.2.3'\n").expect("write candidate");
    fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755))
        .expect("make candidate executable");
    assert!(validate_executable(&candidate, &Version::new(1, 2, 3)).is_ok());
    assert!(validate_executable(&candidate, &Version::new(1, 2, 4)).is_err());
}
