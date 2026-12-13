use super::*;
use tempfile::TempDir;

fn sample_inputs() -> PlanInputs {
    PlanInputs {
        source_url: "s3://src/data".into(),
        target_url: "crab://dst/repo".into(),
        source_prefix: "data/".into(),
        target_prefix: "repo/".into(),
        dest_prefix: "imported/data".into(),
        source_mode: SourceModeTag::Versioned,
        window_secs: Some(3600),
        snapshot_at: None,
        since_epoch: Some(1_700_000_000),
        until_epoch: Some(1_800_000_000),
        branch: "main".into(),
        include: vec!["*.bin".into(), "models/**".into()],
        exclude: vec!["*.tmp".into()],
        track: vec!["*.safetensors".into()],
        lfs_source: "resolve".into(),
        lfs_objects: "s3://src/lfs".into(),
    }
}

fn entry(
    path: &str,
    version_id: &str,
    size: u64,
    last_modified: i64,
    state: EntryState,
) -> ImportEntry {
    ImportEntry {
        relative_path: path.into(),
        version_id: version_id.into(),
        size,
        etag: None,
        last_modified,
        is_delete_marker: false,
        state,
    }
}

#[test]
fn open_creates_journal_dir_and_schema() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    assert_eq!(journal.path(), tmp.path().join(".crab/import-journal.db"));
    assert!(journal.path().exists());
    // Reopening the same path should be a no-op on schema.
    drop(journal);
    let _ = Journal::open(tmp.path()).unwrap();
}

#[test]
fn record_plan_round_trips_through_load_plan() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();

    let inputs = sample_inputs();
    let recorded = journal.record_plan(&inputs, 1_750_000_000).unwrap();

    let loaded = journal.load_plan().unwrap().expect("plan row");
    assert_eq!(loaded.inputs, recorded.inputs);
    assert_eq!(loaded.plan_checksum, recorded.plan_checksum);
    assert_eq!(loaded.inputs, inputs);
    assert_eq!(loaded.plan_checksum, inputs.checksum());
}

#[test]
fn open_rejects_retired_v1_shape_without_mutation() {
    let tmp = TempDir::new().unwrap();
    let crab_dir = tmp.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();
    let db_path = crab_dir.join("import-journal.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE plan (
                plan_id        INTEGER PRIMARY KEY CHECK (plan_id = 1),
                source_url     TEXT NOT NULL,
                target_url     TEXT NOT NULL,
                source_prefix  TEXT NOT NULL,
                target_prefix  TEXT NOT NULL,
                source_mode    INTEGER NOT NULL,
                window_secs    INTEGER,
                snapshot_at    INTEGER,
                since_epoch    INTEGER,
                until_epoch    INTEGER,
                branch         TEXT NOT NULL,
                include_json   TEXT NOT NULL,
                exclude_json   TEXT NOT NULL,
                track_json     TEXT NOT NULL,
                plan_checksum  BLOB NOT NULL,
                created_at     INTEGER NOT NULL
            );
            CREATE TABLE journal_meta (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            INSERT INTO journal_meta (key, value) VALUES ('schema_version', '1');",
    )
    .unwrap();

    let mut inputs = sample_inputs();
    inputs.dest_prefix.clear();
    inputs.lfs_source = "fail".into();
    inputs.lfs_objects.clear();
    conn.execute(
        "INSERT INTO plan (
                plan_id, source_url, target_url, source_prefix, target_prefix,
                source_mode, window_secs, snapshot_at, since_epoch, until_epoch,
                branch, include_json, exclude_json, track_json, plan_checksum, created_at
            ) VALUES (
                1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
            )",
        rusqlite::params![
            &inputs.source_url,
            &inputs.target_url,
            &inputs.source_prefix,
            &inputs.target_prefix,
            inputs.source_mode.as_i64(),
            inputs.window_secs.map(|s| i64::try_from(s).unwrap()),
            inputs.snapshot_at,
            inputs.since_epoch,
            inputs.until_epoch,
            &inputs.branch,
            serialize_list(&inputs.include),
            serialize_list(&inputs.exclude),
            serialize_list(&inputs.track),
            vec![0_u8; 32],
            1_750_000_000_i64,
        ],
    )
    .unwrap();
    drop(conn);

    assert!(Journal::open(tmp.path()).is_err());
    let conn = Connection::open(&db_path).unwrap();
    let columns = conn
        .prepare("PRAGMA table_info(plan)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(!columns.iter().any(|column| column == "dest_prefix"));
}

#[test]
fn verify_plan_accepts_matching_inputs() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    let inputs = sample_inputs();
    journal.record_plan(&inputs, 0).unwrap();

    // Same inputs with include globs in a different order must
    // still verify thanks to the sort in `checksum()`.
    let mut shuffled = inputs.clone();
    shuffled.include.reverse();
    shuffled.exclude.reverse();
    shuffled.track.reverse();
    journal.verify_plan(&shuffled).unwrap();
}

#[test]
fn verify_plan_errors_on_drift() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    let inputs = sample_inputs();
    journal.record_plan(&inputs, 0).unwrap();

    let mut drifted = inputs.clone();
    drifted.branch = "release".into();

    let err = journal.verify_plan(&drifted).unwrap_err();
    assert!(
        matches!(err, CrabError::ImportPlanMismatch { .. }),
        "expected ImportPlanMismatch, got {err:?}"
    );
}

#[test]
fn verify_plan_errors_on_lfs_policy_drift() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    let inputs = sample_inputs();
    journal.record_plan(&inputs, 0).unwrap();

    let mut drifted = inputs.clone();
    drifted.lfs_source = "skip".into();

    let err = journal.verify_plan(&drifted).unwrap_err();
    assert!(
        matches!(err, CrabError::ImportPlanMismatch { .. }),
        "expected ImportPlanMismatch, got {err:?}"
    );
}

#[test]
fn upsert_entry_batch_stores_multiple_rows() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();

    let batch = vec![
        entry("a.bin", "", 10, 100, EntryState::Pending),
        entry("b.bin", "", 20, 200, EntryState::Pending),
        entry("c.bin", "", 30, 300, EntryState::Pending),
    ];
    journal.upsert_entry_batch(&batch).unwrap();

    // A second batch of the same keys with new sizes replaces.
    let batch2 = vec![entry("b.bin", "", 999, 200, EntryState::Pending)];
    journal.upsert_entry_batch(&batch2).unwrap();

    let mut collected: Vec<ImportEntry> = Vec::new();
    journal
        .iter_entries_sorted_by_time(|e| {
            collected.push(e);
            Ok(())
        })
        .unwrap();
    assert_eq!(collected.len(), 3);
    let b = collected
        .iter()
        .find(|e| e.relative_path == "b.bin")
        .unwrap();
    assert_eq!(b.size, 999);
}

#[test]
fn claim_next_pending_returns_largest_first_then_none() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();

    let batch = vec![
        entry("small.bin", "", 10, 100, EntryState::Pending),
        entry("large.bin", "", 1000, 200, EntryState::Pending),
        entry("mid.bin", "", 500, 300, EntryState::Pending),
    ];
    journal.upsert_entry_batch(&batch).unwrap();

    let claimed1 = journal.claim_next_pending().unwrap().unwrap();
    assert_eq!(claimed1.relative_path, "large.bin");
    assert_eq!(claimed1.state, EntryState::InProgress);

    let claimed2 = journal.claim_next_pending().unwrap().unwrap();
    assert_eq!(claimed2.relative_path, "mid.bin");

    let claimed3 = journal.claim_next_pending().unwrap().unwrap();
    assert_eq!(claimed3.relative_path, "small.bin");

    assert!(journal.claim_next_pending().unwrap().is_none());
}

#[test]
fn reset_retryable_to_pending_retries_failed_and_in_progress() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();

    let mut hash = [0u8; 32];
    hash[0] = 7;
    let batch = vec![
        entry("pending.bin", "", 10, 100, EntryState::Pending),
        entry("claimed.bin", "", 20, 200, EntryState::InProgress),
        entry(
            "failed.bin",
            "",
            30,
            300,
            EntryState::Failed {
                message: "transient read error".into(),
            },
        ),
        entry(
            "staged.bin",
            "",
            40,
            400,
            EntryState::Staged { file_hash: hash },
        ),
    ];
    journal.upsert_entry_batch(&batch).unwrap();

    assert_eq!(journal.reset_retryable_to_pending().unwrap(), 2);

    let mut states = std::collections::BTreeMap::new();
    journal
        .iter_entries_sorted_by_time(|entry| {
            states.insert(entry.relative_path, entry.state);
            Ok(())
        })
        .unwrap();

    assert_eq!(states["pending.bin"], EntryState::Pending);
    assert_eq!(states["claimed.bin"], EntryState::Pending);
    assert_eq!(states["failed.bin"], EntryState::Pending);
    assert!(matches!(
        states["staged.bin"],
        EntryState::Staged { file_hash: _ }
    ));
}

#[test]
fn mark_staged_transitions_state_and_stores_file_hash() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    journal
        .upsert_entry_batch(&[entry("a.bin", "v1", 10, 0, EntryState::Pending)])
        .unwrap();

    let mut hash = [0u8; 32];
    hash[0] = 0xAB;
    hash[31] = 0xCD;
    journal.mark_staged("a.bin", "v1", hash).unwrap();

    let mut got: Option<ImportEntry> = None;
    journal
        .iter_entries_sorted_by_time(|e| {
            got = Some(e);
            Ok(())
        })
        .unwrap();
    let got = got.unwrap();
    assert_eq!(got.state, EntryState::Staged { file_hash: hash });
}

#[test]
fn mark_staged_lfs_roundtrips_resolution_state() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    journal
        .upsert_entry_batch(&[entry("a.bin", "v1", 10, 0, EntryState::Pending)])
        .unwrap();

    let mut file_hash = [0u8; 32];
    file_hash[0] = 0xAB;
    let mut oid = [0u8; 32];
    oid[31] = 0xCD;
    let resolution = LfsResolution { oid, size: 123 };

    journal
        .mark_staged_lfs("a.bin", "v1", file_hash, &resolution)
        .unwrap();

    let mut got = Vec::new();
    journal
        .iter_staged_lfs_resolutions(|row| {
            got.push(row);
            Ok(())
        })
        .unwrap();

    assert_eq!(
        got,
        vec![StagedLfsResolution {
            relative_path: "a.bin".into(),
            version_id: "v1".into(),
            file_hash,
            resolution,
        }]
    );

    let mut entries = Vec::new();
    journal
        .iter_entries_sorted_by_time(|entry| {
            entries.push(entry);
            Ok(())
        })
        .unwrap();
    assert_eq!(entries[0].size, 123);
}

#[test]
fn plain_mark_staged_clears_previous_lfs_resolution_state() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    journal
        .upsert_entry_batch(&[entry("a.bin", "", 10, 0, EntryState::Pending)])
        .unwrap();

    let lfs_hash = [1u8; 32];
    let resolution = LfsResolution {
        oid: [2u8; 32],
        size: 42,
    };
    journal
        .mark_staged_lfs("a.bin", "", lfs_hash, &resolution)
        .unwrap();

    let plain_hash = [3u8; 32];
    journal.mark_staged("a.bin", "", plain_hash).unwrap();

    let mut got = Vec::new();
    journal
        .iter_staged_lfs_resolutions(|row| {
            got.push(row);
            Ok(())
        })
        .unwrap();
    assert!(got.is_empty());
}

#[test]
fn mark_failed_transitions_state_and_stores_message() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    journal
        .upsert_entry_batch(&[entry("a.bin", "", 10, 0, EntryState::Pending)])
        .unwrap();

    journal
        .mark_failed("a.bin", "", "connection reset")
        .unwrap();
    let mut got: Option<ImportEntry> = None;
    journal
        .iter_entries_sorted_by_time(|e| {
            got = Some(e);
            Ok(())
        })
        .unwrap();
    match got.unwrap().state {
        EntryState::Failed { message } => assert_eq!(message, "connection reset"),
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn mark_skipped_stores_reason_slug() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    journal
        .upsert_entry_batch(&[entry("p.bin", "", 10, 0, EntryState::Pending)])
        .unwrap();

    journal
        .mark_skipped("p.bin", "", SkipReason::LfsPointer)
        .unwrap();

    let mut got: Option<ImportEntry> = None;
    journal
        .iter_entries_sorted_by_time(|e| {
            got = Some(e);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        got.unwrap().state,
        EntryState::Skipped {
            reason: SkipReason::LfsPointer
        }
    );
}

#[test]
fn versioned_composite_pk_allows_two_versions_of_same_path() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();

    let batch = vec![
        entry("model.safetensors", "v1", 100, 100, EntryState::Pending),
        entry("model.safetensors", "v2", 200, 200, EntryState::Pending),
    ];
    journal.upsert_entry_batch(&batch).unwrap();

    let mut collected = Vec::new();
    journal
        .iter_entries_sorted_by_time(|e| {
            collected.push((e.relative_path.clone(), e.version_id.clone(), e.size));
            Ok(())
        })
        .unwrap();

    assert_eq!(
        collected,
        vec![
            ("model.safetensors".to_string(), "v1".to_string(), 100),
            ("model.safetensors".to_string(), "v2".to_string(), 200),
        ]
    );

    // Re-upserting (path, v1) replaces; (path, v2) stays put.
    let repl = vec![entry(
        "model.safetensors",
        "v1",
        111,
        100,
        EntryState::Pending,
    )];
    journal.upsert_entry_batch(&repl).unwrap();

    let mut after = Vec::new();
    journal
        .iter_entries_sorted_by_time(|e| {
            after.push((e.version_id.clone(), e.size));
            Ok(())
        })
        .unwrap();
    assert_eq!(
        after,
        vec![("v1".to_string(), 111), ("v2".to_string(), 200)]
    );
}

#[test]
fn iter_entries_sorted_by_time_is_deterministic() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    let batch = vec![
        entry("c.bin", "", 1, 300, EntryState::Pending),
        entry("a.bin", "", 1, 100, EntryState::Pending),
        entry("b.bin", "", 1, 200, EntryState::Pending),
        // Two rows at the same timestamp resolve by path then version_id.
        entry("same-a.bin", "v2", 1, 200, EntryState::Pending),
        entry("same-a.bin", "v1", 1, 200, EntryState::Pending),
    ];
    journal.upsert_entry_batch(&batch).unwrap();

    let mut ordered = Vec::new();
    journal
        .iter_entries_sorted_by_time(|e| {
            ordered.push((
                e.last_modified,
                e.relative_path.clone(),
                e.version_id.clone(),
            ));
            Ok(())
        })
        .unwrap();

    assert_eq!(
        ordered,
        vec![
            (100, "a.bin".to_string(), "".to_string()),
            (200, "b.bin".to_string(), "".to_string()),
            (200, "same-a.bin".to_string(), "v1".to_string()),
            (200, "same-a.bin".to_string(), "v2".to_string()),
            (300, "c.bin".to_string(), "".to_string()),
        ]
    );
}

#[test]
fn drop_file_deletes_main_and_sidecars() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    journal
        .upsert_entry_batch(&[entry("a.bin", "", 10, 0, EntryState::Pending)])
        .unwrap();

    let main = journal.path().to_path_buf();
    let wal = sibling_path(&main, "-wal");
    let shm = sibling_path(&main, "-shm");

    // WAL mode should have produced the sidecars by the time we
    // land here (the writes above go through the WAL first).
    assert!(main.exists(), "main db should exist");
    // -wal/-shm exist while WAL is live. They may vanish if the
    // OS already checkpointed, which is fine — the test only
    // asserts they're gone at the end.

    journal.drop_file().unwrap();

    assert!(!main.exists(), "main db should be removed");
    assert!(!wal.exists(), "wal sidecar should be removed");
    assert!(!shm.exists(), "shm sidecar should be removed");
}

#[test]
fn close_checkpoints_and_releases_connection() {
    let tmp = TempDir::new().unwrap();
    let journal = Journal::open(tmp.path()).unwrap();
    journal
        .upsert_entry_batch(&[entry("a.bin", "", 10, 0, EntryState::Pending)])
        .unwrap();

    let path = journal.path().to_path_buf();
    journal.close().unwrap();

    // After close, the file remains on disk (close is not drop_file).
    assert!(path.exists());
    // And reopening must succeed (schema marker check passes).
    let _ = Journal::open(tmp.path()).unwrap();
}

#[test]
fn canonical_checksum_is_stable_across_list_orderings() {
    let mut a = sample_inputs();
    let mut b = sample_inputs();
    b.include.reverse();
    b.exclude.reverse();
    b.track.reverse();
    assert_eq!(a.checksum(), b.checksum());

    // Mutating any canonical field changes the checksum.
    a.branch = "dev".into();
    assert_ne!(a.checksum(), b.checksum());
}
