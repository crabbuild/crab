use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Gate {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Semaphore>,
    completed: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

impl Admit for Gate {
    fn admit(&mut self, _oid: ObjectId, _kind: Kind, _data: &[u8]) -> Result<(), SinkError> {
        self.entered.notify_one();
        tokio::runtime::Handle::current()
            .block_on(self.release.acquire())?
            .forget();
        Ok(())
    }

    fn complete(
        &mut self,
        _read: &mut dyn FnMut(
            &ObjectId,
        )
            -> Result<Option<crab_git::incoming_pack::BaseObject>, SinkError>,
    ) -> Result<(), SinkError> {
        self.completed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

fn git(directory: &std::path::Path, args: &[&str], bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .current_dir(directory)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_stream_drains_admission_and_never_enters_origin_completion() {
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "--bare"], b"");
    let oid = git(
        directory.path(),
        &["hash-object", "-w", "--stdin"],
        b"one verified Git blob",
    );
    let pack = Bytes::from(git(directory.path(), &["pack-objects", "--stdout"], &oid));
    let mut scanner = PackScanner::new(LIMITS);
    scanner.feed(&pack).unwrap();
    let table = Arc::new(scanner.finish().unwrap());
    for cancel_stream in [false, true] {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let completed = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        let gate = Gate {
            entered: entered.clone(),
            release: release.clone(),
            completed: completed.clone(),
            dropped: dropped.clone(),
        };
        let (sender, receiver) = tokio::sync::mpsc::channel(2);
        sender.send(Ok(pack.clone())).await.unwrap();
        let stream = Box::pin(futures_util::stream::unfold(
            receiver,
            |mut receiver| async move { receiver.recv().await.map(|chunk| (chunk, receiver)) },
        ));
        let cancel = CancellationToken::new();
        let owned_cancel = cancel.clone();
        let staged = Staged {
            table: table.clone(),
            blake3: blake3::hash(&pack).to_hex().to_string(),
            resident: None,
        };
        let mut task = tokio::spawn(async move {
            let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
            index_stream(
                &store,
                &Path::from("staged.pack"),
                stream,
                &staged,
                Bytes::new(),
                gate,
                &owned_cancel,
            )
            .await
        });
        entered.notified().await;
        if cancel_stream {
            cancel.cancel();
        } else {
            sender
                .send(Err(crab_storage::StorageError::ReadRejected {
                    source: Box::new(std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
                }))
                .await
                .unwrap();
        }
        let early = tokio::time::timeout(std::time::Duration::from_millis(50), &mut task).await;
        let returned_early = early.is_ok();
        // Release even if the regression returned early: a failed assertion must
        // not strand the test runtime's blocking worker at the admission gate.
        release.add_permits(1);
        let result = match early {
            Ok(result) => result,
            Err(_) => task.await,
        }
        .unwrap();
        assert!(
            !returned_early,
            "the outer operation released authority while admission was still active"
        );
        if cancel_stream {
            assert!(matches!(result, Err(ImportError::Cancelled)));
        } else {
            assert!(
                matches!(result, Err(ImportError::JobStorage(crab_storage::StorageError::ReadRejected { source })) if source.downcast_ref::<std::io::Error>().is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe))
            );
        }
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(completed.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn resident_ranges_cross_upload_parts_without_read_windows() {
    use crab_git::pack_stream::EntrySource;
    let mut pack = Resident {
        parts: vec![
            Bytes::from_static(b"abc"),
            Bytes::from_static(b"def"),
            Bytes::from_static(b"gh"),
        ],
    };
    assert_eq!(pack.read(2, 7).unwrap(), b"cdefg");
    assert_eq!(pack.read(3, 6).unwrap(), b"def");
}
