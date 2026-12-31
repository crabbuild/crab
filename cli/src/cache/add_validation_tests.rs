use super::*;

fn stat() -> gix_index::entry::Stat {
    gix_index::entry::Stat {
        mtime: gix_index::entry::stat::Time { secs: 1, nsecs: 2 },
        ctime: gix_index::entry::stat::Time { secs: 3, nsecs: 4 },
        dev: 5,
        ino: 6,
        uid: 7,
        gid: 8,
        size: 9,
    }
}

#[test]
fn cache_round_trip_preserves_literal_path_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(ADD_VALIDATIONS_FILENAME);
    let literal_path = b"model-\xff.bin".to_vec();
    let token = validation_token(&literal_path, b"oid", b"pointer", 0o100_644, &stat(), 9);
    let mut cache = AddValidationCache::open(&path).unwrap();

    cache.upsert(&[(literal_path.clone(), token)]).unwrap();

    assert_eq!(
        cache
            .contains_batch(&[(&literal_path, &token), (b"model.bin", &token)])
            .unwrap(),
        HashSet::from([literal_path])
    );
}

#[test]
fn cache_upsert_batches_large_requests() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(ADD_VALIDATIONS_FILENAME);
    let mut cache = AddValidationCache::open(&path).unwrap();
    let rows = (0..600_u16)
        .map(|index| {
            let mut path = b"file-".to_vec();
            path.extend_from_slice(&index.to_le_bytes());
            (path, [index as u8; 32])
        })
        .collect::<Vec<_>>();

    cache.upsert(&rows).unwrap();

    let entries = rows
        .iter()
        .map(|(path, token)| (path.as_slice(), token))
        .collect::<Vec<_>>();
    let hits = cache.contains_batch(&entries).unwrap();
    assert_eq!(hits.len(), rows.len());
    assert!(rows.iter().all(|(path, _)| hits.contains(path)));
}

#[test]
fn cache_batch_lookup_requires_exact_token() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(ADD_VALIDATIONS_FILENAME);
    let mut cache = AddValidationCache::open(&path).unwrap();
    let literal_path = b"model.bin".to_vec();
    let token = [7; 32];
    let wrong_token = [8; 32];
    cache.upsert(&[(literal_path.clone(), token)]).unwrap();

    let entries = [(literal_path.as_slice(), &wrong_token)];
    assert!(cache.contains_batch(&entries).unwrap().is_empty());
}

#[test]
fn validation_token_binds_exact_stat_and_pointer() {
    let base = stat();
    let token = validation_token(b"model.bin", b"oid", b"pointer", 0o100_644, &base, 9);
    let mut changed = base;
    changed.ctime.nsecs += 1;

    assert_ne!(
        token,
        validation_token(b"model.bin", b"oid", b"pointer", 0o100_644, &changed, 9)
    );
    assert_ne!(
        token,
        validation_token(b"model.bin", b"oid", b"other", 0o100_644, &base, 9)
    );
    assert_ne!(
        token,
        validation_token(b"other.bin", b"oid", b"pointer", 0o100_644, &base, 9)
    );
}

#[test]
fn cache_requires_supported_change_time() {
    let mut supported = stat();
    supported.ctime.nsecs = 4;
    let mut coarse = supported;
    coarse.ctime.nsecs = 0;

    #[cfg(unix)]
    {
        assert!(stat_is_cacheable(&supported));
        assert!(!stat_is_cacheable(&coarse));
    }
    #[cfg(not(unix))]
    {
        assert!(!stat_is_cacheable(&supported));
        assert!(!stat_is_cacheable(&coarse));
    }
}

#[test]
fn cache_rejects_non_v1_schema() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(ADD_VALIDATIONS_FILENAME);
    let connection = Connection::open(&path).unwrap();
    connection.pragma_update(None, "user_version", 2).unwrap();
    drop(connection);

    let error = AddValidationCache::open(&path)
        .err()
        .expect("non-v1 cache must be rejected");

    assert!(error.to_string().contains("expected v1"));
}
