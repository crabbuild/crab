use super::*;
use crab_sdk::{RepositoryLocator, storage::DirectStoreOptions};

async fn text(session: &BrowseSession, path: &str, rev: Option<&str>) -> Result<String> {
    let source = FileSource::capture(session, path, rev, session.read_scope()).await?;
    let bytes = source.read_complete(1024).await;
    let closed = source.close().await;
    let bytes = bytes?;
    closed?;
    Ok(String::from_utf8(bytes.to_vec())?)
}

#[tokio::test]
#[ignore = "requires an isolated CRAB_SDK_TEST_S3_BUCKET fixture"]
async fn native_v2_snapshot_reads_committed_content() {
    use crab_sdk::remote::write::{CommitIdentity, CommitOptions, FileEdit};
    let bucket = std::env::var("CRAB_SDK_TEST_S3_BUCKET").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let client = Client::builder()
        .direct_store(DirectStoreOptions::s3_from_env(&bucket).unwrap())
        .build()
        .unwrap();
    let result: Result<String> = async {
        let prefix = format!("desktop-test/{}", uuid::Uuid::new_v4());
        let locator = RepositoryLocator::new(&prefix).unwrap();
        client
            .initialize_remote(locator.clone(), "refs/heads/main")
            .await?;
        let repository = client.open(OpenOptions::remote(locator.clone())).await?;
        let identity =
            CommitIdentity::new("Desktop test", "test@example.invalid", 1_700_000_000, 0)?;
        let bytes = b"native v2 content\n".to_vec();
        let _outcome = repository
            .remote()?
            .prepare_commit(
                CommitOptions::initial(
                    "refs/heads/main",
                    identity.clone(),
                    identity,
                    b"initial\n".to_vec(),
                )?,
                vec![FileEdit::git(
                    GitPath::new("file.txt")?,
                    EntryMode::Regular,
                    bytes.len() as u64,
                    std::io::Cursor::new(bytes),
                )?],
                scratch.path().to_path_buf(),
            )
            .await?
            .execute()
            .await?;
        let repository = client.open(OpenOptions::remote(locator)).await?;
        let session = BrowseSession {
            url: "test".into(),
            work_dir: None,
            readers: native::NativeReads::default(),
            files: files::Files::default(),
            remote: Some(Arc::new(RemoteSession {
                client: client.clone(),
                repository,
            })),
        };
        text(&session, "file.txt", None).await
    }
    .await;
    client.close().await.unwrap();
    assert_eq!(result.unwrap(), "native v2 content\n");
}

#[tokio::test]
async fn local_browse_distinguishes_worktree_bytes_from_committed_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for args in [
        vec!["init", "--initial-branch=main"],
        vec!["config", "user.name", "Test"],
        vec!["config", "user.email", "test@example.invalid"],
    ] {
        git(root, &args).await.unwrap();
    }
    tokio::fs::write(root.join("file.txt"), b"committed\n")
        .await
        .unwrap();
    git(root, &["add", "file.txt"]).await.unwrap();
    git(
        root,
        &["-c", "commit.gpgsign=false", "commit", "-m", "initial"],
    )
    .await
    .unwrap();
    tokio::fs::write(root.join("file.txt"), b"edited\n")
        .await
        .unwrap();
    let session = BrowseSession::open_local(root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    let result = async {
        assert_eq!(text(&session, "file.txt", None).await.unwrap(), "edited\n");
        assert_eq!(
            text(&session, "file.txt", Some("HEAD")).await.unwrap(),
            "committed\n"
        );
        assert!(matches!(
            session.stat("missing", None).await,
            Err(AgentError::PathNotFound { .. })
        ));
    }
    .await;
    session.close().await.unwrap();
    result
}
