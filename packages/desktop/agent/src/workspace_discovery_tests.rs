use super::*;
use tempfile::TempDir;

#[test]
fn test_pattern_matches_exact() {
    assert!(pattern_matches("node_modules", "node_modules"));
    assert!(!pattern_matches("node_modules", "node_module"));
    assert!(!pattern_matches("node_modules", "vendor"));
}

#[test]
fn test_pattern_matches_glob() {
    assert!(pattern_matches("*.log", "app.log"));
    assert!(!pattern_matches("*.log", "app.txt"));
    assert!(pattern_matches("build*", "build_output"));
    assert!(pattern_matches("te?t", "test"));
    assert!(!pattern_matches("te?t", "teest"));
}

#[test]
fn test_is_excluded() {
    let patterns = vec![
        "node_modules".to_owned(),
        "target".to_owned(),
        ".cache".to_owned(),
    ];
    assert!(is_excluded("node_modules", &patterns));
    assert!(is_excluded("target", &patterns));
    assert!(!is_excluded("src", &patterns));
}

#[tokio::test]
async fn test_discover_repos_basic() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Create two repos
    std::fs::create_dir_all(root.join("repo-a/.git")).unwrap();
    std::fs::create_dir_all(root.join("repo-b/.git")).unwrap();
    // Create a non-repo directory
    std::fs::create_dir_all(root.join("docs")).unwrap();
    // Create a nested repo
    std::fs::create_dir_all(root.join("nested/repo-c/.git")).unwrap();

    let params = DiscoverReposParams {
        root_path: root.to_string_lossy().into_owned(),
        max_depth: 3,
        exclude_patterns: vec![],
    };

    let result = discover_repos(params).await.unwrap();
    let repos = result["repos"].as_array().unwrap();

    assert_eq!(repos.len(), 3);

    let names: Vec<&str> = repos.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"repo-a"));
    assert!(names.contains(&"repo-b"));
    assert!(names.contains(&"repo-c"));
}

#[tokio::test]
async fn test_discover_repos_respects_max_depth() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Depth 1
    std::fs::create_dir_all(root.join("shallow/.git")).unwrap();
    // Depth 3 (too deep for max_depth=2)
    std::fs::create_dir_all(root.join("a/b/deep/.git")).unwrap();

    let params = DiscoverReposParams {
        root_path: root.to_string_lossy().into_owned(),
        max_depth: 2,
        exclude_patterns: vec![],
    };

    let result = discover_repos(params).await.unwrap();
    let repos = result["repos"].as_array().unwrap();

    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["name"].as_str().unwrap(), "shallow");
}

#[tokio::test]
async fn test_discover_repos_respects_exclude_patterns() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    std::fs::create_dir_all(root.join("good-repo/.git")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/hidden-repo/.git")).unwrap();
    std::fs::create_dir_all(root.join("target/another/.git")).unwrap();

    let params = DiscoverReposParams {
        root_path: root.to_string_lossy().into_owned(),
        max_depth: 3,
        exclude_patterns: vec!["node_modules".to_owned(), "target".to_owned()],
    };

    let result = discover_repos(params).await.unwrap();
    let repos = result["repos"].as_array().unwrap();

    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["name"].as_str().unwrap(), "good-repo");
}

#[tokio::test]
async fn test_discover_repos_git_file() {
    // Git worktrees use a `.git` file instead of a directory.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let repo_path = root.join("worktree-repo");
    std::fs::create_dir_all(&repo_path).unwrap();
    std::fs::write(repo_path.join(".git"), "gitdir: /some/other/path").unwrap();

    let params = DiscoverReposParams {
        root_path: root.to_string_lossy().into_owned(),
        max_depth: 3,
        exclude_patterns: vec![],
    };

    let result = discover_repos(params).await.unwrap();
    let repos = result["repos"].as_array().unwrap();

    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["name"].as_str().unwrap(), "worktree-repo");
}

#[tokio::test]
async fn test_discover_repos_does_not_recurse_into_found_repos() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // A repo with a nested repo inside — the nested one should NOT be found
    // because we stop recursing once we find a .git.
    std::fs::create_dir_all(root.join("parent-repo/.git")).unwrap();
    std::fs::create_dir_all(root.join("parent-repo/sub/nested-repo/.git")).unwrap();

    let params = DiscoverReposParams {
        root_path: root.to_string_lossy().into_owned(),
        max_depth: 5,
        exclude_patterns: vec![],
    };

    let result = discover_repos(params).await.unwrap();
    let repos = result["repos"].as_array().unwrap();

    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["name"].as_str().unwrap(), "parent-repo");
}

#[tokio::test]
async fn test_discover_repos_root_with_git_is_not_included() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // The root itself has .git — it should NOT be included in results
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("child-repo/.git")).unwrap();

    let params = DiscoverReposParams {
        root_path: root.to_string_lossy().into_owned(),
        max_depth: 3,
        exclude_patterns: vec![],
    };

    let result = discover_repos(params).await.unwrap();
    let repos = result["repos"].as_array().unwrap();

    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["name"].as_str().unwrap(), "child-repo");
}
