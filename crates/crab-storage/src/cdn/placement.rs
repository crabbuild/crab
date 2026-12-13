use reqwest::{Client, StatusCode, header};
use serde::Deserialize;
use std::{future::Future, pin::Pin, time::Duration};

use object_store::aws::{AwsAuthorizer, AwsCredentialProvider};
use object_store::client::{HttpRequest, HttpRequestBody};
use object_store::gcp::GcpCredentialProvider;

use crate::{Result, StorageError, StorageProviderKind};

use super::CdnEdge;
use super::publication::Placement;

/// Provides a sensitive authorization header for Azure Resource Manager requests.
pub trait AzureManagementAuthorization: Send + Sync {
    /// Resolve the operator's management-plane identity when a receipt is activated.
    fn authorization<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<Box<dyn Future<Output = Result<header::HeaderValue>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait;
}

/// Canonical CDN origin and its selected native credential authority.
#[derive(Clone)]
pub struct NativeCdnOrigin {
    pub(crate) address: String,
    pub(crate) authority: NativeAuthority,
}

/// Return the bucket in a canonical, account-bound Cloudflare R2 origin URL.
#[must_use]
pub fn r2_origin_bucket(origin: &str) -> Option<&str> {
    let (host, bucket) = origin.strip_prefix("https://")?.split_once('/')?;
    let account = host.strip_suffix(".r2.cloudflarestorage.com")?;
    let account = account
        .strip_suffix(".eu")
        .or_else(|| account.strip_suffix(".fedramp"))
        .unwrap_or(account);
    (account.len() == 32
        && account
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        && (3..=63).contains(&bucket.len())
        && !bucket.starts_with('-')
        && !bucket.ends_with('-')
        && bucket
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'))
    .then_some(bucket)
}

#[derive(Clone)]
pub(crate) enum NativeAuthority {
    S3 {
        region: String,
        credentials: AwsCredentialProvider,
    },
    Gcs(GcpCredentialProvider),
    Azure,
    R2,
    #[cfg(any(test, feature = "test-support"))]
    Fixture,
}

impl NativeCdnOrigin {
    pub(crate) fn edge(&self, provider: StorageProviderKind) -> CdnEdge {
        if matches!(self.authority, NativeAuthority::R2) {
            CdnEdge::Cloudflare
        } else {
            provider.into()
        }
    }

    /// Return the canonical provider origin without credentials.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn fixture(address: String) -> Self {
        Self {
            address,
            authority: NativeAuthority::Fixture,
        }
    }

    pub(crate) async fn verify(
        &self,
        placement: &Placement,
        timeout: Duration,
        azure_authority: Option<&dyn AzureManagementAuthorization>,
    ) -> Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        if matches!(self.authority, NativeAuthority::Fixture) {
            return Ok(());
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(timeout)
            .build()
            .map_err(request_error)?;
        let proof = async {
            match &self.authority {
                NativeAuthority::S3 {
                    region,
                    credentials,
                } => {
                    let bucket = self.address.strip_prefix("s3://").ok_or_else(mismatch)?;
                    if region != &placement.location {
                        return Err(mismatch());
                    }
                    let owner = placement.account_or_project().ok_or_else(mismatch)?;
                    let credential = credentials
                        .get_credential()
                        .await
                        .map_err(|source| StorageError::ObjectStore { source })?;
                    let url = format!("https://s3.{region}.amazonaws.com/{bucket}");
                    let request = signed_head(&url, region, owner, &credential)?;
                    let response = client
                        .head(url)
                        .headers(request.into_parts().0.headers)
                        .send()
                        .await
                        .map_err(request_error)?;
                    verify_s3_response(response.status(), response.headers(), region)
                }
                NativeAuthority::Gcs(credentials) => {
                    let bucket = self.address.strip_prefix("gs://").ok_or_else(mismatch)?;
                    let credential = credentials
                        .get_credential()
                        .await
                        .map_err(|source| StorageError::ObjectStore { source })?;
                    let url = format!("https://storage.googleapis.com/storage/v1/b/{bucket}");
                    let response = client
                        .get(url)
                        .query(&[("fields", "name,projectNumber,location")])
                        .bearer_auth(&credential.bearer)
                        .send()
                        .await
                        .map_err(request_error)?;
                    let body = bounded_response(response, 4096).await?;
                    verify_gcs_bucket(&body, bucket, placement)
                }
                NativeAuthority::Azure => {
                    let authority = azure_authority.ok_or_else(|| StorageError::Forbidden {
                        path:
                            "Azure Resource Manager identity is required for public CDN placement"
                                .into(),
                    })?;
                    let mut authorization = authority.authorization().await?;
                    authorization.set_sensitive(true);
                    verify_azure_placement(&client, &self.address, placement, authorization).await
                }
                NativeAuthority::R2 => Err(mismatch()),
                #[cfg(any(test, feature = "test-support"))]
                NativeAuthority::Fixture => Ok(()),
            }
        };
        tokio::time::timeout(timeout, proof)
            .await
            .map_err(|_| StorageError::Forbidden {
                path: "native public CDN placement could not be verified before the deadline"
                    .into(),
            })?
    }
}

async fn bounded_response(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if response.status() != StatusCode::OK {
        return Err(mismatch());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if chunk.len() > limit - body.len() {
            return Err(mismatch());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn verify_azure_placement(
    client: &Client,
    address: &str,
    placement: &Placement,
    authorization: header::HeaderValue,
) -> Result<()> {
    let get = |resource: &str| {
        let url = format!("https://management.azure.com{resource}");
        client
            .get(url)
            .query(&[("api-version", "2025-08-01")])
            .header(header::AUTHORIZATION, authorization.clone())
    };
    let (account_id, _) = placement
        .resource
        .split_once("/blobservices/")
        .ok_or_else(mismatch)?;
    let read = |request: reqwest::RequestBuilder| async move {
        let response = request.send().await.map_err(request_error)?;
        bounded_response(response, 1024 * 1024).await
    };
    let (account, container) =
        tokio::try_join!(read(get(account_id)), read(get(&placement.resource)))?;
    verify_azure_resources(&account, &container, address, placement)
}

fn verify_azure_resources(
    account: &[u8],
    container: &[u8],
    address: &str,
    placement: &Placement,
) -> Result<()> {
    #[derive(Deserialize)]
    struct ResourceId {
        id: String,
    }
    #[derive(Deserialize)]
    struct Account {
        id: String,
        properties: AccountProperties,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AccountProperties {
        primary_location: String,
        primary_endpoints: PrimaryEndpoints,
    }
    #[derive(Deserialize)]
    struct PrimaryEndpoints {
        blob: String,
    }

    let account: Account = serde_json::from_slice(account).map_err(|_| mismatch())?;
    let container: ResourceId = serde_json::from_slice(container).map_err(|_| mismatch())?;
    let (account_id, _) = placement
        .resource
        .split_once("/blobservices/")
        .ok_or_else(mismatch)?;
    let (blob_endpoint, _) = address.rsplit_once('/').ok_or_else(mismatch)?;
    if account.id.eq_ignore_ascii_case(account_id)
        && container.id.eq_ignore_ascii_case(&placement.resource)
        && account.properties.primary_location == placement.location
        && account
            .properties
            .primary_endpoints
            .blob
            .trim_end_matches('/')
            == blob_endpoint
    {
        return Ok(());
    }
    Err(mismatch())
}

fn signed_head(
    url: &str,
    region: &str,
    owner: &str,
    credential: &object_store::aws::AwsCredential,
) -> Result<HttpRequest> {
    let mut request = hyper::Request::builder()
        .method("HEAD")
        .uri(url)
        .header("x-amz-expected-bucket-owner", owner)
        .body(HttpRequestBody::empty())
        .map_err(|_| mismatch())?;
    AwsAuthorizer::new(credential, "s3", region)
        .try_authorize(&mut request, None)
        .map_err(|source| StorageError::ObjectStore { source })?;
    Ok(request)
}

fn verify_s3_response(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    region: &str,
) -> Result<()> {
    if status == StatusCode::OK
        && headers
            .get("x-amz-bucket-region")
            .and_then(|value| value.to_str().ok())
            == Some(region)
    {
        return Ok(());
    }
    Err(mismatch())
}

fn verify_gcs_bucket(bytes: &[u8], bucket: &str, placement: &Placement) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Bucket {
        name: String,
        project_number: String,
        location: String,
    }
    let observed: Bucket = serde_json::from_slice(bytes).map_err(|_| mismatch())?;
    if observed.name == bucket
        && Some(observed.project_number.as_str()) == placement.account_or_project()
        && observed.location == placement.location
    {
        return Ok(());
    }
    Err(mismatch())
}

fn mismatch() -> StorageError {
    StorageError::Forbidden {
        path: "native origin authority does not match the public CDN placement approval".into(),
    }
}

fn request_error(source: reqwest::Error) -> StorageError {
    StorageError::ObjectStore {
        source: object_store::Error::Generic {
            store: "native CDN placement request",
            source: Box::new(source.without_url()),
        },
    }
}

#[cfg(test)]
#[path = "placement_tests.rs"]
mod tests;
