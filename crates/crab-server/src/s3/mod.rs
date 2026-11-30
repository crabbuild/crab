//! The S3 protocol surface for catalog repositories.
//!
//! A bucket is a repository owner and a key is `<repository>/<ref>/<path>`,
//! where `<ref>/<path>` follows the S3 gateway's grammar. Every tenant shares
//! one listener without breaking S3 bucket naming, and a key names the same
//! file on both surfaces. Requests authenticate with an account's S3 access
//! key, pass the browser API's repository admission, and write through native
//! publication. `crab/docs/architecture/crab-server-s3.md` records the design.

use std::{
    borrow::Cow,
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use s3s::{
    S3, S3Error, S3ErrorCode, S3Request, S3Response, S3Result,
    access::{S3Access, S3AccessContext},
    auth::{S3Auth, SecretKey},
    config::{S3Config, StaticConfigProvider},
    dto::{
        AbortMultipartUploadInput, AbortMultipartUploadOutput, CompleteMultipartUploadInput,
        CompleteMultipartUploadOutput, CopyObjectInput, CopyObjectOutput,
        CreateMultipartUploadInput, CreateMultipartUploadOutput, DeleteObjectInput,
        DeleteObjectOutput, DeleteObjectsInput, DeleteObjectsOutput, GetBucketLocationInput,
        GetBucketLocationOutput, GetObjectInput, GetObjectOutput, GetObjectTaggingInput,
        GetObjectTaggingOutput, HeadBucketInput, HeadBucketOutput, HeadObjectInput,
        HeadObjectOutput, ListBucketsInput, ListBucketsOutput, ListMultipartUploadsInput,
        ListMultipartUploadsOutput, ListObjectsInput, ListObjectsOutput, ListObjectsV2Input,
        ListObjectsV2Output, ListPartsInput, ListPartsOutput, PutObjectInput, PutObjectOutput,
        UploadPartCopyInput, UploadPartCopyOutput, UploadPartInput, UploadPartOutput,
    },
    host::{S3Host, VirtualHost},
    s3_error,
    service::{S3Service, S3ServiceBuilder},
};
use tokio::sync::Semaphore;

use crate::{app, auth::Principal, repository::Repository, server::Server};

mod content;
mod listing;
pub(crate) mod multipart;
mod objects;
mod writes;

/// The region every bucket reports. Signatures verify under any region.
pub(crate) const REGION: &str = "us-east-1";
const XML_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const PRESIGNED_MAX_SKEW_SECONDS: u32 = 900;
// Writes hold their content in memory until publication packs it.
const WRITE_CAPACITY: usize = 4;
// A verified principal only crosses from signature verification to the
// access check of the same request; keys are read from storage every time.
const HANDOFF: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Tenants {
    server: Arc<Server>,
    writes: Arc<Semaphore>,
}

/// Builds the S3 service for this server's catalog repositories.
pub(crate) fn service(server: Arc<Server>) -> S3Service {
    let domain = server
        .s3
        .as_ref()
        .and_then(|s3| s3.url.as_ref())
        .and_then(|url| {
            let host = url.host_str()?.to_ascii_lowercase();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        });
    let keys = Arc::new(Keys {
        server: Arc::clone(&server),
        verified: Mutex::default(),
    });
    let mut builder = S3ServiceBuilder::new(Tenants {
        server,
        writes: Arc::new(Semaphore::new(WRITE_CAPACITY)),
    });
    builder.set_auth(SharedKeys(Arc::clone(&keys)));
    builder.set_access(SharedKeys(keys));
    let mut config = S3Config::default();
    config.xml_max_body_size = XML_MAX_BODY_BYTES;
    config.presigned_url_max_skew_time_secs = PRESIGNED_MAX_SKEW_SECONDS;
    // Keys are repository paths; a collapsed `//` would name another file.
    config.normalize_forward_slash_path = false;
    builder.set_config(Arc::new(StaticConfigProvider::new(Arc::new(config))));
    if let Some(domain) = domain {
        builder.set_host(BucketHosts { domain });
    }
    builder.build()
}

/// Serves S3 on `listener` until `shutdown`, then drains open requests.
pub(crate) async fn serve(
    server: Arc<Server>,
    listener: tokio::net::TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let service = service(server);
    let app = axum::Router::new().fallback_service(tower::service_fn(
        move |request: axum::extract::Request| {
            let service = service.clone();
            async move {
                let request = request.map(s3s::Body::http_body_unsync);
                // s3s answers protocol failures as S3 responses; an error here
                // is an internal failure it has already logged.
                Ok::<_, Infallible>(match service.call(request).await {
                    Ok(response) => response.map(axum::body::Body::new),
                    Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                })
            }
        },
    ));
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

/// Virtual-hosted addressing below the configured S3 host. Every other host
/// is path-style, so clients that reach an address directly keep working.
struct BucketHosts {
    domain: String,
}

impl S3Host for BucketHosts {
    fn parse_host_header<'a>(&'a self, host: &'a str) -> S3Result<VirtualHost<'a>> {
        let host = host.to_ascii_lowercase();
        let bucket = host
            .strip_suffix(self.domain.as_str())
            .and_then(|prefix| prefix.strip_suffix('.'))
            .filter(|bucket| !bucket.is_empty())
            .map(str::to_owned);
        Ok(match bucket {
            Some(bucket) => VirtualHost::new(self.domain.as_str()).with_bucket(bucket),
            None => VirtualHost::new(Cow::Owned(host)),
        })
    }
}

/// Verifies access keys for SigV4 and hands each request's principal to its
/// access check. Every request reads its key from storage, as sessions do.
struct Keys {
    server: Arc<Server>,
    verified: Mutex<HashMap<String, (Instant, Principal)>>,
}

struct SharedKeys(Arc<Keys>);

#[async_trait::async_trait]
impl S3Auth for SharedKeys {
    async fn get_secret_key(&self, access_key: &str) -> S3Result<SecretKey> {
        if !self.0.server.preparation.ready() {
            return Err(s3_error!(
                ServiceUnavailable,
                "Server identity preparation is required"
            ));
        }
        let auth = self
            .0
            .server
            .auth
            .as_ref()
            .ok_or_else(|| s3_error!(InvalidAccessKeyId))?;
        let (secret, principal) = auth
            .s3_credential(access_key)
            .await
            .map_err(|source| {
                s3_error!(
                    source,
                    ServiceUnavailable,
                    "Access keys are temporarily unavailable"
                )
            })?
            .ok_or_else(|| s3_error!(InvalidAccessKeyId))?;
        let mut verified = self
            .0
            .verified
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        verified.retain(|_, (at, _)| at.elapsed() < HANDOFF);
        verified.insert(access_key.to_owned(), (Instant::now(), principal));
        Ok(SecretKey::from(secret))
    }
}

#[async_trait::async_trait]
impl S3Access for SharedKeys {
    async fn check(&self, cx: &mut S3AccessContext<'_>) -> S3Result<()> {
        if !self.0.server.preparation.ready() {
            return Err(s3_error!(
                ServiceUnavailable,
                "Server identity preparation is required"
            ));
        }
        let Some(credentials) = cx.credentials() else {
            return Err(s3_error!(
                AccessDenied,
                "Sign requests with an S3 access key from your account settings"
            ));
        };
        let principal = self
            .0
            .verified
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&credentials.access_key)
            .map(|(_, principal)| principal.clone())
            .ok_or_else(|| s3_error!(AccessDenied))?;
        cx.extensions_mut().insert(principal);
        Ok(())
    }
}

impl Tenants {
    /// Admits the principal to one repository with its current grant. A
    /// repository it cannot read is indistinguishable from a missing one.
    async fn admit(
        &self,
        principal: &Principal,
        owner: &str,
        name: &str,
    ) -> S3Result<Option<(Arc<Repository>, Principal)>> {
        let Some(repository) = self
            .server
            .repositories
            .get(&(owner.to_owned(), name.to_owned()))
        else {
            return Ok(None);
        };
        let mut reader = principal.clone();
        reader.allow_public_reads();
        let membership = match app::membership(&self.server, &reader, &repository).await {
            Ok(membership) => membership,
            Err(app::Error::NotFound) => return Ok(None),
            Err(error) => return Err(response_error(error.into_response())),
        };
        if !membership.s3_access {
            return Err(s3_error!(
                AccessDenied,
                "This organization has turned off S3 access to its repositories"
            ));
        }
        Ok(Some((repository, membership.principal)))
    }
}

/// The principal the access check attached to this request.
fn principal<T>(req: &S3Request<T>) -> S3Result<Principal> {
    req.extensions
        .get::<Principal>()
        .cloned()
        .ok_or_else(|| s3_error!(AccessDenied))
}

/// The key below a bucket, split into its repository and the gateway grammar.
fn split_key(key: &str) -> Option<(&str, &str)> {
    key.split_once('/')
        .filter(|(repository, _)| !repository.is_empty())
}

/// An S3 error for a failed native response, keeping its status class.
fn response_error(response: Response) -> S3Error {
    let code = match response.status() {
        StatusCode::NOT_FOUND => S3ErrorCode::NoSuchKey,
        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => S3ErrorCode::AccessDenied,
        StatusCode::CONFLICT => S3ErrorCode::OperationAborted,
        StatusCode::PRECONDITION_FAILED => S3ErrorCode::PreconditionFailed,
        StatusCode::RANGE_NOT_SATISFIABLE => S3ErrorCode::InvalidRange,
        StatusCode::PAYLOAD_TOO_LARGE => S3ErrorCode::EntityTooLarge,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => S3ErrorCode::SlowDown,
        status if status.is_client_error() => S3ErrorCode::InvalidRequest,
        _ => S3ErrorCode::InternalError,
    };
    S3Error::new(code)
}

/// An S3 error for a failed repository service call.
fn service_error(error: crate::Error) -> S3Error {
    response_error(crate::api::ApiError::from(error).into_response())
}

/// An S3 error for a failed repository read.
fn read_error(error: crab_remote_git::Error) -> S3Error {
    response_error(crate::api::ApiError::from(error).into_response())
}

fn busy() -> S3Error {
    s3_error!(SlowDown, "The server is busy; retry shortly")
}

#[async_trait::async_trait]
impl S3 for Tenants {
    async fn list_buckets(
        &self,
        req: S3Request<ListBucketsInput>,
    ) -> S3Result<S3Response<ListBucketsOutput>> {
        self.buckets(req).await
    }

    async fn head_bucket(
        &self,
        req: S3Request<HeadBucketInput>,
    ) -> S3Result<S3Response<HeadBucketOutput>> {
        if req.input.expected_bucket_owner.is_some() {
            return Err(s3_error!(NotImplemented));
        }
        self.require_bucket(&req, &req.input.bucket).await?;
        let mut response = S3Response::new(HeadBucketOutput::default());
        response.headers.insert(
            "x-amz-bucket-region",
            axum::http::HeaderValue::from_static(REGION),
        );
        Ok(response)
    }

    async fn get_bucket_location(
        &self,
        req: S3Request<GetBucketLocationInput>,
    ) -> S3Result<S3Response<GetBucketLocationOutput>> {
        if req.input.expected_bucket_owner.is_some() {
            return Err(s3_error!(NotImplemented));
        }
        self.require_bucket(&req, &req.input.bucket).await?;
        // S3 reports its default region as an absent constraint.
        Ok(S3Response::new(GetBucketLocationOutput::default()))
    }

    async fn list_objects(
        &self,
        req: S3Request<ListObjectsInput>,
    ) -> S3Result<S3Response<ListObjectsOutput>> {
        let marker = req.input.marker.clone();
        let response = self.list_objects_v2(req.map_input(Into::into)).await?;
        Ok(response.map_output(|output| {
            let url_encode = output.encoding_type.is_some();
            ListObjectsOutput {
                name: output.name,
                prefix: output.prefix,
                marker: crab_s3_gateway::protocol::encode_list_option(marker, url_encode),
                max_keys: output.max_keys,
                is_truncated: output.is_truncated,
                contents: output.contents,
                common_prefixes: output.common_prefixes,
                delimiter: output.delimiter,
                next_marker: crab_s3_gateway::protocol::encode_list_option(
                    output.next_continuation_token,
                    url_encode,
                ),
                encoding_type: output.encoding_type,
                ..Default::default()
            }
        }))
    }

    async fn list_objects_v2(
        &self,
        req: S3Request<ListObjectsV2Input>,
    ) -> S3Result<S3Response<ListObjectsV2Output>> {
        self.objects(req).await
    }

    async fn head_object(
        &self,
        req: S3Request<HeadObjectInput>,
    ) -> S3Result<S3Response<HeadObjectOutput>> {
        self.head(req).await
    }

    async fn get_object_tagging(
        &self,
        req: S3Request<GetObjectTaggingInput>,
    ) -> S3Result<S3Response<GetObjectTaggingOutput>> {
        self.tagging(req).await
    }

    async fn get_object(
        &self,
        req: S3Request<GetObjectInput>,
    ) -> S3Result<S3Response<GetObjectOutput>> {
        self.get(req).await
    }

    async fn put_object(
        &self,
        req: S3Request<PutObjectInput>,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        self.put(req).await
    }

    async fn delete_object(
        &self,
        req: S3Request<DeleteObjectInput>,
    ) -> S3Result<S3Response<DeleteObjectOutput>> {
        self.delete(req).await
    }

    async fn delete_objects(
        &self,
        req: S3Request<DeleteObjectsInput>,
    ) -> S3Result<S3Response<DeleteObjectsOutput>> {
        self.delete_many(req).await
    }

    async fn copy_object(
        &self,
        req: S3Request<CopyObjectInput>,
    ) -> S3Result<S3Response<CopyObjectOutput>> {
        self.copy(req).await
    }

    async fn create_multipart_upload(
        &self,
        req: S3Request<CreateMultipartUploadInput>,
    ) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
        self.create_multipart(req).await
    }

    async fn upload_part(
        &self,
        req: S3Request<UploadPartInput>,
    ) -> S3Result<S3Response<UploadPartOutput>> {
        Tenants::upload_part(self, req).await
    }

    async fn complete_multipart_upload(
        &self,
        req: S3Request<CompleteMultipartUploadInput>,
    ) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
        self.complete_multipart(req).await
    }

    async fn abort_multipart_upload(
        &self,
        req: S3Request<AbortMultipartUploadInput>,
    ) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
        self.abort_multipart(req).await
    }

    async fn list_parts(
        &self,
        req: S3Request<ListPartsInput>,
    ) -> S3Result<S3Response<ListPartsOutput>> {
        Tenants::list_parts(self, req).await
    }

    async fn upload_part_copy(
        &self,
        req: S3Request<UploadPartCopyInput>,
    ) -> S3Result<S3Response<UploadPartCopyOutput>> {
        Tenants::upload_part_copy(self, req).await
    }

    async fn list_multipart_uploads(
        &self,
        req: S3Request<ListMultipartUploadsInput>,
    ) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
        self.list_uploads(req).await
    }
}

#[cfg(test)]
mod tests;
