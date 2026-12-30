use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

use super::*;

#[test]
fn locator_error_converts_to_the_transparent_pack_variant() {
    let error = PackError::from(crate::pack_locator::PackLocatorError::InvalidPackLength {
        pack_len: 0,
        minimum: 12,
    });

    assert!(matches!(
        error,
        PackError::ReverseIndex {
            source: crate::pack_locator::PackLocatorError::InvalidPackLength { .. }
        }
    ));
}

fn pack_with_sha1(content: &[u8]) -> Vec<u8> {
    let mut hasher = Sha1::new();
    hasher.update(content);
    let hash = hasher.finalize();
    let mut pack = Vec::with_capacity(content.len() + PACK_SHA1_LEN);
    pack.extend_from_slice(content);
    pack.extend_from_slice(&hash);
    pack
}

fn git(args: &[&str], stdin: Option<&[u8]>) -> Vec<u8> {
    let mut child = Command::new("git")
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(input)
            .expect("write git stdin");
    }
    let output = child.wait_with_output().expect("wait for git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn pack_index_fixture() -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let git_dir = dir.path().join("source.git");
    git(
        &["init", "--bare", git_dir.to_str().expect("git path UTF-8")],
        None,
    );
    let oid = String::from_utf8(git(
        &[
            "--git-dir",
            git_dir.to_str().expect("git path UTF-8"),
            "hash-object",
            "-w",
            "--stdin",
        ],
        Some(b"pack index fixture\n"),
    ))
    .expect("object id UTF-8");
    let base = dir.path().join("fixture-pack");
    let pack_hash = String::from_utf8(git(
        &[
            "--git-dir",
            git_dir.to_str().expect("git path UTF-8"),
            "pack-objects",
            "--index-version=2",
            base.to_str().expect("pack base UTF-8"),
        ],
        Some(oid.as_bytes()),
    ))
    .expect("pack hash UTF-8")
    .trim()
    .to_owned();
    let idx_path = dir.path().join(format!("fixture-pack-{pack_hash}.idx"));
    (dir, idx_path, pack_hash)
}

#[test]
fn object_kinds_from_git_dir_returns_validated_kinds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let git_dir = dir.path().join("source.git");
    git(
        &["init", "--bare", git_dir.to_str().expect("git path UTF-8")],
        None,
    );
    let blob = String::from_utf8(git(
        &[
            "--git-dir",
            git_dir.to_str().expect("git path UTF-8"),
            "hash-object",
            "-w",
            "--stdin",
        ],
        Some(b"catalogued blob\n"),
    ))
    .expect("blob object id UTF-8")
    .trim()
    .to_owned();
    let tree_input = format!("100644 blob {blob}\tfile.txt\n");
    let tree = String::from_utf8(git(
        &[
            "--git-dir",
            git_dir.to_str().expect("git path UTF-8"),
            "mktree",
        ],
        Some(tree_input.as_bytes()),
    ))
    .expect("tree object id UTF-8")
    .trim()
    .to_owned();
    let object_ids = [
        gix_hash::ObjectId::from_hex(blob.as_bytes()).expect("blob object id"),
        gix_hash::ObjectId::from_hex(tree.as_bytes()).expect("tree object id"),
    ];

    let kinds = object_kinds_from_git_dir(&git_dir, &object_ids).expect("object kinds");

    assert_eq!(kinds.get(&object_ids[0]), Some(&gix_object::Kind::Blob));
    assert_eq!(kinds.get(&object_ids[1]), Some(&gix_object::Kind::Tree));

    git(
        &[
            "--git-dir",
            git_dir.to_str().expect("git path UTF-8"),
            "replace",
            "-f",
            &blob,
            &tree,
        ],
        None,
    );
    let physical = object_kinds_from_git_dir(&git_dir, &object_ids).expect("physical object kinds");
    assert_eq!(physical.get(&object_ids[0]), Some(&gix_object::Kind::Blob));
}

#[test]
fn object_kinds_from_git_dir_rejects_missing_objects() {
    let dir = tempfile::tempdir().expect("tempdir");
    let git_dir = dir.path().join("source.git");
    git(
        &["init", "--bare", git_dir.to_str().expect("git path UTF-8")],
        None,
    );
    let missing = gix_hash::ObjectId::from_hex(b"0000000000000000000000000000000000000000")
        .expect("missing object id");

    let error = object_kinds_from_git_dir(&git_dir, &[missing]).expect_err("missing object");

    assert!(matches!(error, PackError::ObjectKindQuery { .. }));
}

#[test]
fn object_kinds_from_git_dir_reports_repository_diagnostics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let object_id = gix_hash::ObjectId::from_hex(b"1111111111111111111111111111111111111111")
        .expect("object id");

    let error = object_kinds_from_git_dir(dir.path(), &[object_id])
        .expect_err("an uninitialized directory is not a Git repository");
    let PackError::ObjectKindQuery { detail, .. } = error else {
        panic!("expected object-kind query error");
    };

    assert!(detail.contains("not a git repository"), "{detail}");
}

#[test]
fn valid_pack_passes_sha1_verification() {
    let pack = pack_with_sha1(b"PACK valid content here");
    assert!(verify_pack_sha1(&pack).is_ok());
}

#[test]
fn corrupted_pack_fails_sha1_verification() {
    let mut pack = pack_with_sha1(b"PACK valid content here");
    pack[4] ^= 0x01;
    assert!(matches!(
        verify_pack_sha1(&pack),
        Err(PackError::Sha1Mismatch { .. })
    ));
}

#[test]
fn truncated_pack_fails_sha1_verification() {
    assert!(matches!(
        verify_pack_sha1(b"too short"),
        Err(PackError::TooShort { len: 9 })
    ));
}

#[test]
fn valid_pack_index_reports_corresponding_pack_checksum() {
    let (_dir, idx_path, pack_hash) = pack_index_fixture();

    assert_eq!(
        verify_pack_index_file(&idx_path).expect("valid pack index"),
        pack_hash
    );
}

#[test]
fn file_verification_computes_git_and_storage_hashes_in_one_pass() {
    let (_dir, idx_path, pack_hash) = pack_index_fixture();
    let pack_path = idx_path.with_extension("pack");
    let bytes = std::fs::read(&pack_path).expect("read fixture pack");
    let expected = (
        pack_hash,
        *blake3::hash(&bytes).as_bytes(),
        bytes.len() as u64,
    );

    assert_eq!(
        verify_and_hash_pack_file(&pack_path).expect("verify and hash pack"),
        expected
    );
}

#[test]
fn artifact_install_never_replaces_a_racing_winner() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("candidate");
    let target = dir.path().join("installed.idx");
    std::fs::write(&source, b"candidate").unwrap();
    std::fs::write(&target, b"winner").unwrap();
    assert!(install_artifact(&source, &target).is_err());
    assert_eq!(std::fs::read(target).unwrap(), b"winner");
}

#[test]
fn indexed_pack_install_reuses_verified_sidecars() {
    let (dir, idx_path, _pack_hash) = pack_index_fixture();
    let pack_path = idx_path.with_extension("pack");
    let reverse_path = idx_path.with_extension("rev");
    crate::pack_locator::write_pack_reverse_index(&idx_path, &reverse_path)
        .expect("write fixture reverse index");
    let pack_size = std::fs::metadata(&pack_path)
        .expect("fixture pack metadata")
        .len();
    let locations =
        crate::pack_locator::PackLocationIter::open(&idx_path, &reverse_path, pack_size)
            .expect("open fixture indexes");
    let object_count = locations.object_count();
    let canonical_id = blake3::hash(&std::fs::read(&pack_path).expect("read fixture pack"))
        .to_hex()
        .to_string();
    let destination = dir.path().join("installed");

    let installed = install_pack_files_from_paths(
        &destination,
        &pack_path,
        &idx_path,
        &reverse_path,
        &canonical_id,
        pack_size,
        object_count,
    )
    .expect("install indexed pack");

    assert_eq!(
        std::fs::read(&installed.idx_path).expect("read installed index"),
        std::fs::read(&idx_path).expect("read source index")
    );
    assert_eq!(
        std::fs::read(&installed.rev_path).expect("read installed reverse index"),
        std::fs::read(&reverse_path).expect("read source reverse index")
    );
    assert_eq!(
        std::fs::read(&installed.pack_path).expect("read installed pack"),
        std::fs::read(&pack_path).expect("read source pack")
    );
}

#[test]
fn indexed_pack_install_accepts_streamed_identity() {
    let (dir, idx_path, pack_hash) = pack_index_fixture();
    let pack_path = idx_path.with_extension("pack");
    let reverse_path = idx_path.with_extension("rev");
    crate::pack_locator::write_pack_reverse_index(&idx_path, &reverse_path)
        .expect("write fixture reverse index");
    let bytes = std::fs::read(&pack_path).expect("read fixture pack");
    let pack_size = bytes.len() as u64;
    let locations =
        crate::pack_locator::PackLocationIter::open(&idx_path, &reverse_path, pack_size)
            .expect("open fixture indexes");
    let git_sha1: [u8; PACK_SHA1_LEN] = locations
        .pack_checksum()
        .as_bytes()
        .try_into()
        .expect("fixture pack checksum is SHA-1");
    let identity = VerifiedPackIdentity {
        git_sha1,
        content_hash: *blake3::hash(&bytes).as_bytes(),
    };
    let destination = dir.path().join("installed-with-identity");

    let installed = install_pack_files_from_paths_with_verified_sidecars(
        &destination,
        &pack_path,
        &idx_path,
        &reverse_path,
        &blake3::hash(&bytes).to_hex(),
        pack_size,
        locations.object_count(),
        identity,
    )
    .expect("install indexed pack with streamed identity");

    assert_eq!(installed.git_sha1, pack_hash);
    assert_eq!(
        std::fs::read(&installed.pack_path).expect("read installed pack"),
        bytes
    );
}

#[test]
fn streamed_body_identity_does_not_bypass_sidecar_validation() {
    let (dir, idx_path, _) = pack_index_fixture();
    let pack_path = idx_path.with_extension("pack");
    let reverse_path = idx_path.with_extension("rev");
    crate::pack_locator::write_pack_reverse_index(&idx_path, &reverse_path).unwrap();
    let bytes = std::fs::read(&pack_path).unwrap();
    let pack_size = bytes.len() as u64;
    let locations =
        crate::pack_locator::PackLocationIter::open(&idx_path, &reverse_path, pack_size).unwrap();
    let identity = VerifiedPackIdentity {
        git_sha1: locations.pack_checksum().as_bytes().try_into().unwrap(),
        content_hash: *blake3::hash(&bytes).as_bytes(),
    };
    let object_count = locations.object_count();
    drop(locations);
    let canonical_id = blake3::hash(&bytes).to_hex().to_string();
    let mut index = std::fs::read(&idx_path).unwrap();
    *index.last_mut().unwrap() ^= 1;
    let corrupt_index = dir.path().join("corrupt.idx");
    std::fs::write(&corrupt_index, index).unwrap();

    for (ordinal, body_identity) in [None, Some(identity)].into_iter().enumerate() {
        let destination = dir.path().join(format!("rejected-{ordinal}"));
        let error = install_pack_files_from_paths_with_identity(
            &destination,
            &pack_path,
            &corrupt_index,
            &reverse_path,
            &canonical_id,
            pack_size,
            object_count,
            body_identity,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            PackError::ReverseIndex {
                source: crate::pack_locator::PackLocatorError::IndexChecksum { .. }
            }
        ));
        assert!(!destination.exists());
    }
}

#[test]
fn corrupted_pack_index_checksum_is_rejected() {
    let (dir, idx_path, _pack_hash) = pack_index_fixture();
    let mut bytes = std::fs::read(&idx_path).expect("read pack index");
    let last = bytes.last_mut().expect("pack index checksum byte");
    *last ^= 1;
    let corrupt_path = dir.path().join("corrupt.idx");
    std::fs::write(&corrupt_path, bytes).expect("write corrupt pack index");

    assert!(matches!(
        verify_pack_index_file(&corrupt_path),
        Err(PackError::IndexChecksumFailed { .. })
    ));
}

#[test]
fn canonical_pack_id_from_object_filename_extracts_content_hash() {
    let id = "a".repeat(64);
    let file_name = format!("pack-{id}.pack");

    assert_eq!(
        canonical_pack_id_from_object_filename(&file_name),
        Some(id.as_str())
    );
}

#[test]
fn canonical_pack_id_from_object_filename_rejects_noncanonical_names() {
    for file_name in [
        "",
        "pack-.pack",
        "pack-not-a-hash.pack",
        "pack-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.pack",
        "pack-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.idx",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.pack",
    ] {
        assert_eq!(
            canonical_pack_id_from_object_filename(file_name),
            None,
            "expected {file_name:?} to be rejected"
        );
    }
}

#[test]
fn install_pack_file_from_path_rejects_unsafe_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pack = dir.path().join("input.pack");
    std::fs::write(&pack, b"not a pack").expect("write pack");

    let err = install_pack_file_from_path(dir.path(), &pack, "../escape", 0)
        .expect_err("unsafe name should fail");
    assert!(matches!(err, PackError::InvalidCanonicalName { .. }));
}

#[test]
fn install_pack_file_from_path_rejects_invalid_pack_before_installing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pack = dir.path().join("input.pack");
    std::fs::write(&pack, b"not a pack").expect("write pack");

    let err = install_pack_file_from_path(dir.path(), &pack, "bad", 0)
        .expect_err("invalid pack should fail");
    assert!(matches!(err, PackError::InvalidPackFile { .. }));
    assert!(!dir.path().join("pack-bad.pack").exists());
    assert!(!dir.path().join("pack-bad.idx").exists());
}

#[test]
fn cancelled_indexer_removes_all_temporary_sidecars() {
    let (fixture, index, _) = pack_index_fixture();
    let source = index.with_extension("pack");
    let destination = fixture.path().join("cancelled-install");
    let result = install_pack_file_from_path_with_indexer(
        &destination,
        &source,
        "cancelled",
        0,
        None,
        |command, _input| {
            let args = command.get_args().collect::<Vec<_>>();
            let output = args.windows(2).find(|args| args[0] == "-o").unwrap()[1];
            std::fs::write(Path::new(output).with_extension("rev"), b"partial").unwrap();
            Err(PackError::Cancelled)
        },
    );
    assert_eq!(
        (
            matches!(result, Err(PackError::Cancelled)),
            std::fs::read_dir(destination).unwrap().count()
        ),
        (true, 0),
    );
}

#[cfg(unix)]
#[test]
fn verified_private_pack_install_reuses_source_inode() {
    use std::os::unix::fs::MetadataExt;

    let (fixture, index, _) = pack_index_fixture();
    let source = index.with_extension("pack");
    let bytes = std::fs::read(&source).unwrap();
    let identity = VerifiedPackIdentity {
        git_sha1: bytes[bytes.len() - PACK_SHA1_LEN..].try_into().unwrap(),
        content_hash: *blake3::hash(&bytes).as_bytes(),
    };
    let canonical = blake3::Hash::from_bytes(identity.content_hash)
        .to_hex()
        .to_string();
    let destination = fixture.path().join("private-install");
    let original = std::fs::metadata(&source).unwrap();
    let mut reused_source = false;
    let mut indexer = |command: Command, input| {
        let path = command.get_args().last().unwrap();
        let indexed = std::fs::metadata(path).unwrap();
        reused_source = (original.dev(), original.ino()) == (indexed.dev(), indexed.ino());
        native_index_pack(command, input)
    };
    install_pack_file_from_path_with_indexer(
        &destination,
        &source,
        &canonical,
        0,
        Some(identity),
        &mut indexer,
    )
    .unwrap();

    assert!(
        reused_source,
        "private verified pack was copied before indexing"
    );
}

#[test]
fn borrowed_pack_install_isolated_from_later_source_writes() {
    let (fixture, index, _) = pack_index_fixture();
    let bytes = std::fs::read(index.with_extension("pack")).unwrap();
    let source = fixture.path().join("writable-input.pack");
    std::fs::write(&source, &bytes).unwrap();
    let destination = fixture.path().join("borrowed-install");
    let installed = install_pack_file_from_path(&destination, &source, "borrowed", 0).unwrap();
    std::fs::write(source, b"caller rewrote its source after installation").unwrap();

    assert_eq!(std::fs::read(installed.pack_path).unwrap(), bytes);
}

#[test]
fn install_pack_file_always_returns_verified_reverse_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let git_dir = dir.path().join("source.git");
    git(
        &["init", "--bare", git_dir.to_str().expect("git path UTF-8")],
        None,
    );
    let oid = String::from_utf8(git(
        &[
            "--git-dir",
            git_dir.to_str().expect("git path UTF-8"),
            "hash-object",
            "-w",
            "--stdin",
        ],
        Some(b"installed object\n"),
    ))
    .expect("object id UTF-8");
    let base = dir.path().join("source-pack");
    let pack_hash = String::from_utf8(git(
        &[
            "--git-dir",
            git_dir.to_str().expect("git path UTF-8"),
            "pack-objects",
            "--index-version=2",
            base.to_str().expect("pack base UTF-8"),
        ],
        Some(oid.as_bytes()),
    ))
    .expect("pack id UTF-8");
    let source = dir
        .path()
        .join(format!("source-pack-{}.pack", pack_hash.trim()));
    let pack_dir = dir.path().join("installed");

    let installed =
        install_pack_file_from_path(&pack_dir, &source, "canonical", 0).expect("install pack");

    assert!(installed.rev_path.exists());
    crate::pack_locator::PackLocationIter::open(
        &installed.idx_path,
        &installed.rev_path,
        std::fs::metadata(&installed.pack_path)
            .expect("pack metadata")
            .len(),
    )
    .expect("verified reverse index");
}

#[test]
fn install_thin_pack_repairs_only_with_a_present_external_base() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base_data = vec![b'a'; 16 * 1024];
    let mut target_data = base_data.clone();
    target_data[7_000..7_100].fill(b'b');
    let base = crate::incoming_pack::object_id(gix_object::Kind::Blob, &base_data);
    let target = crate::incoming_pack::object_id(gix_object::Kind::Blob, &target_data);
    let incoming = crate::incoming_pack::IncomingPack::from_generated_objects(
        [(gix_object::Kind::Blob, target_data.clone())],
        dir.path(),
        crate::incoming_pack::ReceiveLimits {
            max_pack_bytes: 16 * 1024 * 1024,
            max_objects: 4,
            max_object_bytes: 2 * 1024 * 1024,
            max_inflated_bytes: 4 * 1024 * 1024,
            max_delta_depth: 8,
        },
        || false,
    )
    .expect("spool generated target");
    let prepared = incoming
        .prepare_with_external_delta_bases(
            dir.path(),
            16 * 1024 * 1024,
            &AtomicBool::new(false),
            &BTreeMap::from([(target, base)]),
            &BTreeMap::from([(
                target,
                crate::incoming_pack::ExternalDeltaBase::new(
                    base,
                    gix_object::Kind::Blob,
                    base_data.clone(),
                    0,
                ),
            )]),
            8,
            2 * 1024 * 1024,
        )
        .expect("prepare external thin pack")
        .expect("prepared pack");
    assert_eq!(prepared.external_delta_count(), 1);
    let thin_path = dir.path().join("thin.pack");
    std::fs::write(&thin_path, prepared.body().read().unwrap()).expect("write thin pack");

    let destination_git = dir.path().join("destination.git");
    git(
        &[
            "init",
            "--bare",
            destination_git.to_str().expect("destination path UTF-8"),
        ],
        None,
    );
    let written_base = git(
        &[
            "--git-dir",
            destination_git.to_str().expect("destination path UTF-8"),
            "hash-object",
            "-w",
            "--stdin",
        ],
        Some(&base_data),
    );
    assert_eq!(written_base, format!("{base}\n").into_bytes());
    let installed = install_thin_pack_file_from_path(
        &destination_git.join("objects/pack"),
        &thin_path,
        "incremental-thin",
        0,
    )
    .expect("repair thin pack");
    assert!(installed.pack_path.exists());
    assert_eq!(
        git(
            &[
                "--git-dir",
                destination_git.to_str().expect("destination path UTF-8"),
                "cat-file",
                "blob",
                &target.to_string(),
            ],
            None,
        ),
        target_data
    );

    let missing_base_git = dir.path().join("missing-base.git");
    git(
        &[
            "init",
            "--bare",
            missing_base_git.to_str().expect("missing-base path UTF-8"),
        ],
        None,
    );
    let error = install_thin_pack_file_from_path(
        &missing_base_git.join("objects/pack"),
        &thin_path,
        "incremental-thin",
        0,
    )
    .expect_err("missing thin base must fail closed");
    assert!(matches!(error, PackError::IndexPackFailed { .. }));
    assert!(
        !missing_base_git
            .join("objects/pack/pack-incremental-thin.pack")
            .exists()
    );

    let pack_dir = destination_git.join("objects/pack");
    let before = std::fs::read_dir(&pack_dir).unwrap().count();
    let expected = std::collections::BTreeSet::from([base, target]);
    let complete = [installed.pack_path];
    let install = |complete: &[PathBuf], expected: &std::collections::BTreeSet<_>| {
        install_thin_pack_with_content_identity(&pack_dir, &thin_path, complete, 0, expected)
    };
    let incomplete = std::collections::BTreeSet::from([target]);
    assert!(install(&complete, &incomplete).is_err());
    // The destination holds the base, but not in one of these packs.
    assert!(install(&[], &expected).is_err());
    assert_eq!(std::fs::read_dir(&pack_dir).unwrap().count(), before);
    let repaired = install(&complete, &expected).expect("install using repaired content identity");
    let hash = verify_and_hash_pack_file(&repaired.pack_path).unwrap().1;
    assert_eq!(
        repaired.pack_path.file_name().unwrap().to_str().unwrap(),
        format!("pack-{}.pack", blake3::Hash::from_bytes(hash).to_hex())
    );
    let repeated = install(&complete, &expected).expect("verified repeat installation");
    assert_eq!(repeated.pack_path, repaired.pack_path);
    let mut corrupt = std::fs::read(&repaired.idx_path).unwrap();
    corrupt[0] ^= 1;
    std::fs::remove_file(&repaired.idx_path).unwrap();
    std::fs::write(&repaired.idx_path, corrupt).unwrap();
    assert!(install(&complete, &expected).is_err());
}

#[test]
fn copy_pack_to_install_temp_places_copy_in_pack_dir() {
    let source_dir = tempfile::tempdir().expect("source tempdir");
    let pack_dir = tempfile::tempdir().expect("pack tempdir");
    let source = source_dir.path().join("input.pack");
    std::fs::write(&source, b"pack bytes").expect("write source pack");

    let copied = copy_pack_to_install_temp(pack_dir.path(), &source).expect("copy pack");

    assert_eq!(copied.path().parent(), Some(pack_dir.path()));
    assert_eq!(
        std::fs::read(copied.path()).expect("read copied pack"),
        b"pack bytes"
    );
    assert_eq!(
        std::fs::read(&source).expect("read source pack"),
        b"pack bytes"
    );
}
