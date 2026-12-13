use std::process::Command;

use super::*;

#[test]
fn annotated_tag_refs_at_skips_lightweight_tags() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");

    let tags = annotated_tag_refs_at(&git_dir).expect("tags");
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].name, "refs/tags/v1");
    assert_eq!(tags[0].tag_sha, git(repo.path(), &["rev-parse", "v1"]));
    assert_eq!(
        tags[0].peeled_commit,
        git(repo.path(), &["rev-parse", "v1^{}"])
    );
}

#[test]
fn peeled_tag_refs_at_returns_only_annotated_tags() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    let mut refs = BTreeMap::new();
    refs.insert(
        "refs/tags/v1".to_owned(),
        git(repo.path(), &["rev-parse", "v1"]),
    );
    refs.insert(
        "refs/tags/light".to_owned(),
        git(repo.path(), &["rev-parse", "light"]),
    );

    let peeled = peeled_tag_refs_at(&git_dir, &refs).expect("peeled refs");
    assert_eq!(peeled.len(), 1);
    assert_eq!(
        peeled.get("refs/tags/v1").map(String::as_str),
        Some(git(repo.path(), &["rev-parse", "v1^{}"]).as_str())
    );
}

#[test]
fn peeled_revision_targets_match_native_blob_tree_and_nested_tags() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    let blob = git(repo.path(), &["hash-object", "-w", "file.txt"]);
    let tree = git(repo.path(), &["rev-parse", "HEAD^{tree}"]);
    for (name, target) in [("blob-tag", blob.as_str()), ("tree-tag", tree.as_str())] {
        git(repo.path(), &["tag", "-a", name, target, "-m", name]);
    }
    git(
        repo.path(),
        &["tag", "-a", "nested-blob", "blob-tag", "-m", "nested"],
    );
    for raw_keys in [false, true] {
        let mut targets = BTreeMap::new();
        let mut expected = BTreeMap::new();
        for name in ["v1", "blob-tag", "tree-tag", "nested-blob", "light"] {
            let oid = git(repo.path(), &["rev-parse", name]);
            let key = if raw_keys {
                oid.clone()
            } else {
                format!("refs/tags/{name}")
            };
            targets.insert(key.clone(), oid);
            if name != "light" {
                expected.insert(
                    key,
                    git(repo.path(), &["rev-parse", &format!("{name}^{{}}")]),
                );
            }
        }
        assert_eq!(
            peeled_revision_targets_at(&git_dir, &targets).unwrap(),
            expected
        );
        if !raw_keys {
            assert_eq!(peeled_tag_refs_at(&git_dir, &targets).unwrap(), expected);
        }
    }
    let followed = annotated_tag_refs_strict_at(&git_dir).unwrap();
    assert_eq!(followed.len(), 1);
    assert_eq!(followed[0].name, "refs/tags/v1");
}

#[test]
fn frozen_revision_peeling_does_not_expand_manifest_tag_ref_scope() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    let tag = git(repo.path(), &["rev-parse", "v1"]);
    let commit = git(repo.path(), &["rev-parse", "v1^{}"]);
    let targets = BTreeMap::from([(tag.clone(), tag.clone())]);
    assert_eq!(
        (
            peeled_revision_targets_at(&git_dir, &targets).unwrap(),
            peeled_tag_refs_at(&git_dir, &targets).unwrap()
        ),
        (BTreeMap::from([(tag, commit)]), BTreeMap::new()),
    );
}

#[test]
fn strict_tag_discovery_rejects_missing_tag_object() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    let tag_oid = git(repo.path(), &["rev-parse", "refs/tags/v1"]);
    let object_path = git_dir
        .join("objects")
        .join(&tag_oid[..2])
        .join(&tag_oid[2..]);
    std::fs::remove_file(object_path).expect("remove loose tag object");

    let error = annotated_tag_refs_strict_at(&git_dir).expect_err("missing tag must fail");

    assert!(matches!(error, TagPeelError::MissingObject { .. }));
}

#[test]
fn strict_tag_discovery_rejects_unreadable_tag_ref() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    std::fs::write(git_dir.join("refs/tags/broken"), b"not-an-object-id\n")
        .expect("write malformed tag ref");

    let error = annotated_tag_refs_strict_at(&git_dir).expect_err("bad ref must fail");

    assert!(matches!(error, TagPeelError::ReadRef { .. }));
}

#[test]
fn strict_tag_discovery_rejects_malformed_tag_object() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    std::fs::write(repo.path().join("malformed.tag"), b"not a tag object\n")
        .expect("write malformed tag body");
    let malformed_oid = git(
        repo.path(),
        &[
            "hash-object",
            "--literally",
            "-t",
            "tag",
            "-w",
            "malformed.tag",
        ],
    );
    std::fs::write(
        git_dir.join("refs/tags/broken-tag"),
        format!("{malformed_oid}\n"),
    )
    .expect("write ref to malformed tag object");

    let error = annotated_tag_refs_strict_at(&git_dir).expect_err("bad tag must fail");

    assert!(matches!(error, TagPeelError::DecodeTag { .. }));
}

#[test]
fn strict_tag_discovery_rejects_excessive_tag_nesting() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    git(repo.path(), &["tag", "-a", "nested-0", "-m", "nested zero"]);
    for depth in 1..=10 {
        let name = format!("nested-{depth}");
        let target = format!("nested-{}", depth - 1);
        git(repo.path(), &["tag", "-a", &name, &target, "-m", &name]);
    }

    let error = annotated_tag_refs_strict_at(&git_dir).expect_err("deep tag must fail");

    assert!(matches!(error, TagPeelError::RecursionLimit { .. }));
}

#[test]
fn strict_tag_discovery_excludes_legitimate_non_candidates() {
    let repo = git_repo_with_tags();
    let git_dir = repo.path().join(".git");
    let blob_oid = git(repo.path(), &["hash-object", "-w", "file.txt"]);
    git(
        repo.path(),
        &["tag", "-a", "blob-tag", &blob_oid, "-m", "blob tag"],
    );
    git(
        repo.path(),
        &["symbolic-ref", "refs/tags/symbolic", "refs/heads/master"],
    );

    let tags = annotated_tag_refs_strict_at(&git_dir).expect("strict discovery");

    assert_eq!(
        tags.iter().map(|tag| tag.name.as_str()).collect::<Vec<_>>(),
        vec!["refs/tags/v1"]
    );
}

fn git_repo_with_tags() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    git(tmp.path(), &["init"]);
    git(tmp.path(), &["config", "user.name", "Crab Test"]);
    git(tmp.path(), &["config", "user.email", "crab@example.com"]);
    std::fs::write(tmp.path().join("file.txt"), b"hello\n").expect("write file");
    git(tmp.path(), &["add", "file.txt"]);
    git(tmp.path(), &["commit", "-m", "initial"]);
    git(tmp.path(), &["tag", "-a", "v1", "-m", "v1"]);
    git(tmp.path(), &["tag", "light"]);
    tmp
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
