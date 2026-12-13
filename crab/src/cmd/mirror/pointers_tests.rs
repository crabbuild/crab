use super::super::SystemCommandRunner;
use super::*;
use gix_object::Write as _;

struct CacheCheckingRunner {
    path: PathBuf,
    reject: bool,
}

impl CommandRunner for CacheCheckingRunner {
    fn run(
        &mut self,
        command: &ProcessCommand,
        mode: OutputMode,
    ) -> Result<super::super::ProcessOutput> {
        assert!(!command.verify_blobs.is_empty());
        assert!(CacheUseGuard::acquire(&self.path, &CancellationToken::new()).is_err());
        let output = SystemCommandRunner::default().run(command, mode)?;
        if self.reject {
            return Err(CrabError::Protocol("verification rejected".to_owned()));
        }
        Ok(output)
    }
}

#[tokio::test]
async fn raw_blob_verification_retains_cache_on_success_and_error() {
    for reject in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan-cache.git");
        let cancel = CancellationToken::new();
        let cache = Arc::new(CacheUseGuard::acquire(&path, &cancel).unwrap());
        let git = std::process::Command::new("git")
            .args(["init", "--bare", "--quiet"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(git.status.success());
        let odb = gix_odb::at(path.join("objects")).unwrap();
        // Pointer scans decode bodies below the LFS boundary directly and
        // defer only blobs that are large enough to be skipped entirely.
        let bytes = vec![b'x'; crab_git::MAX_LFS_POINTER_SIZE];
        let oid = odb.write_buf(gix_object::Kind::Blob, &bytes).unwrap();
        let refs = BTreeMap::from([("refs/tags/blob".to_owned(), oid.to_string())]);
        let mut runner = CacheCheckingRunner {
            path: path.clone(),
            reject,
        };
        let result = collect(Source::Cache(cache), &refs, &cancel, &mut runner).await;
        assert!(
            result.is_err() == reject
                && !cancel.is_cancelled()
                && CacheUseGuard::acquire(&path, &cancel).is_ok(),
            "verification did not release cache correctly: reject={reject}, result={result:?}"
        );
    }
}

#[test]
fn dropping_pointer_scan_retains_cache_until_queued_worker_exits() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            entered.send(()).unwrap();
            let _ = blocked.recv();
        });
        started.await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan-cache.git");
        let cancel = CancellationToken::new();
        let cache = Arc::new(CacheUseGuard::acquire(&path, &cancel).unwrap());
        let worker_cache = Arc::downgrade(&cache);
        let caller_cancel = cancel.clone();
        let mut caller = Box::pin(async move {
            let mut runner = SystemCommandRunner::new(caller_cancel.clone());
            collect(
                Source::Cache(cache),
                &BTreeMap::new(),
                &caller_cancel,
                &mut runner,
            )
            .await
        });
        assert!(futures_util::poll!(&mut caller).is_pending());
        drop(caller);
        let held = CacheUseGuard::acquire(&path, &CancellationToken::new()).is_err();
        release.send(()).unwrap();
        blocker.await.unwrap();
        let drained = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while worker_cache.strong_count() != 0
                || CacheUseGuard::acquire(&path, &CancellationToken::new()).is_err()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();
        assert!(
            held && drained
                && !cancel.is_cancelled()
                && CacheUseGuard::acquire(&path, &CancellationToken::new()).is_ok(),
            "queued pointer worker lost cache ownership: held={held}, drained={drained}"
        );
    });
}
