use super::*;

#[cfg(unix)]
#[tokio::test]
async fn hydration_fixture_reads_the_file_written_by_the_child() {
    use std::os::unix::fs::PermissionsExt as _;
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join("git"))
        .find(|path| path.is_file())
        .unwrap()
        .canonicalize()
        .unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let executable = scratch.path().join("crab");
    let content = b"hydrated fixture bytes";
    std::fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
set -eu
case "$1" in
sdk-capabilities) printf '%s\n' '{}' ;;
hydrate)
    test "$3" = cdn-qualification.bin
    "$CRAB_INTERNAL_GIT_EXECUTABLE" ls-files --error-unmatch "$3" >/dev/null
    grep -q '^file-hash ' "$3"
    printf %s 'hydrated fixture bytes' > "$3"
    ;;
*) exit 64 ;;
esac
"#,
            crab_remote::local::CURRENT_CAPABILITIES_JSON
        ),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let client = Client::builder()
        .direct_store(DirectStoreOptions::filesystem(scratch.path()).unwrap())
        .local(crab_sdk::local::Options::new(
            crab_sdk::local::Tools::new(&git, executable).unwrap(),
        ))
        .build()
        .unwrap();
    let request: Request = serde_json::from_value(serde_json::json!({
        "origin": "s3://fixture-bucket", "repository_prefix": "fixture", "base_url": "https://edge.example.test",
        "branch": "", "expected_oid": "", "expected_sha256": format!("{:x}", Sha256::digest(content)),
        "expected_bytes": content.len(), "repeat_snapshot": false, "public_transition": false,
        "binding": {"access": "public", "export_origin": "s3://export-bucket"},
    })).unwrap();
    let result = request
        .hydrate(
            &client,
            &git,
            &Hydration {
                remote: "crab-sdk:fixture".to_owned(),
                repeat: false,
                pointer: format!(
                    "version https://crab.build/spec/v1\nfile-hash {}\nsize {}\n",
                    "a".repeat(64),
                    content.len()
                ),
            },
        )
        .await
        .unwrap();
    assert_eq!(result["payload"]["sha256"], request.expected_sha256);
    client.close().await.unwrap();
}

#[test]
fn fetch_arms_start_with_identical_local_heads_and_no_tracking_ref() {
    let remote = "crab://qualification-bucket/repository";
    let mut heads = Vec::new();
    for _ in 0..2 {
        let worktree = tempfile::tempdir().unwrap();
        initialize_worktree(Path::new("git"), worktree.path(), remote, &[]).unwrap();
        let git = |args: &[&str]| {
            let result = Command::new("git")
                .current_dir(worktree.path())
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{args:?}");
            String::from_utf8(result.stdout).unwrap().trim().to_owned()
        };
        heads.push(git(&["rev-parse", "HEAD"]));
        assert_eq!(
            git(&["config", "--local", "--get", "remote.origin.url"]),
            remote
        );
        assert!(git(&["for-each-ref", "refs/remotes"]).is_empty());
        assert!(git(&["status", "--porcelain"]).is_empty());
    }
    assert_eq!(heads[0], heads[1]);
}

#[test]
fn installed_pack_lookup_reads_real_git_indexes_and_hashes_the_pack() {
    let worktree = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let result = std::process::Command::new("git")
            .current_dir(worktree.path())
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}");
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet", "--object-format=sha1"]);
    std::fs::write(worktree.path().join(PAYLOAD), b"checked out bytes").unwrap();
    git(&["add", "--", PAYLOAD]);
    git(&[
        "-c",
        "user.name=SDK test",
        "-c",
        "user.email=sdk@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-m",
        "inspect installed pack",
    ]);
    git(&["repack", "-a", "-d"]);
    let git_dir = worktree.path().join(".git");
    let oid = gix_hash::ObjectId::from_hex(git(&["hash-object", PAYLOAD]).as_bytes()).unwrap();
    let packs = installed_blob_packs(&git_dir, oid).unwrap();
    let pack = std::fs::read_dir(git_dir.join("objects/pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "pack")
        })
        .unwrap();
    let digest = blake3::hash(&std::fs::read(pack).unwrap())
        .to_hex()
        .to_string();
    assert_eq!(packs, [digest].into_iter().collect());
    assert!(installed_blob_packs(&git_dir, gix_hash::Kind::Sha1.null()).is_err());
}
