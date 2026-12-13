use super::*;

#[test]
fn extract_host_https() {
    assert_eq!(
        extract_host("https://github.com/owner/repo.git"),
        Some("github.com".to_owned())
    );
}

#[test]
fn extract_host_ssh_scp() {
    assert_eq!(
        extract_host("git@github.com:owner/repo.git"),
        Some("github.com".to_owned())
    );
}

#[test]
fn extract_host_ssh_url() {
    assert_eq!(
        extract_host("ssh://git@gitlab.com/owner/repo.git"),
        Some("gitlab.com".to_owned())
    );
}

#[test]
fn extract_host_no_user_scp() {
    assert_eq!(
        extract_host("bitbucket.org:owner/repo.git"),
        Some("bitbucket.org".to_owned())
    );
}

#[test]
fn extract_host_case_insensitive() {
    assert_eq!(
        extract_host("https://GitHub.COM/owner/repo"),
        Some("github.com".to_owned())
    );
}

#[test]
fn extract_host_empty_returns_none() {
    assert_eq!(extract_host(""), None);
}

#[test]
fn local_and_object_store_remotes_have_no_forge_host() {
    for remote in [
        "/tmp/seed",
        "../seed",
        "./seed:backup",
        "file:///tmp/seed",
        "file://server/share/seed",
        "crab://bucket/repository",
        "s3://bucket/repository",
        "gs://bucket/repository",
        "az://account/container/repository",
        "helper::repository",
    ] {
        assert_eq!(extract_host(remote), None, "{remote}");
    }
}

#[cfg(windows)]
#[test]
fn windows_local_remotes_have_no_forge_host() {
    for remote in [
        "C:/fixtures/seed",
        r"C:\fixtures\seed",
        "D:seed",
        r"\\server\share\seed",
        r"\\?\C:\fixtures\seed",
        r"\\?\UNC\server\share\seed",
    ] {
        assert_eq!(extract_host(remote), None, "{remote}");
    }
}

#[test]
fn network_remotes_preserve_forge_hosts() {
    for remote in [
        "https://git.example.com/team/repository",
        "ssh://git@git.example.com:2222/team/repository",
        "git://git.example.com/team/repository",
        "git@git.example.com:team/repository",
        "git.example.com:team/repository",
    ] {
        assert_eq!(extract_host(remote).as_deref(), Some("git.example.com"));
    }
}

#[test]
fn match_known_github() {
    assert_eq!(match_known_host("github.com"), Some(Provider::GitHub));
}

#[test]
fn match_known_github_subdomain() {
    assert_eq!(
        match_known_host("enterprise.github.com"),
        Some(Provider::GitHub)
    );
}

#[test]
fn match_known_gitlab() {
    assert_eq!(match_known_host("gitlab.com"), Some(Provider::GitLab));
}

#[test]
fn match_known_bitbucket() {
    assert_eq!(match_known_host("bitbucket.org"), Some(Provider::Bitbucket));
}

#[test]
fn match_known_unknown_host() {
    assert_eq!(match_known_host("my-company.example.com"), None);
}

#[test]
fn detect_from_url_github_https() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(detect_from_url("https://github.com/owner/repo.git"));
    assert_eq!(result, Some(Provider::GitHub));
}

#[test]
fn detect_from_url_github_ssh() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(detect_from_url("git@github.com:owner/repo.git"));
    assert_eq!(result, Some(Provider::GitHub));
}

#[test]
fn detect_from_url_gitlab_https() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(detect_from_url("https://gitlab.com/group/project.git"));
    assert_eq!(result, Some(Provider::GitLab));
}

#[test]
fn detect_from_url_bitbucket_ssh() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(detect_from_url("git@bitbucket.org:team/repo.git"));
    assert_eq!(result, Some(Provider::Bitbucket));
}

#[test]
fn detect_from_url_empty() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(detect_from_url(""));
    assert_eq!(result, None);
}

#[test]
fn manual_override_reads_settings() {
    let dir = tempfile::tempdir().unwrap();
    let settings_dir = dir.path().join(".crab").join("desktop");
    std::fs::create_dir_all(&settings_dir).unwrap();
    std::fs::write(
        settings_dir.join("settings.json"),
        r#"{"forge_provider": "gitea"}"#,
    )
    .unwrap();

    let result = read_manual_override(dir.path());
    assert_eq!(result, Some(Provider::Gitea));
}

#[test]
fn manual_override_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let result = read_manual_override(dir.path());
    assert_eq!(result, None);
}

#[test]
fn manual_override_no_field() {
    let dir = tempfile::tempdir().unwrap();
    let settings_dir = dir.path().join(".crab").join("desktop");
    std::fs::create_dir_all(&settings_dir).unwrap();
    std::fs::write(settings_dir.join("settings.json"), r#"{"theme": "dark"}"#).unwrap();

    let result = read_manual_override(dir.path());
    assert_eq!(result, None);
}

// --- extract_owner_name tests ---

#[test]
fn extract_owner_name_https() {
    assert_eq!(
        extract_owner_name("https://github.com/chrislu/seaweedfs.git"),
        Some(("chrislu".to_owned(), "seaweedfs".to_owned()))
    );
}

#[test]
fn extract_owner_name_ssh_scp() {
    assert_eq!(
        extract_owner_name("git@github.com:octocat/hello-world.git"),
        Some(("octocat".to_owned(), "hello-world".to_owned()))
    );
}

#[test]
fn extract_owner_name_ssh_url() {
    assert_eq!(
        extract_owner_name("ssh://git@gitlab.com/group/project.git"),
        Some(("group".to_owned(), "project".to_owned()))
    );
}

#[test]
fn extract_owner_name_no_git_suffix() {
    assert_eq!(
        extract_owner_name("https://github.com/owner/repo"),
        Some(("owner".to_owned(), "repo".to_owned()))
    );
}

#[test]
fn extract_owner_name_empty() {
    assert_eq!(extract_owner_name(""), None);
}

#[test]
fn extract_owner_name_no_path() {
    assert_eq!(extract_owner_name("https://github.com/"), None);
}

// --- persist_forge_settings tests ---

#[test]
fn persist_creates_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    let forge = DetectedForge {
        provider: Provider::GitHub,
        owner: "octocat".to_owned(),
        name: "hello-world".to_owned(),
    };

    persist_forge_settings(dir.path(), &forge);

    let settings_path = dir
        .path()
        .join(".crab")
        .join("desktop")
        .join("settings.json");
    let content = std::fs::read_to_string(&settings_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed["forge_provider"], "github");
    assert_eq!(parsed["forge_owner"], "octocat");
    assert_eq!(parsed["forge_name"], "hello-world");
}

#[test]
fn persist_merges_with_existing_settings() {
    let dir = tempfile::tempdir().unwrap();
    let settings_dir = dir.path().join(".crab").join("desktop");
    std::fs::create_dir_all(&settings_dir).unwrap();
    std::fs::write(
        settings_dir.join("settings.json"),
        r#"{"theme": "dark", "forge_token": "ghp_existing"}"#,
    )
    .unwrap();

    let forge = DetectedForge {
        provider: Provider::GitHub,
        owner: "octocat".to_owned(),
        name: "hello-world".to_owned(),
    };

    persist_forge_settings(dir.path(), &forge);

    let content = std::fs::read_to_string(settings_dir.join("settings.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    // New fields written.
    assert_eq!(parsed["forge_provider"], "github");
    assert_eq!(parsed["forge_owner"], "octocat");
    assert_eq!(parsed["forge_name"], "hello-world");
    // Existing fields preserved.
    assert_eq!(parsed["theme"], "dark");
    assert_eq!(parsed["forge_token"], "ghp_existing");
}
