use super::*;

use std::fs;
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use tempfile::TempDir;

use crate::import::journal::Journal;
use crate::import::versions::{LocalVersionedList, VersionRecord, VersionSample, VersionedList};

/// Progress sink that records every event for assertions.
#[derive(Default, Clone)]
struct RecordingSink {
    events: Arc<Mutex<Vec<EnumerateEvent>>>,
}

impl RecordingSink {
    fn events(&self) -> Vec<EnumerateEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl ProgressSink for RecordingSink {
    fn enumerate_event(&mut self, event: EnumerateEvent) {
        self.events.lock().unwrap().push(event);
    }
}

fn strings(vs: &[&str]) -> Vec<String> {
    vs.iter().map(|s| (*s).to_owned()).collect()
}

// --- 8.7 integration test: flat, ~100 objects ---

#[tokio::test]
async fn flat_enumerate_lands_all_records_in_journal() {
    // Seed a tempdir with a synthetic bucket, dispatch to
    // Flat mode, and assert the journal ends up with one
    // Pending row per input file.
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();

    // Spread a couple of non-eligible entries in too so we
    // exercise the skip paths end-to-end. Directory
    // placeholders are cloud-side creations; the local
    // backend can't produce one, so exercise that case in a
    // focused mock test below.
    for i in 0..100 {
        fs::write(src.join(format!("file-{i:03}.bin")), [0u8; 16]).unwrap();
    }
    // One file at a nested path — exercises the key
    // normalization.
    fs::create_dir_all(src.join("nested")).unwrap();
    fs::write(src.join("nested/deep.bin"), [0u8; 16]).unwrap();

    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let list = LocalVersionedList::new(src.clone());
    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    let stats = enumerate(
        &list,
        SourceMode::Flat,
        &[],
        &[],
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    assert_eq!(stats.kept, 101);
    assert!(!stats.versioning);
    assert_eq!(stats.skipped_directory_placeholders, 0);
    assert_eq!(stats.skipped_invalid_git_path, 0);

    // Journal row count must match kept + skipped. The only
    // way to probe is via the iter helper.
    let mut count = 0;
    journal
        .iter_entries_sorted_by_time(|_e| {
            count += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(count, 101);

    // A terminal event must have fired.
    let events = sink.events();
    assert!(
        events.iter().any(|e| e.terminal),
        "expected a terminal event, got {events:?}"
    );
}

#[tokio::test]
async fn flat_enumerate_applies_exclude_then_include() {
    // Exclude takes precedence over include — a key matching
    // both must drop. An empty include matches everything.
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();

    fs::write(src.join("keep.bin"), b"x").unwrap();
    fs::write(src.join("drop.tmp"), b"x").unwrap();
    fs::write(src.join("also.bin"), b"x").unwrap();
    fs::create_dir_all(src.join("tmp")).unwrap();
    fs::write(src.join("tmp/cache.bin"), b"x").unwrap();

    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let list = LocalVersionedList::new(src.clone());
    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    let stats = enumerate(
        &list,
        SourceMode::Flat,
        &strings(&["*.bin", "**/*.bin"]),
        &strings(&["tmp/**", "*.tmp"]),
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    // keep.bin + also.bin survive. drop.tmp filtered by
    // exclude. tmp/cache.bin filtered by the tmp/** exclude.
    assert_eq!(stats.kept, 2);
    assert_eq!(stats.skipped_filtered, 2);
}

// --- 8.8 integration test: versioned mock ---

/// Minimal in-memory `VersionedList` for versioned-mode tests.
struct MockVersioned {
    records: Vec<VersionRecord>,
}

#[async_trait]
impl VersionedList for MockVersioned {
    async fn sample(&self, limit: usize) -> Result<VersionSample> {
        let records: Vec<VersionRecord> = self.records.iter().take(limit).cloned().collect();
        let unique: HashSet<&str> = records.iter().map(|r| r.key.as_str()).collect();
        Ok(VersionSample {
            total_versions: records.len(),
            unique_keys: unique.len(),
            has_delete_markers: records.iter().any(|r| r.is_delete_marker),
            records,
        })
    }

    async fn enumerate(
        &self,
        since: Option<i64>,
        until: Option<i64>,
        callback: &mut (dyn FnMut(VersionRecord) -> Result<()> + Send),
    ) -> Result<()> {
        // Mirror the real backends' server-side bounds push.
        for rec in &self.records {
            if let Some(min) = since {
                if rec.last_modified < min {
                    continue;
                }
            }
            if let Some(max) = until {
                if rec.last_modified > max {
                    continue;
                }
            }
            callback(rec.clone())?;
        }
        Ok(())
    }

    async fn enumerate_at(
        &self,
        _at: i64,
        callback: &mut (dyn FnMut(VersionRecord) -> Result<()> + Send),
    ) -> Result<()> {
        for rec in &self.records {
            callback(rec.clone())?;
        }
        Ok(())
    }
}

fn ver(key: &str, version_id: &str, size: u64, ts: i64, dm: bool) -> VersionRecord {
    VersionRecord {
        key: key.into(),
        version_id: version_id.into(),
        size,
        etag: None,
        last_modified: ts,
        is_delete_marker: dm,
    }
}

#[tokio::test]
async fn versioned_enumerate_lands_every_version_with_metadata() {
    // Five keys × 3 versions + 1 delete marker on the first
    // key. Journal must end up with 16 rows, preserving
    // version_id, is_delete_marker, and last_modified on
    // every row.
    let mut recs = Vec::new();
    for k in 0u32..5 {
        for v in 0u32..3 {
            recs.push(ver(
                &format!("k{k}.bin"),
                &format!("v{v}"),
                100 + u64::from(v) * 10,
                1_000 + (i64::from(k) * 100) + i64::from(v),
                false,
            ));
        }
    }
    // Delete marker on k0.bin at a later timestamp.
    recs.push(ver("k0.bin", "v3", 0, 2_000, true));

    let mock = MockVersioned { records: recs };

    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    let stats = enumerate(
        &mock,
        SourceMode::Versioned,
        &[],
        &[],
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    assert_eq!(stats.kept, 16);
    assert!(stats.versioning);

    let mut rows = Vec::new();
    journal
        .iter_entries_sorted_by_time(|e| {
            rows.push(e);
            Ok(())
        })
        .unwrap();
    assert_eq!(rows.len(), 16);

    // The delete marker must survive with is_delete_marker
    // set — assemble downstream needs it.
    let delete = rows
        .iter()
        .find(|r| r.is_delete_marker)
        .expect("delete marker row");
    assert_eq!(delete.relative_path, "k0.bin");
    assert_eq!(delete.version_id, "v3");
    assert_eq!(delete.last_modified, 2_000);

    // Spot-check a non-delete row carries its version id and
    // timestamp verbatim.
    let k1v2 = rows
        .iter()
        .find(|r| r.relative_path == "k1.bin" && r.version_id == "v2")
        .expect("k1 v2 row");
    assert_eq!(k1v2.last_modified, 1_000 + 100 + 2);
    assert_eq!(k1v2.size, 100 + 20);
}

#[tokio::test]
async fn versioned_enumerate_client_side_since_until_safety_net() {
    // The backend honors bounds; the client-side filter is
    // still active. Use a mock that ignores bounds to prove
    // the safety net fires.
    struct LaxMock {
        records: Vec<VersionRecord>,
    }

    #[async_trait]
    impl VersionedList for LaxMock {
        async fn sample(&self, _limit: usize) -> Result<VersionSample> {
            unreachable!("not used in this test")
        }

        async fn enumerate(
            &self,
            _since: Option<i64>,
            _until: Option<i64>,
            callback: &mut (dyn FnMut(VersionRecord) -> Result<()> + Send),
        ) -> Result<()> {
            // Deliberately ignore bounds — the enumerate
            // stage's client-side filter must still trim.
            for rec in &self.records {
                callback(rec.clone())?;
            }
            Ok(())
        }

        async fn enumerate_at(
            &self,
            _at: i64,
            _callback: &mut (dyn FnMut(VersionRecord) -> Result<()> + Send),
        ) -> Result<()> {
            unreachable!("not used in this test")
        }
    }

    let recs = vec![
        ver("a.bin", "v1", 10, 100, false),
        ver("a.bin", "v2", 10, 500, false),
        ver("a.bin", "v3", 10, 900, false),
    ];
    let mock = LaxMock { records: recs };

    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    let stats = enumerate(
        &mock,
        SourceMode::Versioned,
        &[],
        &[],
        Some(200),
        Some(800),
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    // v1 at 100 and v3 at 900 are outside [200, 800]; v2 at
    // 500 survives.
    assert_eq!(stats.kept, 1);
    assert_eq!(stats.skipped_outside_window, 2);
}

#[tokio::test]
async fn directory_placeholder_keys_are_skipped_with_a_counter() {
    // Mock a bucket that emits a `dir/` key alongside real
    // objects — the local backend can't produce these.
    let recs = vec![
        ver("real.bin", "", 10, 1, false),
        ver("dir/", "", 0, 2, false),
        ver("also-real.bin", "", 10, 3, false),
    ];
    let mock = MockVersioned { records: recs };

    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    let stats = enumerate(
        &mock,
        SourceMode::Flat,
        &[],
        &[],
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    assert_eq!(stats.kept, 2);
    assert_eq!(stats.skipped_directory_placeholders, 1);
}

#[tokio::test]
async fn invalid_git_path_keys_are_rejected() {
    let recs = vec![
        ver("good.bin", "", 10, 1, false),
        ver("data/model..v2.bin", "", 10, 2, false),
        ver("bad\nkey.bin", "", 10, 2, false),
        ver("bad\0key.bin", "", 10, 3, false),
        ver("data/../escape.bin", "", 10, 4, false),
        ver(".crab/staging/index.db", "", 10, 5, false),
        ver(".git/config", "", 10, 6, false),
        ver(".gitattributes", "", 10, 7, false),
    ];
    let mock = MockVersioned { records: recs };

    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    let stats = enumerate(
        &mock,
        SourceMode::Flat,
        &[],
        &[],
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    assert_eq!(stats.kept, 2);
    assert_eq!(stats.skipped_invalid_git_path, 6);
}

#[tokio::test]
async fn cancellation_flushes_in_flight_batch_before_exit() {
    // A cancel mid-walk must not leave orphan rows — the
    // post-walk flush guarantees the journal reflects
    // everything observed up to the cancel.
    struct CancelAfterN {
        records: Vec<VersionRecord>,
        cancel: CancellationToken,
        threshold: usize,
    }

    #[async_trait]
    impl VersionedList for CancelAfterN {
        async fn sample(&self, _limit: usize) -> Result<VersionSample> {
            unreachable!("not used")
        }

        async fn enumerate(
            &self,
            _since: Option<i64>,
            _until: Option<i64>,
            callback: &mut (dyn FnMut(VersionRecord) -> Result<()> + Send),
        ) -> Result<()> {
            for (i, rec) in self.records.iter().enumerate() {
                if i == self.threshold {
                    self.cancel.cancel();
                }
                callback(rec.clone())?;
            }
            Ok(())
        }

        async fn enumerate_at(
            &self,
            _at: i64,
            _callback: &mut (dyn FnMut(VersionRecord) -> Result<()> + Send),
        ) -> Result<()> {
            unreachable!("not used")
        }
    }

    // Seed enough rows to cross at least two BATCH_SIZE
    // boundaries so the cancel check between batches has a
    // chance to fire after the mock signals cancellation.
    let total = BATCH_SIZE * 3;
    let mut recs = Vec::with_capacity(total);
    for i in 0..total {
        recs.push(ver(
            &format!("f{i:06}.bin"),
            "",
            1,
            i64::try_from(i).unwrap(),
            false,
        ));
    }

    let cancel = CancellationToken::new();
    let mock = CancelAfterN {
        records: recs,
        cancel: cancel.clone(),
        // Fire cancel just past the first batch so the
        // post-batch cancel check (at record BATCH_SIZE * 2)
        // surfaces the cancellation. The post-walk flush
        // then lands whatever the in-flight batch holds.
        threshold: BATCH_SIZE + 10,
    };

    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let mut sink = RecordingSink::default();
    let err = enumerate(
        &mock,
        SourceMode::Flat,
        &[],
        &[],
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .expect_err("cancellation must surface");
    assert!(matches!(err, crate::core::error::CrabError::Cancelled));

    // Every row the callback saw before the batch boundary
    // (BATCH_SIZE rows) must have landed from the in-flight
    // flush. The exact count depends on where the cancel
    // fired relative to the batch boundary, but we must see
    // at least BATCH_SIZE rows — the batch flush fires
    // before the cancel check.
    let mut count = 0;
    journal
        .iter_entries_sorted_by_time(|_| {
            count += 1;
            Ok(())
        })
        .unwrap();
    assert!(
        count >= BATCH_SIZE,
        "expected at least {BATCH_SIZE} rows flushed, got {count}"
    );
}

#[tokio::test]
async fn first_event_carries_versioning_flag() {
    // The first emitted event (and every subsequent event)
    // must carry the versioning flag — downstream consumers
    // rely on it to switch progress bar styles.
    let recs = vec![ver("a.bin", "v1", 10, 100, false)];
    let mock = MockVersioned { records: recs };

    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    enumerate(
        &mock,
        SourceMode::Versioned,
        &[],
        &[],
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    let events = sink.events();
    assert!(!events.is_empty(), "at least one event must fire");
    assert!(
        events.iter().all(|e| e.versioning),
        "every event must carry versioning=true in Versioned mode"
    );
}

#[tokio::test]
async fn empty_include_matches_everything() {
    // Enumerate's contract diverges from core PatternFilter:
    // empty include matches every key. Guard the invariant.
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    for name in &["a.bin", "b.txt", "c.md", "d.log"] {
        fs::write(src.join(name), b"x").unwrap();
    }

    let into = tmp.path().join("repo");
    fs::create_dir_all(&into).unwrap();
    let mut journal = Journal::open(&into).unwrap();

    let list = LocalVersionedList::new(src.clone());
    let cancel = CancellationToken::new();
    let mut sink = RecordingSink::default();

    let stats = enumerate(
        &list,
        SourceMode::Flat,
        &[],
        &[],
        None,
        None,
        &mut journal,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();

    assert_eq!(stats.kept, 4);
}
