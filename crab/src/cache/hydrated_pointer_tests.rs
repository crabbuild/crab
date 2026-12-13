use super::*;
use std::io::Write;
use tempfile::tempdir;

fn write_file(path: &Path, bytes: &[u8]) {
    let mut file = std::fs::File::create(path).expect("create");
    file.write_all(bytes).expect("write");
    file.sync_all().expect("sync");
}

fn pointer_for(content: &[u8]) -> Vec<u8> {
    Pointer {
        file_hash: *blake3::hash(content).as_bytes(),
        size: content.len() as u64,
        shard_hint: None,
    }
    .serialize()
}

fn entry(path: &Path, content: &[u8]) -> Option<HydratedEntry> {
    entry_for_path(path, &pointer_for(content)).ok()
}

#[test]
fn load_missing_returns_empty() {
    let dir = tempdir().unwrap();
    let cache = HydratedPointerCache::load_sync(&dir.path().join("missing.sqlite"));
    assert!(cache.is_empty());
}

#[test]
fn load_corrupt_returns_empty() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("corrupt.sqlite");
    write_file(&path, b"not sqlite");
    assert!(HydratedPointerCache::load_sync(&path).is_empty());
}

#[cfg(unix)]
#[test]
fn update_load_roundtrip() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("content.bin");
    let path = dir.path().join("cache.sqlite");
    write_file(&file, b"content");
    let expected = entry(&file, b"content").unwrap();
    HydratedPointerCache::update_on_disk(&path, [("content.bin".to_owned(), expected.clone())])
        .unwrap();
    assert_eq!(HydratedPointerCache::count_on_disk(&path), 1);
    let loaded = HydratedPointerCache::load_sync(&path);
    let actual = loaded.get("content.bin").unwrap();
    assert_eq!(actual.stat_token, expected.stat_token);
    assert_eq!(decode_pointer(actual), decode_pointer(&expected));
}

#[cfg(unix)]
#[test]
fn update_on_disk_preserves_other_entries() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("content.bin");
    let path = dir.path().join("cache.sqlite");
    write_file(&file, b"content");
    let entry = entry(&file, b"content").unwrap();
    HydratedPointerCache::update_on_disk(&path, [("keep.bin".to_owned(), entry.clone())]).unwrap();
    HydratedPointerCache::update_on_disk(&path, [("new.bin".to_owned(), entry)]).unwrap();
    let loaded = HydratedPointerCache::load_sync(&path);
    assert_eq!(loaded.len(), 2);
    assert!(loaded.get("keep.bin").is_some());
    assert!(loaded.get("new.bin").is_some());
}

#[cfg(unix)]
#[test]
fn entry_for_path_reads_exact_metadata() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("content.bin");
    write_file(&path, b"hello world");
    let entry = entry(&path, b"hello world").unwrap();
    assert_eq!(entry.size, 11);
    assert!(matches_stat(&path, &entry));
}

#[cfg(unix)]
#[test]
fn matches_stat_detects_size_change() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("content.bin");
    write_file(&path, b"hello");
    let entry = entry(&path, b"hello").unwrap();
    write_file(&path, b"hello world");
    assert!(!matches_stat(&path, &entry));
}

#[cfg(unix)]
#[test]
fn matches_stat_detects_same_size_rewrite_with_restored_mtime() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("content.bin");
    write_file(&path, b"original");
    let original_mtime =
        filetime::FileTime::from_last_modification_time(&std::fs::metadata(&path).unwrap());
    let entry = entry(&path, b"original").unwrap();
    write_file(&path, b"modified");
    filetime::set_file_mtime(&path, original_mtime).unwrap();
    assert!(!matches_stat(&path, &entry));
}

#[cfg(unix)]
#[test]
fn matches_stat_returns_false_for_missing_file() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("content.bin");
    write_file(&path, b"content");
    let entry = entry(&path, b"content").unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(!matches_stat(&path, &entry));
}

#[cfg(unix)]
#[test]
fn decode_pointer_rejects_invalid_blob() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("content.bin");
    write_file(&path, b"content");
    let mut entry = entry(&path, b"content").unwrap();
    entry.pointer_bytes = b"not a pointer".to_vec();
    assert!(decode_pointer(&entry).is_none());
}

#[cfg(unix)]
#[test]
fn invalidate_on_disk_removes_only_selected_entries() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("content.bin");
    let path = dir.path().join("cache.sqlite");
    write_file(&file, b"content");
    let entry = entry(&file, b"content").unwrap();
    HydratedPointerCache::update_on_disk(
        &path,
        [("a".to_owned(), entry.clone()), ("b".to_owned(), entry)],
    )
    .unwrap();
    HydratedPointerCache::invalidate_on_disk(&path, ["a".to_owned()]).unwrap();
    let loaded = HydratedPointerCache::load_sync(&path);
    assert_eq!(loaded.len(), 1);
    assert!(loaded.get("a").is_none());
    assert!(loaded.get("b").is_some());
}

#[cfg(unix)]
#[test]
fn concurrent_updates_preserve_every_entry() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("content.bin");
    write_file(&file, b"content");
    let entry = entry(&file, b"content").unwrap();
    for iteration in 0..16 {
        let path = std::sync::Arc::new(dir.path().join(format!("cache-{iteration}.sqlite")));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let mut threads = Vec::new();
        for index in 0..16 {
            let path = std::sync::Arc::clone(&path);
            let barrier = std::sync::Arc::clone(&barrier);
            let entry = entry.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                HydratedPointerCache::update_on_disk(&path, [(format!("file-{index}.bin"), entry)])
            }));
        }
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        assert_eq!(HydratedPointerCache::load_sync(&path).len(), 16);
    }
}

#[test]
fn cache_rejects_non_v1_schema() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let connection = Connection::open(&path).unwrap();
    connection.pragma_update(None, "user_version", 2).unwrap();
    drop(connection);
    assert!(HydratedPointerCache::load_sync(&path).is_empty());
}
