use super::*;

#[test]
fn recovery_history_includes_reflogs_and_rejects_incomplete_walks() {
    let _env = crate::test::git_repo::CleanGitEnvGuard::new();
    for revision in ["HEAD^{tree}", "HEAD"] {
        let temp = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(temp.path())
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Crab Test"]);
        git(&["config", "user.email", "crab@example.invalid"]);
        std::fs::write(temp.path().join("file"), b"initial").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-qm", "initial"]);
        let initial = git(&["rev-parse", "HEAD"]);
        std::fs::write(temp.path().join("file"), b"committed pointer").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-qm", "pointer"]);
        let pointer = git(&["rev-parse", "HEAD:file"]);
        let missing = git(&["rev-parse", revision]);
        git(&["reset", "--hard", &initial]);
        let wanted = HashSet::from([pointer]);
        let cancel = CancellationToken::new();
        assert_eq!(
            committed_pointer_oids(temp.path(), &wanted, &cancel).unwrap(),
            wanted
        );
        cancel.cancel();
        assert!(matches!(
            committed_pointer_oids(temp.path(), &wanted, &cancel),
            Err(CrabError::Cancelled)
        ));
        std::fs::remove_file(
            temp.path()
                .join(".git/objects")
                .join(&missing[..2])
                .join(&missing[2..]),
        )
        .unwrap();
        assert!(committed_pointer_oids(temp.path(), &wanted, &CancellationToken::new()).is_err());
    }
}

#[test]
fn metadata_staging_propagates_git_index_failure() {
    let dir = tempfile::tempdir().unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    if !init.success() {
        eprintln!("SKIP: git init failed");
        return;
    }

    std::fs::write(dir.path().join("crab.toml"), "[remote]\n").unwrap();
    std::fs::write(dir.path().join(".git/index.lock"), "locked").unwrap();

    let error = stage_paths(dir.path(), &["crab.toml"])
        .expect_err("Git index lock must reject metadata staging");

    assert!(
        error
            .to_string()
            .contains("git add repository metadata failed")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn delegated_recovery_waits_for_git_acceptance_and_preserves_other_versions() {
    use crab_types::pointer::Pointer;
    let tmp = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(tmp.path())
            .status()
            .unwrap()
            .success()
    );
    let staging = StagingArea::open(tmp.path().join(".crab/staging"))
        .await
        .unwrap();
    let mut versions = Vec::new();
    for (path, data) in [
        ("accepted", b"first".as_slice()),
        ("different", b"second"),
        ("deferred", b"third"),
    ] {
        let staged = crab_staging::stream::stage_reader_streaming(
            &mut std::io::Cursor::new(data),
            Path::new(path),
            &staging,
            crab_staging::stream::StreamStageProgress::default(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
        staging
            .delegate_publication(&[(&staged.batch_id, Path::new(path))])
            .unwrap();
        let mut pointer = Pointer {
            file_hash: staged.file_hash,
            size: staged.size,
            shard_hint: None,
        };
        if path == "different" {
            pointer.file_hash[0] ^= 1;
        }
        if path != "deferred" {
            std::fs::write(tmp.path().join(path), pointer.serialize()).unwrap();
        }
        versions.push(staged.recipe);
    }
    assert!(
        Command::new("git")
            .args(["add", "--", "accepted", "different"])
            .current_dir(tmp.path())
            .status()
            .unwrap()
            .success()
    );
    let lock = tmp.path().join(".git/index.lock");
    std::fs::write(&lock, b"another Git writer").unwrap();
    let blocked = reconcile_delegated_publications(
        &staging,
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
    );
    assert!(blocked.is_err() && staging.delegated_publications().unwrap().len() == 3);
    std::fs::remove_file(lock).unwrap();
    let promoted = reconcile_delegated_publications(
        &staging,
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .unwrap();
    assert!(
        promoted == 1
            && staging.delegated_publications().unwrap().len() == 2
            && staging
                .published_recipe_for_file(&versions[0].file_hash())
                .unwrap()
                == Some(versions[0].clone())
            && staging
                .published_recipe_for_file(&versions[1].file_hash())
                .unwrap()
                .is_none()
            && staging
                .published_recipe_for_file(&versions[2].file_hash())
                .unwrap()
                .is_none()
    );
    staging.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn delegated_recovery_requires_small_blob_integrity_and_skips_oversized_body() {
    use std::io::Write;
    for oversized in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(tmp.path())
                .status()
                .unwrap()
                .success()
        );
        let staging = StagingArea::open(tmp.path().join(".crab/staging"))
            .await
            .unwrap();
        let staged = crab_staging::stream::stage_reader_streaming(
            &mut std::io::Cursor::new(b"prepared bytes"),
            Path::new("oversized"),
            &staging,
            crab_staging::stream::StreamStageProgress::default(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
        staging
            .delegate_publication(&[(&staged.batch_id, Path::new("oversized"))])
            .unwrap();
        // Header inspection is enough to reject this as a pointer. Loading
        // the deliberately incomplete 10-GiB body would fail or allocate it.
        let oid = "d".repeat(40);
        let object_dir = tmp.path().join(".git/objects").join(&oid[..2]);
        std::fs::create_dir_all(&object_dir).unwrap();
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        if oversized {
            encoder
                .write_all(b"blob 10737418240\0header probe padding")
                .unwrap();
        } else {
            let bytes = crab_types::pointer::Pointer {
                file_hash: staged.file_hash,
                size: staged.size,
                shard_hint: None,
            }
            .serialize();
            encoder
                .write_all(format!("blob {}\0", bytes.len()).as_bytes())
                .unwrap();
            encoder.write_all(&bytes).unwrap();
        }
        std::fs::write(object_dir.join(&oid[2..]), encoder.finish().unwrap()).unwrap();
        assert!(
            Command::new("git")
                .args([
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{oid},oversized")
                ])
                .current_dir(tmp.path())
                .status()
                .unwrap()
                .success()
        );
        let promoted = reconcile_delegated_publications(
            &staging,
            tmp.path(),
            &tokio_util::sync::CancellationToken::new(),
        );
        assert!(
            (if oversized {
                matches!(promoted, Ok(0))
            } else {
                matches!(promoted, Err(CrabError::CorruptObject { .. }))
            }) && staging.delegated_publications().unwrap().len() == 1
                && !tmp.path().join(".git/index.lock").exists()
        );
        staging.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn delegated_recovery_requires_every_batch_path_and_keeps_shared_native_owner() {
    use crab_types::pointer::Pointer;
    let tmp = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(tmp.path())
            .status()
            .unwrap()
            .success()
    );
    let staging = StagingArea::open(tmp.path().join(".crab/staging"))
        .await
        .unwrap();
    let mut versions = Vec::new();
    for path in ["first", "second"] {
        versions.push(
            crab_staging::stream::stage_reader_streaming(
                &mut std::io::Cursor::new(b"shared payload"),
                Path::new(path),
                &staging,
                crab_staging::stream::StreamStageProgress::default(),
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap(),
        );
    }
    let first = &versions[0];
    let second = &versions[1];
    staging
        .record_verified_recipe_lease(&first.batch_id, Path::new("second"), &second.recipe)
        .unwrap();
    staging
        .delegate_publication(&[
            (&first.batch_id, Path::new("first")),
            (&first.batch_id, Path::new("second")),
        ])
        .unwrap();
    let pointer = Pointer {
        file_hash: first.file_hash,
        size: first.size,
        shard_hint: None,
    }
    .serialize();
    std::fs::write(tmp.path().join("first"), &pointer).unwrap();
    assert!(
        Command::new("git")
            .args(["add", "--", "first"])
            .current_dir(tmp.path())
            .status()
            .unwrap()
            .success()
    );
    let partial = reconcile_delegated_publications(
        &staging,
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .unwrap();
    assert!(partial == 0 && staging.delegated_publications().unwrap().len() == 2);
    std::fs::write(tmp.path().join("second"), pointer).unwrap();
    assert!(
        Command::new("git")
            .args(["add", "--", "second"])
            .current_dir(tmp.path())
            .status()
            .unwrap()
            .success()
    );
    let complete = reconcile_delegated_publications(
        &staging,
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .unwrap();
    let health = staging.lifecycle_health().unwrap();
    assert!(
        complete == 1
            && health.path_heads == 2
            && health.path_leases == 3
            && health.open_batches_without_publication == 1
            && health.payloads == 1
    );
    staging.rollback_batch(&second.batch_id).unwrap();
    assert_eq!(
        staging
            .published_recipe_for_file(&first.recipe.file_hash())
            .unwrap(),
        Some(first.recipe.clone())
    );
    staging.close().await.unwrap();
}
