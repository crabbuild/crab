use super::*;
use tempfile::TempDir;

#[test]
fn write_atomic_creates_file_at_final_path() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("subdir/out.txt");
    let run_id = Uuid::now_v7();

    write_atomic(&path, b"hello", run_id, 0o644).unwrap();

    let bytes = fs::read(&path).unwrap();
    assert_eq!(bytes, b"hello");
    // Sidecar should be gone after successful rename.
    assert!(!sidecar_path(&path, run_id).exists());
}

#[test]
fn write_atomic_overwrites_existing_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("out.txt");
    fs::write(&path, b"stale").unwrap();

    let run_id = Uuid::now_v7();
    write_atomic(&path, b"fresh", run_id, 0o644).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"fresh");
}

#[test]
fn file_publication_rejects_directories_and_preserves_their_contents() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("output");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("keep"), b"original").unwrap();
    let run_id = Uuid::now_v7();

    let result = write_atomic(&path, b"replacement", run_id, 0o644);

    assert_eq!(
        (
            matches!(result, Err(CrabError::Io(_))),
            fs::read(path.join("keep")).unwrap(),
            sidecar_path(&path, run_id).exists(),
        ),
        (true, b"original".to_vec(), false),
    );
}

#[test]
fn streaming_read_failure_preserves_target_and_discards_partial_sidecar() {
    struct Interrupted {
        delivered: bool,
    }
    impl Read for Interrupted {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.delivered {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "source stopped",
                ));
            }
            self.delivered = true;
            buffer[0] = b'x';
            Ok(1)
        }
    }
    let directory = TempDir::new().unwrap();
    let target = directory.path().join("model.bin");
    fs::write(&target, b"keep model").unwrap();
    let id = Uuid::now_v7();
    let error =
        write_atomic_from_reader(&target, Interrupted { delivered: false }, id, 0o644).unwrap_err();
    assert!(
        matches!(error, CrabError::Io(source) if source.kind() == std::io::ErrorKind::UnexpectedEof)
    );
    assert_eq!(
        (
            fs::read(target).unwrap(),
            sidecar_path(&directory.path().join("model.bin"), id).exists()
        ),
        (b"keep model".to_vec(), false)
    );
}

#[test]
fn sidecar_path_uses_run_id_suffix() {
    let run_id = Uuid::now_v7();
    let final_path = Path::new("dir/out.txt");
    let sidecar = sidecar_path(final_path, run_id);
    let name = sidecar.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("out.txt.crab.tmp."));
    assert!(name.contains(&run_id.to_string()));
}

#[test]
fn write_directory_atomic_creates_tree() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("data");
    let run_id = Uuid::now_v7();

    write_directory_atomic(
        &dir,
        &[
            (PathBuf::from("a.txt"), b"a".to_vec(), 0o644),
            (PathBuf::from("nested/b.txt"), b"b".to_vec(), 0o644),
        ],
        run_id,
    )
    .unwrap();

    assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"a");
    assert_eq!(fs::read(dir.join("nested/b.txt")).unwrap(), b"b");
    assert!(!sidecar_path(&dir, run_id).exists());
}

#[test]
fn write_directory_atomic_replaces_existing_directory() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("data");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("stale.txt"), b"stale").unwrap();

    let run_id = Uuid::now_v7();
    write_directory_atomic(
        &dir,
        &[(PathBuf::from("fresh.txt"), b"fresh".to_vec(), 0o644)],
        run_id,
    )
    .unwrap();

    assert!(!dir.join("stale.txt").exists());
    assert_eq!(fs::read(dir.join("fresh.txt")).unwrap(), b"fresh");
}

#[test]
fn sidecar_is_removed_after_successful_rename() {
    // This is effectively the "crash after sidecar write but
    // before rename leaves final path untouched" invariant's
    // positive case: a successful run leaves no sidecar behind.
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("out.txt");
    let run_id = Uuid::now_v7();

    write_atomic(&path, b"x", run_id, 0o644).unwrap();
    let sidecar = sidecar_path(&path, run_id);
    assert!(!sidecar.exists());
    assert!(path.exists());
}

#[test]
fn write_directory_atomic_rejects_absolute_paths() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("data");
    let run_id = Uuid::now_v7();

    let err = write_directory_atomic(
        &dir,
        &[(PathBuf::from("/abs/path"), b"x".to_vec(), 0o644)],
        run_id,
    )
    .unwrap_err();
    assert!(matches!(err, CrabError::StageOutMalformed { .. }));
}

#[test]
fn materialize_directory_rejects_traversal_before_writing() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("data");
    let run_id = Uuid::now_v7();
    let manifest = vec![crate::cache::TreeManifestEntry {
        path: "../escape.txt".to_owned(),
        kind: "file".to_owned(),
        hash: format!("b3:{}", "ab".repeat(32)),
        size: 1,
        mode: 0o644,
    }];

    assert!(materialize_directory(&dir, &manifest, tmp.path(), run_id).is_err());
    assert!(!tmp.path().join("escape.txt").exists());
    assert!(!sidecar_path(&dir, run_id).exists());
}
