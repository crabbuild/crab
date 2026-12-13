use super::*;

fn git_capture_with_input<const N: usize>(
    args: [&str; N],
    cwd: &Path,
    input: &[u8],
) -> Result<Vec<u8>> {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AuthServerError::Internal(format!("spawn git failed: {e}")))?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| AuthServerError::Internal("git stdin missing".to_owned()))?
        .write_all(input)
        .map_err(|e| AuthServerError::Internal(format!("write git stdin failed: {e}")))?;
    let output = child
        .wait_with_output()
        .map_err(|e| AuthServerError::Internal(format!("git wait failed: {e}")))?;
    if !output.status.success() {
        return Err(AuthServerError::Internal(format!(
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output.stdout)
}

#[test]
fn nul_paths_parse_git_paths_without_rewriting() {
    let paths = nul_paths(b"src/lib.rs\0docs/my file.md\0".to_vec()).unwrap();

    assert_eq!(
        paths,
        vec!["src/lib.rs".to_owned(), "docs/my file.md".to_owned()]
    );
}

#[test]
fn nul_paths_reject_unsafe_git_paths() {
    for raw in [
        b" src/lib.rs\0".as_slice(),
        b"src/lib.rs \0".as_slice(),
        b"/src/lib.rs\0".as_slice(),
        b"src//lib.rs\0".as_slice(),
        b"src/../secret\0".as_slice(),
        b"src/a\nb\0".as_slice(),
        b"src/\xff\0".as_slice(),
    ] {
        assert!(
            nul_paths(raw.to_vec()).is_err(),
            "expected {:?} to be rejected",
            raw
        );
    }
}

#[test]
fn publication_validation_rejects_malformed_reachable_tree() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let git_dir = temp.path().join("repo.git");
    run_git(["init", "--bare", path_str(&git_dir)?], None)?;

    let mut tree_body = b"199999 invalid\0".to_vec();
    tree_body.extend_from_slice(&[0; 20]);
    let tree = String::from_utf8(git_capture_with_input(
        ["hash-object", "--literally", "-w", "-t", "tree", "--stdin"],
        &git_dir,
        &tree_body,
    )?)
    .map_err(|_| invalid("test tree oid was not UTF-8"))?;
    let commit_body = format!(
        "tree {}\nauthor Test <test@example.com> 1700000000 +0000\ncommitter Test <test@example.com> 1700000000 +0000\n\nmalformed tree\n",
        tree.trim()
    );
    let commit = String::from_utf8(git_capture_with_input(
        [
            "hash-object",
            "--literally",
            "-w",
            "-t",
            "commit",
            "--stdin",
        ],
        &git_dir,
        commit_body.as_bytes(),
    )?)
    .map_err(|_| invalid("test commit oid was not UTF-8"))?;
    let updates = [PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: None,
        new_oid: commit.trim().to_owned(),
    }];

    validate_git_publication(&git_dir, &updates)
        .expect_err("strict publication validation must reject malformed objects");
    Ok(())
}
