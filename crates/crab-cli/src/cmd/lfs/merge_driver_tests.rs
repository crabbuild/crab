use super::*;

fn pointer_bytes(content: &[u8]) -> (Vec<u8>, String) {
    let oid: [u8; 32] = Sha256::digest(content).into();
    let pointer = LfsPointer {
        oid,
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    (pointer.serialize(), hex_encode(&oid))
}

fn write_cached_object(repo_root: &Path, content: &[u8]) -> String {
    let (_pointer, oid_hex) = pointer_bytes(content);
    let local_path = repo_root
        .join(".git")
        .join("lfs")
        .join("objects")
        .join(&oid_hex[..2])
        .join(&oid_hex[2..4])
        .join(&oid_hex);
    fs::create_dir_all(local_path.parent().unwrap()).unwrap();
    fs::write(local_path, content).unwrap();
    oid_hex
}

fn read_cached_object(repo_root: &Path, pointer_bytes: &[u8]) -> Vec<u8> {
    let pointer = LfsPointer::parse(pointer_bytes).unwrap();
    let oid_hex = hex_encode(&pointer.oid);
    let local_path = repo_root
        .join(".git")
        .join("lfs")
        .join("objects")
        .join(&oid_hex[..2])
        .join(&oid_hex[2..4])
        .join(&oid_hex);
    fs::read(local_path).unwrap()
}

#[test]
fn missing_options_are_rejected() {
    let err = merge_driver_paths(&LfsMergeDriverOptions::default()).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn format_percent_sequences_matches_git_lfs_rules() {
    let replacements = HashMap::from([
        ("A".to_owned(), "current".to_owned()),
        ("B".to_owned(), "other file".to_owned()),
        ("P".to_owned(), "some ' output \" file".to_owned()),
    ]);

    assert_eq!(
        format_percent_sequences("merge-foo %A %%A", &replacements),
        "merge-foo current %A"
    );
    assert_eq!(
        format_percent_sequences("merge-foo >%B", &replacements),
        "merge-foo >'other file'"
    );
    assert_eq!(
        format_percent_sequences("merge-foo %P", &replacements),
        "merge-foo 'some '\\'' output \" file'"
    );
    assert_eq!(
        format_percent_sequences("merge-foo %Z done", &replacements),
        "merge-foo  done"
    );
}

#[test]
fn clean_merged_content_writes_pointer_and_local_object() {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join(".git")).unwrap();

    let pointer = clean_merged_content(repo.path(), b"merged\n", None).unwrap();

    assert_eq!(read_cached_object(repo.path(), &pointer), b"merged\n");
}

#[cfg(unix)]
#[test]
fn merge_driver_runs_custom_program_and_cleans_output() {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join(".git")).unwrap();
    let ancestor = repo.path().join("ancestor.txt");
    let current = repo.path().join("current.txt");
    let other = repo.path().join("other.txt");
    let output = repo.path().join("output.txt");
    fs::write(&ancestor, b"base\n").unwrap();
    fs::write(&current, b"ours\n").unwrap();
    fs::write(&other, b"theirs\n").unwrap();

    let exit = run_lfs_merge_driver_in(
        repo.path(),
        LfsMergeDriverOptions {
            ancestor: Some(ancestor.display().to_string()),
            current: Some(current.display().to_string()),
            other: Some(other.display().to_string()),
            marker_size: 12,
            output: Some(output.display().to_string()),
            program: Some("cat %A %B >%D".to_owned()),
        },
        None,
        None,
    )
    .unwrap();

    assert_eq!(exit, ExitCode::SUCCESS);
    let output_pointer = fs::read(output).unwrap();
    assert_eq!(
        read_cached_object(repo.path(), &output_pointer),
        b"ours\ntheirs\n"
    );
}

#[cfg(unix)]
#[test]
fn merge_driver_resolves_pointer_inputs_from_local_cache() {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join(".git")).unwrap();
    let ancestor = repo.path().join("ancestor.txt");
    let current = repo.path().join("current.txt");
    let other = repo.path().join("other.txt");
    let output = repo.path().join("output.txt");
    fs::write(&ancestor, b"base\n").unwrap();
    let (current_pointer, _current_oid) = pointer_bytes(b"ours\n");
    write_cached_object(repo.path(), b"ours\n");
    fs::write(&current, current_pointer).unwrap();
    fs::write(&other, b"theirs\n").unwrap();

    run_lfs_merge_driver_in(
        repo.path(),
        LfsMergeDriverOptions {
            ancestor: Some(ancestor.display().to_string()),
            current: Some(current.display().to_string()),
            other: Some(other.display().to_string()),
            marker_size: 12,
            output: Some(output.display().to_string()),
            program: Some("cat %A >%D".to_owned()),
        },
        None,
        None,
    )
    .unwrap();

    let output_pointer = fs::read(output).unwrap();
    assert_eq!(read_cached_object(repo.path(), &output_pointer), b"ours\n");
}

#[cfg(unix)]
#[test]
fn merge_driver_returns_merge_program_exit_code_after_cleaning() {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join(".git")).unwrap();
    let ancestor = repo.path().join("ancestor.txt");
    let current = repo.path().join("current.txt");
    let other = repo.path().join("other.txt");
    let output = repo.path().join("output.txt");
    fs::write(&ancestor, b"base\n").unwrap();
    fs::write(&current, b"ours\n").unwrap();
    fs::write(&other, b"theirs\n").unwrap();

    let exit = run_lfs_merge_driver_in(
        repo.path(),
        LfsMergeDriverOptions {
            ancestor: Some(ancestor.display().to_string()),
            current: Some(current.display().to_string()),
            other: Some(other.display().to_string()),
            marker_size: 12,
            output: Some(output.display().to_string()),
            program: Some("printf conflict >%D; exit 3".to_owned()),
        },
        None,
        None,
    )
    .unwrap();

    assert_eq!(exit, ExitCode::from(3));
    let output_pointer = fs::read(output).unwrap();
    assert_eq!(
        read_cached_object(repo.path(), &output_pointer),
        b"conflict"
    );
}
