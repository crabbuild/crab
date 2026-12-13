use super::*;

#[test]
fn confirmed_absence_stays_in_the_captured_tree_after_root_replacement() {
    use std::io::Write as _;

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cache");
    let pinned = Directory::root(&root, true).unwrap();
    std::fs::rename(&root, temporary.path().join("moved")).unwrap();
    let relative = Path::new("chunks/aa/entry");
    let mut replacement = TemporaryFile::new(&root, &root.join(relative)).unwrap();
    replacement.file.write_all(b"foreign").unwrap();
    replacement.commit().unwrap();

    assert!(pinned.confirm_absent(relative).unwrap());
    assert_eq!(std::fs::read(root.join(relative)).unwrap(), b"foreign");
}

#[test]
fn live_temporary_replacement_is_neither_published_nor_removed() {
    use std::io::Write as _;
    for publish in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("cache");
        let destination = root.join("entry");
        let pending = TemporaryFile::new(&root, &destination).unwrap();
        let mut writer = pending.file();
        writer.write_all(b"owned").unwrap();
        let path = root.join(pending.name().unwrap());
        let moved = root.join("moved");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        if publish {
            assert!(
                pending.commit().is_err(),
                "published a substituted cache temporary"
            );
        } else {
            drop(pending);
        }
        assert!(
            path.exists(),
            "cancellation removed a substituted cache temporary"
        );
        assert_eq!(std::fs::read(path).unwrap(), b"replacement");
        assert_eq!(std::fs::read(moved).unwrap(), b"owned");
        assert!(!destination.exists());
    }
}

use std::io::{Read as _, Write as _};

#[test]
fn sibling_publications_wait_for_the_parent_namespace() {
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::Duration;

    for sync_identity in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("cache");
        let destination = root.join("entry");
        let pending = TemporaryFile::new(&root, &destination).unwrap();
        pending.file().write_all(b"cached bytes").unwrap();
        let directory = File::open(&root).unwrap();
        FileExt::lock_exclusive(&directory).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let started = Arc::clone(&barrier);
        let (send, receive) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            started.wait();
            let result = if sync_identity {
                pending.sync_identity().and_then(|()| pending.commit())
            } else {
                pending.commit()
            };
            send.send(result).unwrap();
        });
        barrier.wait();
        let early = receive.recv_timeout(Duration::from_millis(100));
        FileExt::unlock(&directory).unwrap();
        let waited = early.is_err();
        let result =
            early.unwrap_or_else(|_| receive.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();
        assert_eq!(
            (waited, result.is_ok(), std::fs::read(&destination).ok()),
            (true, true, Some(b"cached bytes".to_vec()))
        );
    }
}

#[test]
fn operations_from_one_pinned_root_have_independent_namespace_locks() {
    let temporary = tempfile::tempdir().unwrap();
    let root = Directory::root(&temporary.path().join("cache"), true).unwrap();
    for relative in ["entry", "child/entry"] {
        let (first, _) = root.descendant_parent(Path::new(relative), true).unwrap();
        let (second, _) = root.descendant_parent(Path::new(relative), true).unwrap();
        let guard = first.mutation().unwrap();
        assert!(
            matches!(second.mutation(), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
        );
        drop(guard);
        let _guard = second.mutation().unwrap();
        assert!(
            matches!(first.mutation(), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }
}

use std::os::unix::fs::symlink;

#[test]
fn parent_swap_cannot_redirect_atomic_publication() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("chunks/entry");
    let mut pending = TemporaryFile::new(&root, &path).unwrap();
    pending.file.write_all(b"cached").unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("entry"), b"untouched").unwrap();
    std::fs::rename(root.join("chunks"), root.join("moved")).unwrap();
    symlink(&outside, root.join("chunks")).unwrap();
    pending.commit().unwrap();
    assert_eq!(std::fs::read(outside.join("entry")).unwrap(), b"untouched");
    assert_eq!(std::fs::read(root.join("moved/entry")).unwrap(), b"cached");
}

#[test]
fn read_handle_and_lease_survive_path_replacement_together() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("chunks/entry");
    let mut pending = TemporaryFile::new(&root, &path).unwrap();
    pending.file.write_all(b"original").unwrap();
    pending.commit().unwrap();
    let mut reader = open_read(&root, &path).unwrap();
    let mut replacement = TemporaryFile::new(&root, &path).unwrap();
    replacement.file.write_all(b"replacement").unwrap();
    replacement.commit().unwrap();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"original");
}

#[test]
fn copy_on_write_git_pack_is_independent_from_its_cache_source() {
    let temporary = tempfile::tempdir().unwrap();
    let cache_path = temporary.path().join("cache");
    let target_path = temporary.path().join("target");
    let cache = Directory::root(&cache_path, true).unwrap();
    let mut source = TemporaryFile::new_at(&cache, Path::new("pack")).unwrap();
    source.file.write_all(b"verified pack bytes").unwrap();
    source.commit().unwrap();
    let source_file = cache.open_read(Path::new("pack")).unwrap();

    let target = Directory::root(&target_path, true).unwrap();
    let mut destination = TemporaryFile::new_at(&target, Path::new("pack")).unwrap();
    let copied_on_write = destination.copy_on_write_from(&source_file).unwrap();
    if !copied_on_write {
        return;
    }
    destination.commit().unwrap();

    std::fs::write(target_path.join("pack"), b"changed destination").unwrap();
    assert_eq!(
        std::fs::read(cache_path.join("pack")).unwrap(),
        b"verified pack bytes"
    );
}

#[test]
fn abandoned_temporary_is_removed_from_its_pinned_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let pending = TemporaryFile::new(&root, &root.join("chunks/entry")).unwrap();
    std::fs::rename(root.join("chunks"), root.join("moved")).unwrap();
    drop(pending);
    assert_eq!(std::fs::read_dir(root.join("moved")).unwrap().count(), 0);
}

#[test]
fn intermediate_symlink_and_parent_traversal_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    Directory::root(&root, true).unwrap();
    symlink(tmp.path(), root.join("chunks")).unwrap();
    for path in [root.join("chunks/entry"), root.join("../entry")] {
        assert!(matches!(
            open_read(&root, &path),
            Err(CacheError::UnsafeRoot { .. })
        ));
    }
}

#[test]
fn locked_entry_is_a_nonblocking_miss() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("chunks/entry");
    TemporaryFile::new(&root, &path).unwrap().commit().unwrap();
    let owner = OpenOptions::new().write(true).open(&path).unwrap();
    assert!(owner.try_lock_exclusive().unwrap());
    assert!(
        matches!(open_read(&root, &path), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
    );
}

#[test]
fn eviction_retains_an_active_read_descriptor() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let path = root.join("chunks/entry");
    TemporaryFile::new(&root, &path).unwrap().commit().unwrap();
    let reader = open_read(&root, &path).unwrap();
    assert!(
        matches!(remove_file(&root, &path), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
    );
    assert!(path.exists());
    drop(reader);
    remove_file(&root, &path).unwrap();
    assert!(!path.exists());
}

#[test]
fn verification_excludes_publication_and_releases_both_locks() {
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::Duration;

    for fail in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cache");
        let relative = Path::new("chunks/entry");
        let path = root.join(relative);
        let original = TemporaryFile::new(&root, &path).unwrap();
        original.file().write_all(b"original").unwrap();
        original.commit().unwrap();
        let replacement = TemporaryFile::new(&root, &path).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let started = Arc::clone(&barrier);
        let (send, receive) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            started.wait();
            send.send(replacement.commit()).unwrap();
        });
        let pinned = Directory::root(&root, false).unwrap();
        let result = pinned.remove_relative_if(relative, false, &mut |file| {
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            assert_eq!(data, b"original");
            barrier.wait();
            assert!(receive.recv_timeout(Duration::from_millis(100)).is_err());
            assert!(matches!(open_read(&root, &path), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock));
            if fail { Err(CacheError::Cancelled) } else { Ok(false) }
        });
        if fail {
            assert!(matches!(result, Err(CacheError::Cancelled)));
        } else {
            assert_eq!(result.unwrap(), None);
        }
        receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        drop(open_read(&root, &path).unwrap());
    }
}

#[test]
fn verification_and_unlink_keep_the_same_parent_after_root_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let replacement = tmp.path().join("replacement");
    let moved = tmp.path().join("moved");
    let relative = Path::new("chunks/entry");
    for (directory, data) in [(&root, b"bad".as_slice()), (&replacement, b"healthy")] {
        let mut file = TemporaryFile::new(directory, &directory.join(relative)).unwrap();
        file.file.write_all(data).unwrap();
        file.commit().unwrap();
    }
    let pinned = Directory::root(&root, false).unwrap();
    let removed = pinned
        .remove_relative_if(relative, false, &mut |file| {
            std::fs::rename(&root, &moved).unwrap();
            std::fs::rename(&replacement, &root).unwrap();
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            assert_eq!(data, b"bad");
            Ok(true)
        })
        .unwrap();
    assert_eq!(removed, Some(3));
    assert!(!moved.join(relative).exists());
    assert_eq!(std::fs::read(root.join(relative)).unwrap(), b"healthy");
}

#[test]
fn mutation_lock_is_shared_between_processes() {
    const FIXTURE_ROOT: &str = "CRAB_TEST_PRIVATE_FS_MUTATION_ROOT";
    if let Some(root) = std::env::var_os(FIXTURE_ROOT) {
        let root = PathBuf::from(root);
        let path = root.join("chunks/entry");
        assert!(
            matches!(remove_file(&root, &path), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let path = root.join("chunks/entry");
    TemporaryFile::new(&root, &path).unwrap().commit().unwrap();
    let (directory, _) = Directory::parent(&root, &path, false).unwrap();
    let mutation = directory.mutation().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "private_fs::platform::tests::mutation_lock_is_shared_between_processes",
            "--nocapture",
        ])
        .env(FIXTURE_ROOT, &root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(path.exists());
    drop(mutation);
    remove_file(&root, &path).unwrap();
    assert!(!path.exists());
}

#[test]
fn special_and_hard_linked_files_are_never_consumed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    Directory::root(&root, true).unwrap();
    let fifo = root.join("fifo");
    let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: fifo_name is a live NUL-terminated fixture path.
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    assert!(matches!(
        open_read(&root, &fifo),
        Err(CacheError::UnsafeRoot { .. })
    ));

    let body = root.join("body");
    TemporaryFile::new(&root, &body).unwrap().commit().unwrap();
    std::fs::hard_link(&body, tmp.path().join("other-name")).unwrap();
    assert!(matches!(
        open_read(&root, &body),
        Err(CacheError::UnsafeRoot { .. })
    ));
}
