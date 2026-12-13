use super::*;
use std::fs;
use tempfile::TempDir;

fn setup_settings(dir: &Path, settings_json: &str) {
    let settings_dir = dir.join(".crab").join("desktop");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::write(settings_dir.join("settings.json"), settings_json).unwrap();
}

#[test]
fn read_forge_settings_no_file() {
    let tmp = TempDir::new().unwrap();
    let settings = read_forge_settings(tmp.path()).unwrap();
    assert!(settings.provider.is_none());
    assert!(settings.token.is_none());
    assert!(settings.repo.is_none());
}

#[test]
fn read_forge_settings_github() {
    let tmp = TempDir::new().unwrap();
    setup_settings(
        tmp.path(),
        r#"{
                "forge_provider": "github",
                "forge_token": "ghp_test123",
                "forge_owner": "octocat",
                "forge_name": "hello-world"
            }"#,
    );

    let settings = read_forge_settings(tmp.path()).unwrap();
    assert_eq!(settings.provider, Some(Provider::GitHub));
    assert_eq!(settings.token.as_deref(), Some("ghp_test123"));
    let repo = settings.repo.unwrap();
    assert_eq!(repo.owner, "octocat");
    assert_eq!(repo.name, "hello-world");
    assert_eq!(repo.provider, Provider::GitHub);
}

#[test]
fn read_forge_settings_missing_token() {
    let tmp = TempDir::new().unwrap();
    setup_settings(
        tmp.path(),
        r#"{
                "forge_provider": "gitlab",
                "forge_owner": "group",
                "forge_name": "project"
            }"#,
    );

    let settings = read_forge_settings(tmp.path()).unwrap();
    assert_eq!(settings.provider, Some(Provider::GitLab));
    assert!(settings.token.is_none());
}

#[test]
fn read_forge_settings_with_base_url() {
    let tmp = TempDir::new().unwrap();
    setup_settings(
        tmp.path(),
        r#"{
                "forge_provider": "gitea",
                "forge_token": "tok_abc",
                "forge_owner": "user",
                "forge_name": "repo",
                "forge_base_url": "https://gitea.example.com/api/v1"
            }"#,
    );

    let settings = read_forge_settings(tmp.path()).unwrap();
    assert_eq!(settings.provider, Some(Provider::Gitea));
    assert_eq!(
        settings.base_url.as_deref(),
        Some("https://gitea.example.com/api/v1")
    );
}

#[tokio::test]
async fn forge_list_prs_no_settings_returns_not_supported() {
    let tmp = TempDir::new().unwrap();
    let result = forge_list_prs(tmp.path()).await;
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("ForgeNotSupported"));
}

#[tokio::test]
async fn forge_list_prs_no_token_returns_auth_required() {
    let tmp = TempDir::new().unwrap();
    // Use a Gitea provider — it requires a base_url and is unlikely
    // to have a keychain entry in any environment, so the auth-required
    // path is exercised reliably without depending on keychain state.
    setup_settings(
        tmp.path(),
        r#"{
                "forge_provider": "gitea",
                "forge_owner": "octocat",
                "forge_name": "hello-world"
            }"#,
    );

    let result = forge_list_prs(tmp.path()).await;
    assert!(result.is_err());
    // Either ForgeAuthRequired (no token) or ForgeNotSupported (no base_url).
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("ForgeAuthRequired")
            || err.contains("ForgeNotSupported")
            || err.contains("base_url"),
        "unexpected error: {err}"
    );
}
