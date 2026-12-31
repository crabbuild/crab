//! Credential discovery chain for cloud storage backends.
//!
//! Probes credentials in priority order:
//! 1. Local AWS profile selection (`.crab/local.toml` or `AWS_PROFILE`)
//! 2. Environment variables (AWS web identity, GCP ADC, Azure workload identity)
//! 3. Supported cloud SDK default configs (gcloud and Azure CLI)
//! 4. Instance metadata (EC2 IMDS with 200ms timeout)
//!
//! The discovery chain is read-only — it never writes credentials, creates
//! files, or modifies cloud SDK state.

use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Where the discovered credential came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    /// Explicit AWS profile in `.crab/local.toml`.
    LocalConfig,
    /// Environment variables supported by the active object-store provider.
    Environment,
    /// Cloud SDK config files (~/.aws/config, gcloud, az).
    CloudSdk,
    /// Instance metadata service (EC2 IMDS, GCE metadata).
    InstanceMetadata,
    /// No credentials found.
    None,
}

/// Result of a credential discovery probe.
#[derive(Debug, Clone)]
pub struct DiscoveryResult {
    /// Which source provided the credential.
    pub source: CredentialSource,
    /// Human-readable description of what was found and where.
    pub description: String,
    /// Whether the credential passed a quick validation check.
    pub valid: bool,
}

// ---------------------------------------------------------------------------
// Cloud provider detection
// ---------------------------------------------------------------------------

/// Cloud provider inferred from a remote URL scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudProvider {
    Aws,
    Gcp,
    Azure,
}

/// Detect the cloud provider from a URL scheme.
fn detect_provider(url: &str) -> Option<CloudProvider> {
    let lower = url.to_lowercase();
    if lower.starts_with("crab://") || lower.starts_with("s3://") {
        Some(CloudProvider::Aws)
    } else if lower.starts_with("gs://") {
        Some(CloudProvider::Gcp)
    } else if lower.starts_with("az://") || lower.starts_with("azure://") {
        Some(CloudProvider::Azure)
    } else {
        Option::None
    }
}

// ---------------------------------------------------------------------------
// Check: project config
// ---------------------------------------------------------------------------

fn check_local_profile(profile: Option<&str>) -> Option<DiscoveryResult> {
    let profile = profile?.trim();
    if profile.is_empty() {
        return None;
    }
    Some(DiscoveryResult {
        source: CredentialSource::LocalConfig,
        description: format!("AWS shared-config profile '{profile}'"),
        valid: true,
    })
}

// ---------------------------------------------------------------------------
// Check: environment variables
// ---------------------------------------------------------------------------

/// Check environment variables for cloud credentials based on URL scheme.
pub fn check_environment_vars(url: &str) -> Option<DiscoveryResult> {
    let provider = detect_provider(url)?;

    match provider {
        CloudProvider::Aws => check_aws_env_vars(),
        CloudProvider::Gcp => check_gcp_env_vars(),
        CloudProvider::Azure => check_azure_env_vars(),
    }
}

fn check_aws_env_vars() -> Option<DiscoveryResult> {
    if let (Ok(token_file), Ok(role_arn)) = (
        std::env::var("AWS_WEB_IDENTITY_TOKEN_FILE"),
        std::env::var("AWS_ROLE_ARN"),
    ) {
        let valid = PathBuf::from(&token_file).is_file();
        return Some(DiscoveryResult {
            source: CredentialSource::Environment,
            description: format!(
                "AWS web identity for {role_arn}{}",
                if valid { "" } else { " (token file not found)" }
            ),
            valid,
        });
    }

    if std::env::var_os("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI").is_some()
        || std::env::var_os("AWS_CONTAINER_CREDENTIALS_FULL_URI").is_some()
    {
        return Some(DiscoveryResult {
            source: CredentialSource::Environment,
            description: "AWS container task-role credentials".to_owned(),
            valid: true,
        });
    }

    let key_id = std::env::var("AWS_ACCESS_KEY_ID").ok()?;
    let _secret = std::env::var("AWS_SECRET_ACCESS_KEY").ok()?;

    // Mask the key ID for display
    let masked = if key_id.len() > 8 {
        format!("{}...{}", &key_id[..4], &key_id[key_id.len() - 4..])
    } else {
        "****".to_string()
    };

    Some(DiscoveryResult {
        source: CredentialSource::Environment,
        description: format!("AWS_ACCESS_KEY_ID={masked}"),
        valid: true,
    })
}

fn check_gcp_env_vars() -> Option<DiscoveryResult> {
    let creds_path = std::env::var("GOOGLE_APPLICATION_CREDENTIALS").ok()?;

    // Verify the file exists
    let path = PathBuf::from(&creds_path);
    if !path.exists() {
        return Some(DiscoveryResult {
            source: CredentialSource::Environment,
            description: format!("GOOGLE_APPLICATION_CREDENTIALS={creds_path} (file not found)"),
            valid: false,
        });
    }

    Some(DiscoveryResult {
        source: CredentialSource::Environment,
        description: format!("GOOGLE_APPLICATION_CREDENTIALS={creds_path}"),
        valid: true,
    })
}

fn check_azure_env_vars() -> Option<DiscoveryResult> {
    let account = std::env::var("AZURE_STORAGE_ACCOUNT_NAME").ok()?;

    if std::env::var_os("AZURE_FEDERATED_TOKEN_FILE").is_some()
        && std::env::var_os("AZURE_CLIENT_ID").is_some()
        && std::env::var_os("AZURE_TENANT_ID").is_some()
    {
        return Some(DiscoveryResult {
            source: CredentialSource::Environment,
            description: format!("Azure workload identity for {account}"),
            valid: true,
        });
    }

    if std::env::var_os("IDENTITY_ENDPOINT").is_some() {
        return Some(DiscoveryResult {
            source: CredentialSource::Environment,
            description: format!("Azure managed identity for {account}"),
            valid: true,
        });
    }

    let _key = std::env::var("AZURE_STORAGE_ACCOUNT_KEY")
        .or_else(|_| std::env::var("AZURE_STORAGE_ACCESS_KEY"))
        .ok()?;

    Some(DiscoveryResult {
        source: CredentialSource::Environment,
        description: format!("AZURE_STORAGE_ACCOUNT_NAME={account}"),
        valid: true,
    })
}

// ---------------------------------------------------------------------------
// Check: cloud SDK config files
// ---------------------------------------------------------------------------

/// Check cloud SDK configuration files for credentials.
pub fn check_cloud_sdk(url: &str) -> Option<DiscoveryResult> {
    let provider = detect_provider(url)?;

    match provider {
        CloudProvider::Aws => check_aws_sdk(),
        CloudProvider::Gcp => check_gcp_sdk(),
        CloudProvider::Azure => check_azure_sdk(),
    }
}

fn home_dir() -> Option<PathBuf> {
    dirs_or_env()
}

/// Resolve the user's home directory from env vars (HOME on Unix,
/// USERPROFILE on Windows). We avoid the `dirs` crate dependency.
fn dirs_or_env() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn check_aws_sdk() -> Option<DiscoveryResult> {
    let home = home_dir()?;
    let aws_dir = home.join(".aws");
    if !aws_dir.join("config").is_file() && !aws_dir.join("credentials").is_file() {
        return None;
    }
    Some(DiscoveryResult {
        source: CredentialSource::CloudSdk,
        description: "AWS SDK default credential chain from ~/.aws/".to_owned(),
        valid: true,
    })
}

fn check_gcp_sdk() -> Option<DiscoveryResult> {
    let home = home_dir()?;
    let adc_path = home
        .join(".config")
        .join("gcloud")
        .join("application_default_credentials.json");

    if adc_path.exists() {
        Some(DiscoveryResult {
            source: CredentialSource::CloudSdk,
            description: "GCP SDK: application default credentials from ~/.config/gcloud/"
                .to_string(),
            valid: true,
        })
    } else {
        Option::None
    }
}

fn check_azure_sdk() -> Option<DiscoveryResult> {
    let home = home_dir()?;
    let profile_path = home.join(".azure").join("azureProfile.json");

    if profile_path.exists() {
        Some(DiscoveryResult {
            source: CredentialSource::CloudSdk,
            description: "Azure SDK: profile from ~/.azure/azureProfile.json".to_string(),
            valid: true,
        })
    } else {
        Option::None
    }
}

// ---------------------------------------------------------------------------
// Check: instance metadata (IMDS)
// ---------------------------------------------------------------------------

/// Check EC2 instance metadata service for credentials.
///
/// Verify an IMDSv2 session and attached IAM role within one 200ms budget.
pub async fn check_instance_metadata(url: &str) -> Option<DiscoveryResult> {
    let provider = detect_provider(url)?;

    // Currently only AWS IMDS is implemented
    if provider != CloudProvider::Aws {
        return Option::None;
    }

    check_aws_imds("http://169.254.169.254").await
}

async fn check_aws_imds(endpoint: &str) -> Option<DiscoveryResult> {
    // Metadata must stay on its selected host. A proxy or redirect response
    // cannot establish that this instance has an attached IAM role.
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;

    let probe = async {
        let response = client
            .put(format!("{endpoint}/latest/api/token"))
            .header("X-aws-ec2-metadata-token-ttl-seconds", "21600")
            .send()
            .await
            .ok()?;
        if response.status() != reqwest::StatusCode::OK {
            return None;
        }
        let token = response.text().await.ok()?;
        if token.is_empty() {
            return None;
        }
        let mut token = reqwest::header::HeaderValue::from_str(&token).ok()?;
        token.set_sensitive(true);
        let response = client
            .get(format!(
                "{endpoint}/latest/meta-data/iam/security-credentials/"
            ))
            .header("X-aws-ec2-metadata-token", token)
            .send()
            .await
            .ok()?;
        if response.status() != reqwest::StatusCode::OK
            || response.text().await.ok()?.trim().is_empty()
        {
            return None;
        }
        Some(DiscoveryResult {
            source: CredentialSource::InstanceMetadata,
            description: "EC2 instance metadata (IMDSv2): IAM role credentials available"
                .to_string(),
            valid: true,
        })
    };
    tokio::time::timeout(std::time::Duration::from_millis(200), probe)
        .await
        .ok()
        .flatten()
}

// ---------------------------------------------------------------------------
// Main discovery function
// ---------------------------------------------------------------------------

/// Probe credentials in priority order, returning the first that works.
///
/// Priority:
/// 1. Explicit local AWS profile (`[auth] aws_profile` or `AWS_PROFILE`)
/// 2. Environment variables
/// 3. Cloud SDK config files
/// 4. Instance metadata (IMDS)
///
/// Returns `CredentialSource::None` with a helpful message if nothing found.
pub async fn discover_credentials(url: &str, aws_profile: Option<&str>) -> DiscoveryResult {
    discover_with_metadata(url, aws_profile, check_instance_metadata(url)).await
}

async fn discover_with_metadata(
    url: &str,
    aws_profile: Option<&str>,
    metadata: impl std::future::Future<Output = Option<DiscoveryResult>>,
) -> DiscoveryResult {
    // 1. Local profile selection
    if let Some(result) = check_local_profile(aws_profile) {
        tracing::debug!(source = "local_config", "credential discovered");
        return result;
    }

    // 2. Environment variables
    if let Some(result) = check_environment_vars(url)
        && result.valid
    {
        tracing::debug!(source = "environment", "credential discovered");
        return result;
    }

    // 3. Cloud SDK config files
    if let Some(result) = check_cloud_sdk(url)
        && result.valid
    {
        tracing::debug!(source = "cloud_sdk", "credential discovered");
        return result;
    }

    // 4. Instance metadata
    if let Some(result) = metadata.await {
        tracing::debug!(source = "instance_metadata", "credential discovered");
        return result;
    }

    // Nothing found — provide helpful instructions
    let provider = detect_provider(url);
    let instructions = match provider {
        Some(CloudProvider::Aws) => {
            "No supported AWS credentials found. Try `crab configure --aws-profile <PROFILE>`, set AWS_PROFILE, use web identity/ECS/EC2, or set AWS_ACCESS_KEY_ID + AWS_SECRET_ACCESS_KEY"
        }
        Some(CloudProvider::Gcp) => {
            "No GCP credentials found. Try: gcloud auth application-default login, or set GOOGLE_APPLICATION_CREDENTIALS"
        }
        Some(CloudProvider::Azure) => {
            "No Azure credentials found. Use workload/managed identity, Azure CLI auth, or AZURE_STORAGE_ACCOUNT_NAME + AZURE_STORAGE_ACCOUNT_KEY"
        }
        None => {
            "Could not determine cloud provider from URL scheme. Supported: crab://, s3://, gs://, az://, azure://"
        }
    };

    DiscoveryResult {
        source: CredentialSource::None,
        description: instructions.to_string(),
        valid: false,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "credential_discovery_tests.rs"]
mod tests;
