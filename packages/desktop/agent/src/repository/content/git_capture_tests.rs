use super::*;

fn budget(capacity: u64) -> Arc<Budget> {
    Arc::new(Budget {
        used: AtomicU64::new(0),
        capacity,
        slots: std::sync::Mutex::new(VecDeque::new()),
    })
}

fn reader(budget: &Arc<Budget>, root: &Path, oid: &str) -> GitCapture {
    let mut capture = GitCapture::new(root, oid.into(), 8);
    capture.budget = budget.clone();
    capture
}

async fn fixture() -> Result<(tempfile::TempDir, String)> {
    let root = tempfile::tempdir()?;
    let scope = ReadScope::default();
    command::run(root.path(), &["init", "--template="], &scope).await?;
    std::fs::write(root.path().join("body.bin"), b"12345678")?;
    let oid = command::run(
        root.path(),
        &["hash-object", "--no-filters", "-w", "body.bin"],
        &scope,
    )
    .await?;
    Ok((root, String::from_utf8(oid)?.trim().into()))
}

#[tokio::test]
async fn pressure_evicts_idle_captures_and_recaptures_exact_bytes() -> Result<()> {
    let (root, oid) = fixture().await?;
    let budget = budget(8);
    let left = reader(&budget, root.path(), &oid);
    let right = reader(&budget, root.path(), &oid);
    let scope = ReadScope::default();
    left.range(0, 8, &scope).await?;
    right.range(0, 8, &scope).await?;
    assert!(left.slot.lock().await.is_none());
    assert_eq!(left.range(0, 8, &scope).await?.as_ref(), b"12345678");
    assert!(right.slot.lock().await.is_none());
    left.close().await;
    assert_eq!(budget.used.load(Ordering::Acquire), 0);
    Ok(())
}

#[tokio::test]
async fn pressure_preserves_active_bytes_and_streams_without_a_second_capture() -> Result<()> {
    let (root, oid) = fixture().await?;
    let budget = budget(8);
    let left = reader(&budget, root.path(), &oid);
    let right = reader(&budget, root.path(), &oid);
    let scope = ReadScope::default();
    left.range(0, 8, &scope).await?;
    let active = left.slot.lock().await;
    assert_eq!(right.range(0, 8, &scope).await?.as_ref(), b"12345678");
    assert!(right.slot.lock().await.is_none());
    assert!(active.is_some());
    assert_eq!(budget.used.load(Ordering::Acquire), 8);
    drop(active);
    left.close().await;
    assert_eq!(budget.used.load(Ordering::Acquire), 0);
    Ok(())
}

struct StopWriter(ReadScope);

impl std::io::Write for StopWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.cancel();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn cancelled_warm_copy_keeps_verified_bytes_for_an_independent_scope() -> Result<()> {
    let (root, oid) = fixture().await?;
    let budget = budget(8);
    let captured = reader(&budget, root.path(), &oid);
    captured.range(0, 8, &ReadScope::default()).await?;
    let scope = ReadScope::default();
    let result = captured.copy(0..8, StopWriter(scope.clone()), &scope).await;
    assert!(matches!(result, Err(AgentError::OpCancelled { .. })));
    assert!(captured.slot.lock().await.is_some());
    assert_eq!(
        captured.range(0, 8, &ReadScope::default()).await?.as_ref(),
        b"12345678"
    );
    captured.close().await;
    assert_eq!(budget.used.load(Ordering::Acquire), 0);
    Ok(())
}

#[tokio::test]
async fn missing_promisor_blob_is_fetched_then_captured_by_the_physical_reader() -> Result<()> {
    let (root, oid) = fixture().await?;
    let scope = ReadScope::default();
    command::run(
        root.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            &oid,
            "body.bin",
        ],
        &scope,
    )
    .await?;
    command::run(
        root.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=.git/hooks",
            "commit",
            "-m",
            "Captured source",
        ],
        &scope,
    )
    .await?;
    command::run(
        root.path(),
        &["config", "uploadpack.allowFilter", "true"],
        &scope,
    )
    .await?;
    let url = url::Url::from_directory_path(root.path())
        .map_err(|()| io::Error::other("invalid fixture URL"))?;
    let checkout = root.path().join("clone");
    let checkout_arg = checkout
        .to_str()
        .ok_or_else(|| io::Error::other("invalid fixture path"))?;
    command::run(
        root.path(),
        &[
            "clone",
            "--template=",
            "--filter=blob:none",
            "--no-checkout",
            url.as_str(),
            checkout_arg,
        ],
        &scope,
    )
    .await?;
    let objects = checkout.join(".git/objects");
    assert!(
        !crab_git::batch::copy_local_blob(
            &objects,
            &oid,
            8,
            &mut io::sink(),
            super::scratch,
            &|| false
        )?,
        "fixture must exercise a genuinely absent promisor blob"
    );
    let capture = reader(&budget(8), &checkout, &oid);
    assert_eq!(capture.range(0, 8, &scope).await?.as_ref(), b"12345678");
    assert!(crab_git::batch::copy_local_blob(
        &objects,
        &oid,
        8,
        &mut io::sink(),
        super::scratch,
        &|| false
    )?);
    capture.close().await;
    Ok(())
}
