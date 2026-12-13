use super::*;
use std::sync::Arc;

use object_store::ObjectStore;
use object_store::memory::InMemory;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn git(repo: &Path, args: &[&str]) -> TestResult {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()?;
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn git_stdout(repo: &Path, args: &[&str]) -> Result<String> {
    let output = git_output(repo, args, "git")?;
    Ok(String::from_utf8_lossy(&output).trim().to_owned())
}

fn sample_repo() -> TestResult<(tempfile::TempDir, String, u64)> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path();
    git(repo, &["init"])?;
    git(repo, &["config", "user.email", "crab@example.invalid"])?;
    git(repo, &["config", "user.name", "Crab Test"])?;

    let model = b"model-bytes";
    let pointer = Pointer {
        file_hash: *blake3::hash(model).as_bytes(),
        size: u64::try_from(model.len())?,
        shard_hint: None,
    };
    std::fs::write(repo.join("model.bin"), pointer.serialize())?;
    std::fs::write(repo.join("params.yaml"), "model:\n  lr: 0.01\n")?;
    std::fs::write(repo.join("metrics.json"), r#"{"accuracy": 0.95}"#)?;
    std::fs::write(
        repo.join("crab.yaml"),
        "params:\n  - params.yaml\nmetrics:\n  - metrics.json\nstages:\n  train:\n    cmd: python train.py\n    outs:\n      - model.bin\n",
    )?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-m", "seed"])?;
    git(repo, &["tag", "v1"])?;
    Ok((dir, b3_hex(pointer.file_hash), pointer.size))
}

#[test]
fn release_subcommands_resolve_output_mode_from_json_flag() {
    let verify = ReleaseCmd::Verify(ReleaseVerifyArgs {
        manifest: None,
        name: Some("model-v1".to_owned()),
        deep: false,
        signature: None,
        public_key: None,
        json: true,
    });
    assert_eq!(verify.output_mode(), OutputMode::Json);

    let list = ReleaseCmd::List(ReleaseListArgs {
        remote: true,
        json: false,
    });
    assert_eq!(list.schema_name(), RELEASE_LIST_SCHEMA);
}

#[test]
fn create_payload_populates_manifest_from_git_and_workflow() -> TestResult {
    let (repo, expected_file_hash, expected_size) = sample_repo()?;
    let commit = git_stdout(repo.path(), &["rev-parse", "HEAD"])?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };

    let payload = create_payload(&args, repo.path())?;

    assert_eq!(payload.manifest.release_id, "model-v1");
    assert_eq!(payload.manifest.revision.commit, commit);
    assert!(payload.manifest.selected_refs.contains_key("refs/tags/v1"));
    assert_eq!(payload.manifest.crab.large_files.len(), 1);
    assert_eq!(payload.manifest.crab.large_files[0].path, "model.bin");
    assert_eq!(
        payload.manifest.crab.large_files[0].file_hash,
        expected_file_hash
    );
    assert_eq!(payload.manifest.crab.large_files[0].size, expected_size);
    assert_eq!(
        payload
            .manifest
            .workflow
            .params
            .get("model.lr")
            .map(String::as_str),
        Some("0.01")
    );
    assert_eq!(
        payload
            .manifest
            .workflow
            .metrics
            .get("metrics.json:accuracy")
            .map(String::as_str),
        Some("0.95")
    );
    assert!(payload.digest.starts_with("b3:"));
    Ok(())
}

#[test]
fn create_payload_refuses_dirty_worktree_by_default() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    std::fs::write(repo.path().join("notes.txt"), "uncommitted")?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };

    let err = create_payload(&args, repo.path()).expect_err("dirty worktree should fail");

    assert!(matches!(
        err,
        CrabError::Configuration { key, origin }
            if key == "release create"
                && origin.contains("notes.txt")
                && origin.contains("--allow-dirty")
    ));
    Ok(())
}

#[test]
fn create_payload_allows_dirty_worktree_when_requested() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    std::fs::write(repo.path().join("notes.txt"), "uncommitted")?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: true,
        publish: false,
        json: false,
    };

    let payload = create_payload(&args, repo.path())?;

    assert_eq!(payload.manifest.crab.large_files[0].path, "model.bin");
    Ok(())
}

#[test]
fn release_object_path_uses_repo_release_namespace() -> TestResult {
    let path = release_object_path("org/repo", "model-v1")?;

    assert_eq!(path.as_ref(), "org/repo/.crab/releases/model-v1.json");
    Ok(())
}

#[test]
fn release_id_rejects_path_segments() {
    let err = release_object_path("org/repo", "../model").expect_err("invalid release id");

    assert!(matches!(
        err,
        CrabError::Configuration { key, origin }
            if key == "release id" && origin.contains("path separators")
    ));
}

#[test]
fn verify_payload_reports_unsigned_manifest_as_verified() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let create = create_payload(&args, repo.path())?;

    let verify = verify_manifest_metadata_payload(&create.manifest, false, None, None)?;

    assert!(verify.verified);
    assert_eq!(verify.signature_state, ReleaseSignatureState::Unsigned);
    assert!(!verify.signature_verified);
    assert!(verify.issues.is_empty());
    assert_eq!(verify.manifest_digest, create.manifest.identity_digest()?);
    Ok(())
}

#[test]
fn verify_payload_rejects_signed_manifest_without_verifier() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let mut create = create_payload(&args, repo.path())?;
    create.manifest.signature = ReleaseSignature {
        state: ReleaseSignatureState::Signed,
        key_id: Some("key-1".to_owned()),
        signature_digest: Some("b3:signature".to_owned()),
    };

    let verify = verify_manifest_metadata_payload(&create.manifest, false, None, None)?;

    assert!(!verify.verified);
    assert_eq!(verify.signature_state, ReleaseSignatureState::Signed);
    assert!(!verify.signature_verified);
    assert!(verify.issues.iter().any(|issue| {
        issue.code == "release.signature.verifier_required" && issue.message.contains("--signature")
    }));
    Ok(())
}

#[test]
fn verify_payload_accepts_valid_detached_ed25519_signature() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let mut create = create_payload(&args, repo.path())?;
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| std::io::Error::other("failed to generate Ed25519 test key"))?;
    let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| std::io::Error::other("failed to parse Ed25519 test key"))?;
    let identity_bytes = create.manifest.unsigned_identity().canonical_bytes()?;
    let signature = key_pair.sign(&identity_bytes);
    let public_key = key_pair.public_key().as_ref();
    create.manifest.signature = ReleaseSignature {
        state: ReleaseSignatureState::Signed,
        key_id: Some(blake3_digest(public_key)),
        signature_digest: Some(blake3_digest(signature.as_ref())),
    };
    let signature_path = repo.path().join("release.sig");
    let public_key_path = repo.path().join("release.ed25519.pub");
    std::fs::write(&signature_path, signature.as_ref())?;
    std::fs::write(&public_key_path, public_key)?;

    let verify = verify_manifest_metadata_payload(
        &create.manifest,
        false,
        None,
        release_signature_verifier(Some(&signature_path), Some(&public_key_path)),
    )?;

    assert!(verify.verified);
    assert_eq!(verify.signature_state, ReleaseSignatureState::Signed);
    assert!(verify.signature_verified);
    assert!(verify.issues.is_empty());
    Ok(())
}

#[tokio::test]
async fn deep_verify_requires_remote_byte_reconstruction() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let create = create_payload(&args, repo.path())?;

    let verify = verify_manifest_payload(&create.manifest, true, Some(repo.path()), None).await?;

    assert!(!verify.verified);
    assert!(verify.deep);
    assert!(
        verify
            .issues
            .iter()
            .any(|issue| issue.code == "release.deep.content_unavailable")
    );
    Ok(())
}

#[tokio::test]
async fn deep_verify_checks_streamed_bytes_and_manifest() -> TestResult {
    use crab_storage::test_support::ObjectReadKind;

    let content = Bytes::from(vec![42; 1024 * 1024]);

    for (case, expected_issue) in [
        ("valid", None),
        ("manifest_hash", Some("release.deep.content_hash_mismatch")),
        ("manifest_size", Some("release.deep.content_size_mismatch")),
        ("corrupt_origin", Some("release.deep.reconstruction_failed")),
        ("pointer_size", Some("release.deep.reconstruction_failed")),
    ] {
        let (repo, _, _) = sample_repo()?;
        let cache = tempfile::tempdir()?;
        let (hydrator, mut pointer, counted) = crate::read::test_support::stored_file(
            &cache.path().join("cache"),
            content.clone(),
            case == "corrupt_origin",
        )
        .await?;
        let hydrator = Arc::new(hydrator);
        if case == "pointer_size" {
            pointer.size -= 1;
        }
        std::fs::write(repo.path().join("model.bin"), pointer.serialize())?;
        git(repo.path(), &["add", "model.bin"])?;
        git(repo.path(), &["commit", "-m", "streamed model fixture"])?;
        let args = ReleaseCreateArgs {
            name: Some("model-v1".to_owned()),
            rev: "HEAD".to_owned(),
            output: None,
            allow_dirty: false,
            publish: false,
            json: false,
        };
        let mut create = create_payload(&args, repo.path())?;
        match case {
            "manifest_hash" => create.manifest.crab.large_files[0].file_hash = b3_hex([7; 32]),
            "manifest_size" => create.manifest.crab.large_files[0].size += 1,
            _ => {}
        }

        let mut issues = Vec::new();
        verify_deep_manifest_content_with(repo.path(), &create.manifest, &mut issues, |pointer| {
            let hydrator = Arc::clone(&hydrator);
            async move {
                hydrator
                    .reconstruct_to_writer(&pointer, std::io::sink())
                    .await
            }
        })
        .await?;

        let codes: Vec<_> = issues.iter().map(|issue| issue.code.as_str()).collect();
        assert_eq!(
            codes,
            expected_issue.into_iter().collect::<Vec<_>>(),
            "{case}: {issues:?}"
        );
        assert!(
            counted.requests().iter().any(|request| {
                request.location.contains("/xorbs/") && request.kind != ObjectReadKind::Head
            }),
            "{case}: deep verification skipped origin bytes"
        );
    }
    Ok(())
}

#[tokio::test]
async fn deep_verify_reports_pointer_inventory_mismatch() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let mut create = create_payload(&args, repo.path())?;
    create.manifest.crab.large_files[0].size += 1;

    let verify = verify_manifest_payload(&create.manifest, true, Some(repo.path()), None).await?;

    assert!(!verify.verified);
    assert!(
        verify
            .issues
            .iter()
            .any(|issue| { issue.code == "release.deep.pointer_inventory_mismatch" })
    );
    Ok(())
}

#[test]
fn release_publish_audit_appends_local_event() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let mut payload = create_payload(&args, repo.path())?;
    payload.published = true;
    payload.published_path = Some("org/repo/.crab/releases/model-v1.json".to_owned());

    record_release_publish_audit(repo.path(), "crab://bucket/org/repo", &payload)?;

    let events = crate::audit::read_events(&repo.path().join(default_log_path()))?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].operation, "release.publish");
    assert_eq!(events[0].outcome, AuditOutcome::Success);
    assert_eq!(events[0].details["release_id"].as_str(), Some("model-v1"));
    assert!(events[0].digest_valid());
    Ok(())
}

#[test]
fn export_manifest_payload_writes_canonical_manifest() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let create = create_payload(&args, repo.path())?;
    let output = repo.path().join("dist/release.json");

    let export = export_manifest_payload(&create.manifest, &output)?;

    assert_eq!(export.release_id, "model-v1");
    assert_eq!(export.manifest_digest, create.manifest.identity_digest()?);
    assert_eq!(std::fs::read(&output)?, create.manifest.canonical_bytes()?);
    Ok(())
}

#[tokio::test]
async fn publish_manifest_to_store_is_idempotent_for_same_manifest() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let create = create_payload(&args, repo.path())?;
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = crate::storage::Store::new(inner);

    let first = publish_manifest_to_store(&store, "org/repo", &create.manifest).await?;
    let second = publish_manifest_to_store(&store, "org/repo", &create.manifest).await?;

    assert_eq!(first, "org/repo/.crab/releases/model-v1.json");
    assert_eq!(second, first);

    let mut changed = create.manifest.clone();
    changed.crab.large_files[0].size += 1;
    let err = publish_manifest_to_store(&store, "org/repo", &changed)
        .await
        .expect_err("changed manifest must conflict");
    assert!(
        matches!(err, CrabError::CasConflict { .. }),
        "expected CasConflict, got {err:?}"
    );
    Ok(())
}

#[tokio::test]
async fn list_published_releases_reads_remote_manifest_namespace() -> TestResult {
    let (repo, _, _) = sample_repo()?;
    let args = ReleaseCreateArgs {
        name: Some("model-v1".to_owned()),
        rev: "HEAD".to_owned(),
        output: None,
        allow_dirty: false,
        publish: false,
        json: false,
    };
    let create = create_payload(&args, repo.path())?;
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = crate::storage::Store::new(inner);

    publish_manifest_to_store(&store, "org/repo", &create.manifest).await?;
    store
        .put(
            &ObjectPath::from("org/repo/.crab/releases/README.txt"),
            Bytes::from_static(b"not a release manifest"),
        )
        .await?;

    let releases = list_published_releases_from_store(&store, "org/repo").await?;
    let fetched = read_published_manifest_from_store(&store, "org/repo", "model-v1").await?;

    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].release_id, "model-v1");
    assert_eq!(releases[0].path, "org/repo/.crab/releases/model-v1.json");
    assert_eq!(
        releases[0].manifest_digest,
        create.manifest.identity_digest()?
    );
    assert_eq!(fetched, create.manifest);
    Ok(())
}
