use super::*;
use std::sync::{Mutex, MutexGuard};

static ENV_MUTEX: Mutex<()> = Mutex::new(());

// Holds ENV_MUTEX for the full scope because env vars are process-global
// and discovery reads them after setup.
struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    vars: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn set(vars: &[(&str, &str)]) -> Self {
        Self::apply(vars, &[])
    }

    fn clear(vars: &[&str]) -> Self {
        Self::apply(&[], vars)
    }

    fn apply(set_vars: &[(&str, &str)], clear_vars: &[&str]) -> Self {
        let lock = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let mut saved = Vec::new();
        for key in clear_vars {
            saved.push((key.to_string(), std::env::var(key).ok()));
            // SAFETY: ENV_MUTEX is held for the guard lifetime.
            unsafe { std::env::remove_var(key) };
        }
        for (key, value) in set_vars {
            saved.push((key.to_string(), std::env::var(key).ok()));
            // SAFETY: ENV_MUTEX is held for the guard lifetime.
            unsafe { std::env::set_var(key, value) };
        }
        EnvGuard {
            _lock: lock,
            vars: saved,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, original) in &self.vars {
            match original {
                // SAFETY: ENV_MUTEX is still held while restoring.
                Some(val) => unsafe { std::env::set_var(key, val) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }
}

#[test]
fn detect_provider_aws_crab_scheme() {
    assert_eq!(
        detect_provider("crab://bucket/repo"),
        Some(CloudProvider::Aws)
    );
}

#[test]
fn detect_provider_aws_s3_scheme() {
    assert_eq!(
        detect_provider("s3://bucket/repo"),
        Some(CloudProvider::Aws)
    );
}

#[test]
fn detect_provider_gcp() {
    assert_eq!(
        detect_provider("gs://bucket/repo"),
        Some(CloudProvider::Gcp)
    );
}

#[test]
fn detect_provider_azure() {
    assert_eq!(
        detect_provider("az://container/path"),
        Some(CloudProvider::Azure)
    );
    assert_eq!(
        detect_provider("azure://container/path"),
        Some(CloudProvider::Azure)
    );
}

#[test]
fn detect_provider_unknown() {
    assert_eq!(detect_provider("https://example.com"), None);
    assert_eq!(detect_provider("file:///tmp/repo"), None);
}

#[test]
fn env_vars_aws_profile_is_not_reported_as_supported() {
    let _guard = EnvGuard::apply(
        &[("AWS_PROFILE", "production")],
        &[
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_ROLE_ARN",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        ],
    );
    assert!(check_environment_vars("crab://bucket/repo").is_none());
}

#[test]
fn env_vars_aws_web_identity() {
    let temp = tempfile::tempdir().unwrap();
    let token = temp.path().join("token");
    std::fs::write(&token, "oidc-token").unwrap();
    let _guard = EnvGuard::apply(
        &[
            ("AWS_WEB_IDENTITY_TOKEN_FILE", token.to_str().unwrap()),
            ("AWS_ROLE_ARN", "arn:aws:iam::123456789012:role/crab"),
        ],
        &[
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        ],
    );
    let result = check_environment_vars("crab://bucket/repo").unwrap();
    assert!(result.description.contains("web identity"));
    assert!(result.valid);
}

#[test]
fn env_vars_aws_access_key() {
    let _guard = EnvGuard::apply(
        &[
            ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
            (
                "AWS_SECRET_ACCESS_KEY",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            ),
        ],
        &["AWS_PROFILE"],
    );
    let result = check_environment_vars("crab://bucket/repo").unwrap();
    assert_eq!(result.source, CredentialSource::Environment);
    assert!(result.description.contains("AWS_ACCESS_KEY_ID=AKIA...MPLE"));
    assert!(result.valid);
}

#[test]
fn env_vars_gcp() {
    let dir = tempfile::TempDir::new().unwrap();
    let creds_file = dir.path().join("creds.json");
    std::fs::write(&creds_file, "{}").unwrap();

    let _guard = EnvGuard::set(&[(
        "GOOGLE_APPLICATION_CREDENTIALS",
        creds_file.to_str().unwrap(),
    )]);
    let result = check_environment_vars("gs://bucket/repo").unwrap();
    assert_eq!(result.source, CredentialSource::Environment);
    assert!(
        result
            .description
            .contains("GOOGLE_APPLICATION_CREDENTIALS")
    );
    assert!(result.valid);
}

#[test]
fn env_vars_gcp_missing_file() {
    let _guard = EnvGuard::set(&[(
        "GOOGLE_APPLICATION_CREDENTIALS",
        "/nonexistent/path/creds.json",
    )]);
    let result = check_environment_vars("gs://bucket/repo").unwrap();
    assert_eq!(result.source, CredentialSource::Environment);
    assert!(!result.valid);
    assert!(result.description.contains("file not found"));
}

#[test]
fn env_vars_azure() {
    let _guard = EnvGuard::set(&[
        ("AZURE_STORAGE_ACCOUNT_NAME", "myaccount"),
        ("AZURE_STORAGE_ACCOUNT_KEY", "base64key=="),
    ]);
    let result = check_environment_vars("az://container/path").unwrap();
    assert_eq!(result.source, CredentialSource::Environment);
    assert!(
        result
            .description
            .contains("AZURE_STORAGE_ACCOUNT_NAME=myaccount")
    );
    assert!(result.valid);
}

#[test]
fn env_vars_none_when_missing() {
    let _guard = EnvGuard::clear(&[
        "AWS_PROFILE",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_ROLE_ARN",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    ]);
    let result = check_environment_vars("crab://bucket/repo");
    assert!(result.is_none());
}

#[test]
fn cloud_sdk_aws_shared_config_is_detected() {
    let dir = tempfile::TempDir::new().unwrap();
    let aws_dir = dir.path().join(".aws");
    std::fs::create_dir_all(&aws_dir).unwrap();
    std::fs::write(aws_dir.join("config"), "[default]\nregion = us-east-1\n").unwrap();
    std::fs::write(
        aws_dir.join("credentials"),
        "[default]\naws_access_key_id = AKIA...\n",
    )
    .unwrap();

    // Override HOME to point to our temp dir
    let _guard = EnvGuard::apply(&[("HOME", dir.path().to_str().unwrap())], &["USERPROFILE"]);
    let result = check_cloud_sdk("crab://bucket/repo").unwrap();
    assert_eq!(result.source, CredentialSource::CloudSdk);
    assert!(result.valid);
    assert!(
        result
            .description
            .contains("AWS SDK default credential chain")
    );
}

#[test]
fn cloud_sdk_gcp_adc_exists() {
    let dir = tempfile::TempDir::new().unwrap();
    let gcloud_dir = dir.path().join(".config").join("gcloud");
    std::fs::create_dir_all(&gcloud_dir).unwrap();
    std::fs::write(
        gcloud_dir.join("application_default_credentials.json"),
        "{}",
    )
    .unwrap();

    let _guard = EnvGuard::apply(&[("HOME", dir.path().to_str().unwrap())], &["USERPROFILE"]);
    let result = check_cloud_sdk("gs://bucket/repo").unwrap();
    assert_eq!(result.source, CredentialSource::CloudSdk);
    assert!(result.valid);
    assert!(
        result
            .description
            .contains("application default credentials")
    );
}

#[test]
fn cloud_sdk_azure_profile_exists() {
    let dir = tempfile::TempDir::new().unwrap();
    let azure_dir = dir.path().join(".azure");
    std::fs::create_dir_all(&azure_dir).unwrap();
    std::fs::write(azure_dir.join("azureProfile.json"), "{}").unwrap();

    let _guard = EnvGuard::apply(&[("HOME", dir.path().to_str().unwrap())], &["USERPROFILE"]);
    let result = check_cloud_sdk("az://container/path").unwrap();
    assert_eq!(result.source, CredentialSource::CloudSdk);
    assert!(result.valid);
    assert!(result.description.contains("azureProfile.json"));
}

#[test]
fn cloud_sdk_none_when_no_files() {
    let dir = tempfile::TempDir::new().unwrap();
    let _guard = EnvGuard::apply(&[("HOME", dir.path().to_str().unwrap())], &["USERPROFILE"]);
    let result = check_cloud_sdk("crab://bucket/repo");
    assert!(result.is_none());
}

#[test]
fn local_profile_check_with_profile() {
    let result = check_local_profile(Some("production")).unwrap();
    assert_eq!(result.source, CredentialSource::LocalConfig);
    assert!(result.valid);
    assert!(result.description.contains("production"));
}

#[test]
fn local_profile_check_none_without_profile() {
    let result = check_local_profile(None);
    assert!(result.is_none());
}

#[tokio::test]
async fn discover_returns_local_profile_first() {
    let result = discover_credentials("crab://bucket/repo", Some("dev")).await;
    assert_eq!(result.source, CredentialSource::LocalConfig);
    assert!(result.valid);
}

#[tokio::test]
async fn discover_falls_back_to_env() {
    let _guard = EnvGuard::apply(
        &[
            ("AWS_ACCESS_KEY_ID", "temporary-key"),
            ("AWS_SECRET_ACCESS_KEY", "temporary-secret"),
            ("AWS_SESSION_TOKEN", "temporary-session"),
        ],
        &[
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_ROLE_ARN",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        ],
    );
    let result = discover_credentials("crab://bucket/repo", None).await;
    assert_eq!(result.source, CredentialSource::Environment);
    assert!(result.valid);
}

#[tokio::test]
async fn discover_returns_none_with_instructions() {
    let dir = tempfile::TempDir::new().unwrap();
    let _guard = EnvGuard::apply(
        &[("HOME", dir.path().to_str().unwrap())],
        &[
            "AWS_PROFILE",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_ROLE_ARN",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        ],
    );

    let result = discover_with_metadata("crab://bucket/repo", None, std::future::ready(None)).await;
    assert_eq!(result.source, CredentialSource::None);
    assert!(!result.valid);
    assert!(
        result
            .description
            .contains("No supported AWS credentials found")
    );
}

#[tokio::test]
async fn discover_returns_none_for_unknown_scheme() {
    let dir = tempfile::TempDir::new().unwrap();
    let _home_guard = EnvGuard::set(&[("HOME", dir.path().to_str().unwrap())]);

    let result = discover_credentials("https://example.com/repo", None).await;
    assert_eq!(result.source, CredentialSource::None);
    assert!(!result.valid);
    assert!(
        result
            .description
            .contains("Could not determine cloud provider")
    );
}

#[tokio::test]
async fn imds_requires_an_attached_role() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    for (token_status, role_status, role, delay_ms, available) in [
        (404, 404, "", 0, false),
        (200, 404, "", 0, false),
        (200, 200, "", 0, false),
        (200, 200, "fixture-role", 0, true),
        (200, 200, "fixture-role", 120, false),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let responses = [
                (
                    "PUT /latest/api/token HTTP/1.1",
                    token_status,
                    "fixture-token",
                ),
                (
                    "GET /latest/meta-data/iam/security-credentials/ HTTP/1.1",
                    role_status,
                    role,
                ),
            ];
            for (index, (request_line, status, body)) in responses.into_iter().enumerate() {
                if index == 1 && token_status != 200 {
                    break;
                }
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    request.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                assert!(request.starts_with(request_line));
                let headers = request.to_ascii_lowercase();
                if index == 0 {
                    assert!(headers.contains("x-aws-ec2-metadata-token-ttl-seconds: 21600\r\n"));
                } else {
                    assert!(headers.contains("x-aws-ec2-metadata-token: fixture-token\r\n"));
                }
                let response = format!(
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                stream
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        });
        let result = check_aws_imds(&endpoint).await;
        server.abort();
        if let Err(error) = server.await {
            assert!(error.is_cancelled(), "{error}");
        }
        assert_eq!(result.is_some(), available, "{token_status}/{role_status}");
    }
}

#[tokio::test]
async fn imds_check_returns_none_for_non_aws() {
    let result = check_instance_metadata("gs://bucket/repo").await;
    assert!(result.is_none());
}
