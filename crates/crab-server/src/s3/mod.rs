//! The S3 protocol surface for catalog repositories.
//!
//! A bucket is a repository owner and a key is `<repository>/<ref>/<path>`,
//! where `<ref>/<path>` follows the S3 gateway's grammar. Every tenant shares
//! one listener without breaking S3 bucket naming, and a key names the same
//! file on both surfaces. Requests authenticate with an account's S3 access
//! key, pass the browser API's repository admission, and write through native
//! publication. A bucket named `<repository id>--tables` is instead that
//! repository's Iceberg table storage (`tables.rs`).
//! `crab/docs/architecture/crab-server-s3.md` records the design.

use std::{borrow::Cow, convert::Infallible, sync::Arc};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    serve::ListenerExt as _,
};
use s3s::{
    S3, S3Error, S3ErrorCode, S3Request, S3Response, S3Result,
    access::{S3Access, S3AccessContext},
    auth::{Credentials, S3Auth, SecretKey},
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

use crate::server::http::owner::{self, Dispatch, Surface};
use crate::{app, auth::Principal, repository::Repository, server::Server};

mod content;
pub(crate) mod delegation;
mod listing;
pub(crate) mod multipart;
mod objects;
mod table_listing;
mod tables;
mod writes;

/// The region every bucket reports. Signatures verify under any region.
pub(crate) const REGION: &str = "us-east-1";
const XML_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const PRESIGNED_MAX_SKEW_SECONDS: u32 = 900;
// Writes hold their content in memory until publication packs it.
const WRITE_CAPACITY: usize = 4;

#[derive(Clone)]
struct Tenants {
    server: Arc<Server>,
    writes: Arc<Semaphore>,
    table_scans: Arc<Semaphore>,
    table_listings: Arc<table_listing::Listings>,
}

/// Builds the S3 service for this server's catalog repositories.
pub(crate) fn service(server: Arc<Server>) -> S3Service {
    let host = bucket_host(&server);
    let keys = SharedKeys(server.clone());
    let mut builder = S3ServiceBuilder::new(Tenants {
        server,
        writes: Arc::new(Semaphore::new(WRITE_CAPACITY)),
        table_scans: Arc::new(Semaphore::new(4)),
        table_listings: Arc::default(),
    });
    builder.set_auth(keys.clone());
    builder.set_access(keys);
    let mut config = S3Config::default();
    config.xml_max_body_size = XML_MAX_BODY_BYTES;
    config.presigned_url_max_skew_time_secs = PRESIGNED_MAX_SKEW_SECONDS;
    // Keys are repository paths; a collapsed `//` would name another file.
    config.normalize_forward_slash_path = false;
    builder.set_config(Arc::new(StaticConfigProvider::new(Arc::new(config))));
    if let Some(host) = host {
        builder.set_host(host);
    }
    builder.build()
}

/// Serves S3 on `listener` until `shutdown`, then drains open requests.
pub(crate) async fn serve(
    server: Arc<Server>,
    listener: tokio::net::TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener.tap_io(crate::peer::send_promptly), router(server))
        .with_graceful_shutdown(shutdown)
        .await
}

pub(crate) fn router(server: Arc<Server>) -> axum::Router {
    let host = bucket_host(&server);
    let service = service(server.clone());
    axum::Router::new().fallback_service(tower::service_fn(
        move |request: axum::extract::Request| {
            let service = service.clone();
            let server = server.clone();
            let repository = object_repository(&server, host.as_ref(), &request);
            async move {
                let delivery = if server.billing.is_some()
                    && request.method() == axum::http::Method::GET
                    && !owner::is_forwarded(&request)
                {
                    repository
                        .and_then(|id| server.repositories.by_id(id))
                        .and_then(|repo| crate::billing::delivery::Delivery::for_repository(&repo))
                } else {
                    None
                };
                let response =
                    match owner::dispatch(&server, request, repository, Surface::S3).await {
                        Dispatch::Local(request) => {
                            let request = request.map(s3s::Body::http_body_unsync);
                            match service.call(request).await {
                                Ok(response) => response.map(axum::body::Body::new),
                                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                            }
                        }
                        Dispatch::Response(response) => response,
                    };
                // A successful GetObject is the only S3 GET emitting this
                // header. Peer HTTP preserves it and the outer listener meters once.
                let response = match (&server.billing, delivery) {
                    (Some(billing), Some(delivery))
                        if response
                            .headers()
                            .contains_key(axum::http::header::ACCEPT_RANGES) =>
                    {
                        billing
                            .observe(
                                delivery,
                                crate::billing::delivery::Surface::CatalogS3,
                                response,
                            )
                            .await
                    }
                    _ => response,
                };
                Ok::<_, Infallible>(response)
            }
        },
    ))
}

fn bucket_host(server: &Server) -> Option<BucketHosts> {
    let url = server.s3.as_ref()?.url.as_ref()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(BucketHosts {
        domain: url
            .port()
            .map_or_else(|| host.clone(), |port| format!("{host}:{port}")),
    })
}

fn object_repository(
    server: &Server,
    host: Option<&BucketHosts>,
    request: &axum::extract::Request,
) -> Option<uuid::Uuid> {
    let path = urlencoding::decode(request.uri().path()).ok()?;
    let authority = request
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            request
                .uri()
                .authority()
                .map(axum::http::uri::Authority::as_str)
        });
    let virtual_host = host
        .zip(authority)
        .and_then(|(host, authority)| host.parse_host_header(authority).ok());
    let parsed = s3s::path::parse_virtual_hosted_style(
        virtual_host.as_ref().and_then(VirtualHost::bucket),
        &path,
    )
    .ok()?;
    // A table bucket belongs to one repository, bucket operations included.
    if let s3s::path::S3Path::Bucket { bucket } | s3s::path::S3Path::Object { bucket, .. } = &parsed
        && let Some(id) = tables::repository(bucket)
    {
        return server
            .repositories
            .by_id(id)
            .map(|repository| repository.id);
    }
    let s3s::path::S3Path::Object { bucket, key } = parsed else {
        // Bucket operations can span many repositories and stay at ingress.
        return None;
    };
    let (repository, _) = split_key(&key)?;
    server
        .repositories
        .get(&(bucket.into(), repository.into()))
        .map(|repository| repository.id)
}

/// Virtual-hosted addressing below the configured S3 host. Every other host
/// is path-style, so clients that reach an address directly keep working.
#[derive(Clone)]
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

#[derive(Clone)]
struct SharedKeys(Arc<Server>);

impl SharedKeys {
    async fn credential(&self, access_key: &str) -> S3Result<(String, Principal)> {
        let auth = self
            .0
            .auth
            .as_ref()
            .ok_or_else(|| s3_error!(InvalidAccessKeyId))?;
        auth.s3_credential(access_key)
            .await
            .map_err(|source| {
                s3_error!(
                    source,
                    ServiceUnavailable,
                    "Access keys are temporarily unavailable"
                )
            })?
            .ok_or_else(|| s3_error!(InvalidAccessKeyId))
    }

    async fn account_principal(&self, signed: &Credentials) -> S3Result<Principal> {
        // s3s retains the secret verified for this request. A fresh lookup
        // observes revocation and must still match that exact signature.
        let (current, principal) = self.credential(&signed.access_key).await?;
        if blake3::hash(current.as_bytes()) != blake3::hash(signed.secret_key.expose().as_bytes()) {
            return Err(s3_error!(AccessDenied));
        }
        Ok(principal)
    }
}

#[async_trait::async_trait]
impl S3Auth for SharedKeys {
    async fn get_secret_key(&self, access_key: &str) -> S3Result<SecretKey> {
        if delegation::is_vended(access_key) {
            let auth = self
                .0
                .auth
                .as_ref()
                .ok_or_else(|| s3_error!(InvalidAccessKeyId))?;
            return delegation::secret(auth, access_key)
                .map(SecretKey::from)
                .ok_or_else(|| s3_error!(InvalidAccessKeyId));
        }
        let (secret, _) = self.credential(access_key).await?;
        Ok(SecretKey::from(secret))
    }
}

#[async_trait::async_trait]
impl S3Access for SharedKeys {
    async fn check(&self, cx: &mut S3AccessContext<'_>) -> S3Result<()> {
        // The parsed S3 path covers both addressing styles and every object
        // operation, including vended credentials and peer-forwarded requests.
        if self.0.billing.is_some()
            && matches!(
                cx.s3_path(),
                s3s::path::S3Path::Bucket { bucket } | s3s::path::S3Path::Object { bucket, .. }
                    if tables::repository(bucket).is_some()
            )
        {
            return Err(s3_error!(NoSuchBucket));
        }
        let Some(credentials) = cx.credentials() else {
            return Err(s3_error!(
                AccessDenied,
                "Sign requests with an S3 access key from your account settings"
            ));
        };
        let principal = if delegation::is_vended(&credentials.access_key) {
            delegation::authorize(&self.0, cx, &credentials.access_key).await?
        } else {
            self.account_principal(credentials).await?
        };
        let admission = cx.extensions_mut().get::<Arc<owner::Admission>>().cloned();
        cx.extensions_mut()
            .insert(principal.with_repository_owner(admission));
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
        match tables::repository(&req.input.bucket) {
            Some(id) => self.table_bucket(&req, id).await?,
            None => self.require_bucket(&req, &req.input.bucket).await?,
        }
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
        match tables::repository(&req.input.bucket) {
            Some(id) => self.table_bucket(&req, id).await?,
            None => self.require_bucket(&req, &req.input.bucket).await?,
        }
        // S3 reports its default region as an absent constraint.
        Ok(S3Response::new(GetBucketLocationOutput::default()))
    }

    async fn list_objects(
        &self,
        req: S3Request<ListObjectsInput>,
    ) -> S3Result<S3Response<ListObjectsOutput>> {
        let marker = req.input.marker.clone();
        let response = self.objects(req.map_input(Into::into), false).await?;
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
        self.objects(req, true).await
    }

    async fn head_object(
        &self,
        req: S3Request<HeadObjectInput>,
    ) -> S3Result<S3Response<HeadObjectOutput>> {
        match tables::repository(&req.input.bucket) {
            Some(id) => self.table_head(req, id).await,
            None => self.head(req).await,
        }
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
        match tables::repository(&req.input.bucket) {
            Some(id) => self.table_get(req, id).await,
            None => self.get(req).await,
        }
    }

    async fn put_object(
        &self,
        req: S3Request<PutObjectInput>,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        match tables::repository(&req.input.bucket) {
            Some(id) => self.table_put(req, id).await,
            None => self.put(req).await,
        }
    }

    async fn delete_object(
        &self,
        req: S3Request<DeleteObjectInput>,
    ) -> S3Result<S3Response<DeleteObjectOutput>> {
        if tables::repository(&req.input.bucket).is_some() {
            return Err(tables::immutable());
        }
        self.delete(req).await
    }

    async fn delete_objects(
        &self,
        req: S3Request<DeleteObjectsInput>,
    ) -> S3Result<S3Response<DeleteObjectsOutput>> {
        if tables::repository(&req.input.bucket).is_some() {
            return Err(tables::immutable());
        }
        self.delete_many(req).await
    }

    async fn copy_object(
        &self,
        req: S3Request<CopyObjectInput>,
    ) -> S3Result<S3Response<CopyObjectOutput>> {
        if tables::repository(&req.input.bucket).is_some() {
            return Err(tables::no_copies());
        }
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
