use super::*;

fn repository() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    (directory, root)
}

#[tokio::test(flavor = "multi_thread")]
async fn abandoned_payload_is_recovered_without_touching_working_files() {
    let (_directory, root) = repository();
    fs::write(root.join("working"), b"retain working content").unwrap();
    let (workspace, mut file) = Workspace::create(&root, root.clone(), &ReadScope::default())
        .await
        .unwrap();
    let path = file.path().to_owned();
    file.write_all(&vec![7; 2 * 1024 * 1024]).unwrap();
    file.as_file().sync_all().unwrap();
    drop(file);
    drop(workspace);
    assert_eq!(fs::metadata(&path).unwrap().len(), 2 * 1024 * 1024);
    let (recovered, file) = Workspace::create(&root, root.clone(), &ReadScope::default())
        .await
        .unwrap();
    assert!(!path.exists());
    assert_eq!(
        fs::read(root.join("working")).unwrap(),
        b"retain working content"
    );
    drop(file);
    recovered.finish(Ok(0)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_preserves_replaced_payloads_and_their_moved_original() {
    let (_directory, root) = repository();
    let (workspace, file) = Workspace::create(&root, root.clone(), &ReadScope::default())
        .await
        .unwrap();
    let path = file.path().to_owned();
    fs::rename(&path, root.join("moved")).unwrap();
    fs::write(&path, b"new owner").unwrap();
    drop(file);
    drop(workspace);
    assert!(
        Workspace::create(&root, root.clone(), &ReadScope::default())
            .await
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), b"new owner");
    assert!(root.join("moved").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn cleanup_preserves_a_replaced_workspace_and_its_moved_payload() {
    let (_directory, root) = repository();
    let (workspace, mut file) = Workspace::create(&root, root.clone(), &ReadScope::default())
        .await
        .unwrap();
    file.write_all(b"owned partial content").unwrap();
    let path = workspace.record.path.clone();
    let moved = root.join("moved");
    let name = file.path().file_name().unwrap().to_owned();
    // Windows prevents moving a directory while its payload writer is open.
    // Release that OS protection so this case reaches journal-owned cleanup.
    #[cfg(windows)]
    drop(file);
    fs::rename(&path, &moved).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("foreign"), b"retain foreign content").unwrap();
    #[cfg(not(windows))]
    drop(file);
    assert!(workspace.finish(Ok(0)).await.is_err());
    assert_eq!(
        fs::read(moved.join(name)).unwrap(),
        b"owned partial content"
    );
    assert_eq!(
        fs::read(path.join("foreign")).unwrap(),
        b"retain foreign content"
    );
    assert!(
        Workspace::create(&root, root.clone(), &ReadScope::default())
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cleanup_failure_retains_publication_count_and_unlisted_content() {
    let (_directory, root) = repository();
    let (workspace, file) = Workspace::create(&root, root.clone(), &ReadScope::default())
        .await
        .unwrap();
    let foreign = workspace.record.path.join("new-owner.txt");
    fs::write(&foreign, b"retain new content").unwrap();
    drop(file);
    let error = workspace.finish(Ok(123)).await.unwrap_err();
    assert_eq!(error.published_bytes(), Some(123));
    assert_eq!(fs::read(foreign).unwrap(), b"retain new content");
    assert!(
        Workspace::create(&root, root.clone(), &ReadScope::default())
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_lease_cannot_be_recovered_and_queued_admission_is_cancellable() {
    let (_directory, root) = repository();
    let (workspace, file) = Workspace::create(&root, root.clone(), &ReadScope::default())
        .await
        .unwrap();
    let scope = ReadScope::default();
    let queued_root = root.clone();
    let queued_scope = scope.clone();
    let queued = tokio::spawn(async move {
        Workspace::create(&queued_root, queued_root.clone(), &queued_scope).await
    });
    scope.cancel();
    assert!(queued.await.unwrap().err().unwrap().is_cancelled());
    assert!(file.path().exists());
    drop(file);
    workspace.finish(Ok(0)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn status_snapshots_hide_only_live_owned_payloads_through_cleanup() {
    let (_directory, root) = repository();
    let before = crate::file_publications::status_snapshot(&root).await;
    let (workspace, file) = Workspace::create(&root, root.clone(), &ReadScope::default())
        .await
        .unwrap();
    let (workspace, index) = workspace.additional_temporary().await.unwrap();
    let expected = [
        file.path().to_owned(),
        index.path().to_owned(),
        workspace.record.path.join(".gitignore"),
    ]
    .into_iter()
    .collect();
    assert_eq!(before.finish().await, expected);
    let staged = std::process::Command::new("git")
        .args(["add", "--all"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(staged.success());
    let tracked = std::process::Command::new("git")
        .arg("ls-files")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(tracked.status.success() && tracked.stdout.is_empty());
    drop(file);
    drop(index);
    workspace.finish(Ok(0)).await.unwrap();
    assert!(
        crate::file_publications::status_snapshot(&root)
            .await
            .finish()
            .await
            .is_empty()
    );
}
