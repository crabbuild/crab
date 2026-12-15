use super::*;
use std::io::Write;
use std::process::Stdio;

use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crab_git::lfs_pointer::LfsPointer;

#[test]
fn has_glob_metachar_detects_patterns() {
    assert!(has_glob_metachar("assets/*.bin"));
    assert!(has_glob_metachar("assets/file?.bin"));
    assert!(has_glob_metachar("assets/[ab].bin"));
    assert!(!has_glob_metachar("assets/file.bin"));
}

#[test]
fn checkout_options_reject_multiple_conflict_stages() {
    let options = LfsCheckoutOptions {
        base: true,
        ours: true,
        ..LfsCheckoutOptions::default()
    };

    assert!(checkout_stage(&options).is_err());
}

#[test]
fn checkout_options_reject_to_without_conflict_stage() {
    let options = LfsCheckoutOptions {
        to: Some("ours.dat".to_owned()),
        paths: vec!["asset.bin".to_owned()],
        ..LfsCheckoutOptions::default()
    };

    assert!(checkout_stage(&options).is_err());
}

#[test]
fn checkout_options_reject_conflict_stage_without_to() {
    let options = LfsCheckoutOptions {
        ours: true,
        paths: vec!["asset.bin".to_owned()],
        ..LfsCheckoutOptions::default()
    };

    assert!(checkout_stage(&options).is_err());
}

#[test]
fn checkout_options_accept_conflict_stage_with_to() {
    let options = LfsCheckoutOptions {
        ours: true,
        to: Some("ours.dat".to_owned()),
        paths: vec!["asset.bin".to_owned()],
        ..LfsCheckoutOptions::default()
    };

    assert_eq!(checkout_stage(&options).unwrap(), Some(ConflictStage::Ours));
}

#[test]
fn normalizes_repo_relative_paths() {
    let normalized = normalize_repo_relative_path(Path::new("dir/../asset.bin")).unwrap();
    assert_eq!(repo_path_string(&normalized).unwrap(), "asset.bin");
    assert!(normalize_repo_relative_path(Path::new("../asset.bin")).is_err());
}

#[test]
fn checkout_conflict_resolves_selected_stage_to_output() {
    let repo = temp_git_repo();
    let base_pointer = write_lfs_pointer_blob(repo.path(), b"base\n");
    let ours_pointer = write_lfs_pointer_blob(repo.path(), b"ours\n");
    let theirs_pointer = write_lfs_pointer_blob(repo.path(), b"theirs\n");
    write_conflict_index(
        repo.path(),
        "asset.bin",
        &base_pointer.blob_oid,
        &ours_pointer.blob_oid,
        &theirs_pointer.blob_oid,
    );
    let output = repo.path().join("ours.dat");

    checkout_conflict(
        repo.path(),
        Path::new("asset.bin"),
        &output,
        ConflictStage::Ours,
    )
    .unwrap();

    assert_eq!(fs::read(output).unwrap(), b"ours\n");
}

#[test]
fn checkout_file_restores_missing_file_from_index() {
    let repo = temp_git_repo();
    let pointer = write_lfs_pointer_blob(repo.path(), b"content\n");
    write_index_entry(repo.path(), "asset.bin", &pointer.blob_oid);

    let checked_out = checkout_file(repo.path(), Path::new("asset.bin")).unwrap();

    assert!(checked_out);
    assert_eq!(
        fs::read(repo.path().join("asset.bin")).unwrap(),
        b"content\n"
    );
}

#[test]
fn checkout_in_materializes_from_the_explicit_repository() {
    let repo = temp_git_repo();
    let pointer = write_lfs_pointer_blob(repo.path(), b"content\n");
    write_index_entry(repo.path(), "asset.bin", &pointer.blob_oid);
    fs::write(repo.path().join("asset.bin"), &pointer.bytes).unwrap();

    run_lfs_checkout_in(
        repo.path(),
        LfsCheckoutOptions {
            paths: vec!["asset.bin".to_owned()],
            ..LfsCheckoutOptions::default()
        },
    )
    .unwrap();

    assert_eq!(
        fs::read(repo.path().join("asset.bin")).unwrap(),
        b"content\n"
    );
}

#[test]
fn checkout_file_does_not_overwrite_materialized_content() {
    let repo = temp_git_repo();
    let pointer = write_lfs_pointer_blob(repo.path(), b"content\n");
    write_index_entry(repo.path(), "asset.bin", &pointer.blob_oid);
    fs::write(repo.path().join("asset.bin"), b"edited\n").unwrap();

    let checked_out = checkout_file(repo.path(), Path::new("asset.bin")).unwrap();

    assert!(!checked_out);
    assert_eq!(
        fs::read(repo.path().join("asset.bin")).unwrap(),
        b"edited\n"
    );
}

#[test]
fn checkout_file_skips_missing_local_content() {
    let repo = temp_git_repo();
    let pointer = write_lfs_pointer_blob(repo.path(), b"content\n");
    write_index_entry(repo.path(), "asset.bin", &pointer.blob_oid);
    fs::remove_file(local_lfs_object_path(repo.path(), &pointer.oid_hex)).unwrap();
    fs::write(repo.path().join("asset.bin"), &pointer.bytes).unwrap();

    let checked_out = checkout_file(repo.path(), Path::new("asset.bin")).unwrap();

    assert!(!checked_out);
    assert_eq!(
        fs::read(repo.path().join("asset.bin")).unwrap(),
        pointer.bytes
    );
}

#[test]
fn checkout_file_rejects_corrupt_local_content() {
    let repo = temp_git_repo();
    let pointer = write_lfs_pointer_blob(repo.path(), b"content\n");
    write_index_entry(repo.path(), "asset.bin", &pointer.blob_oid);
    fs::write(
        local_lfs_object_path(repo.path(), &pointer.oid_hex),
        b"corrupt\n",
    )
    .unwrap();
    fs::write(repo.path().join("asset.bin"), &pointer.bytes).unwrap();

    let error = checkout_file(repo.path(), Path::new("asset.bin")).unwrap_err();

    assert!(matches!(error, CrabError::LfsObjectCorrupt { .. }));
    assert_eq!(
        fs::read(repo.path().join("asset.bin")).unwrap(),
        pointer.bytes
    );
}

struct PointerBlob {
    blob_oid: String,
    oid_hex: String,
    bytes: Vec<u8>,
}

fn temp_git_repo() -> TempDir {
    let repo = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .unwrap();
    assert!(status.success());
    repo
}

fn write_lfs_pointer_blob(repo_root: &Path, content: &[u8]) -> PointerBlob {
    let oid: [u8; 32] = Sha256::digest(content).into();
    let oid_hex = hex_encode(&oid);
    let pointer = LfsPointer {
        oid,
        size: content.len() as u64,
        extensions: Vec::new(),
    }
    .serialize();
    let local_path = local_lfs_object_path(repo_root, &oid_hex);
    fs::create_dir_all(local_path.parent().unwrap()).unwrap();
    fs::write(local_path, content).unwrap();

    let pointer_path = repo_root.join(format!("{oid_hex}.pointer"));
    fs::write(&pointer_path, &pointer).unwrap();
    let output = Command::new("git")
        .args(["hash-object", "-w"])
        .arg(&pointer_path)
        .current_dir(repo_root)
        .output()
        .unwrap();
    assert!(output.status.success());

    PointerBlob {
        blob_oid: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        oid_hex,
        bytes: pointer,
    }
}

fn local_lfs_object_path(repo_root: &Path, oid_hex: &str) -> PathBuf {
    repo_root
        .join(".git")
        .join("lfs")
        .join("objects")
        .join(&oid_hex[..2])
        .join(&oid_hex[2..4])
        .join(oid_hex)
}

fn write_index_entry(repo_root: &Path, path: &str, blob_oid: &str) {
    let mut child = Command::new("git")
        .args(["update-index", "--index-info"])
        .current_dir(repo_root)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let input = format!("100644 {blob_oid}\t{path}\n");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
}

fn write_conflict_index(
    repo_root: &Path,
    path: &str,
    base_oid: &str,
    ours_oid: &str,
    theirs_oid: &str,
) {
    let mut child = Command::new("git")
        .args(["update-index", "--index-info"])
        .current_dir(repo_root)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let input = format!(
        "100644 {base_oid} 1\t{path}\n100644 {ours_oid} 2\t{path}\n100644 {theirs_oid} 3\t{path}\n"
    );
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
}
