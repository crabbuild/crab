use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OciErrorCode {
    BlobUnknown,
    BlobUploadUnknown,
    BlobUploadInvalid,
    DigestInvalid,
    ManifestBlobUnknown,
    ManifestInvalid,
    ManifestUnknown,
    NameInvalid,
    NameUnknown,
    TagInvalid,
    Unauthorized,
    Denied,
    Unsupported,
    RangeNotSatisfiable,
    TooLarge,
    Unavailable,
}

impl OciErrorCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::BlobUnknown => "BLOB_UNKNOWN",
            Self::BlobUploadUnknown => "BLOB_UPLOAD_UNKNOWN",
            Self::BlobUploadInvalid => "BLOB_UPLOAD_INVALID",
            Self::DigestInvalid => "DIGEST_INVALID",
            Self::ManifestBlobUnknown => "MANIFEST_BLOB_UNKNOWN",
            Self::ManifestInvalid => "MANIFEST_INVALID",
            Self::ManifestUnknown => "MANIFEST_UNKNOWN",
            Self::NameInvalid => "NAME_INVALID",
            Self::NameUnknown => "NAME_UNKNOWN",
            Self::TagInvalid => "TAG_INVALID",
            Self::Unauthorized => "UNAUTHORIZED",
            Self::Denied => "DENIED",
            Self::Unsupported => "UNSUPPORTED",
            Self::RangeNotSatisfiable => "RANGE_NOT_SATISFIABLE",
            Self::TooLarge => "SIZE_INVALID",
            Self::Unavailable => "UNAVAILABLE",
        }
    }

    fn status(self) -> StatusCode {
        match self {
            Self::BlobUnknown
            | Self::BlobUploadUnknown
            | Self::ManifestBlobUnknown
            | Self::ManifestUnknown
            | Self::NameUnknown => StatusCode::NOT_FOUND,
            Self::BlobUploadInvalid
            | Self::DigestInvalid
            | Self::ManifestInvalid
            | Self::NameInvalid
            | Self::TagInvalid => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Denied => StatusCode::FORBIDDEN,
            Self::Unsupported => StatusCode::METHOD_NOT_ALLOWED,
            Self::RangeNotSatisfiable => StatusCode::RANGE_NOT_SATISFIABLE,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

#[derive(Debug)]
pub(crate) struct OciError {
    pub code: OciErrorCode,
    pub message: String,
    pub challenge: Option<String>,
    pub range_total: Option<u64>,
}

impl OciError {
    pub(crate) fn new(code: OciErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            challenge: None,
            range_total: None,
        }
    }

    pub(crate) fn unauthorized(challenge: Option<String>) -> Self {
        Self {
            code: OciErrorCode::Unauthorized,
            message: "authentication required".into(),
            challenge,
            range_total: None,
        }
    }

    pub(crate) fn denied(message: impl Into<String>) -> Self {
        Self::new(OciErrorCode::Denied, message)
    }

    pub(crate) fn range_not_satisfiable(total: u64) -> Self {
        Self {
            code: OciErrorCode::RangeNotSatisfiable,
            message: "requested byte range is not satisfiable".into(),
            challenge: None,
            range_total: Some(total),
        }
    }
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    errors: [ErrorItem<'a>; 1],
}

#[derive(Serialize)]
struct ErrorItem<'a> {
    code: &'static str,
    message: &'a str,
}

impl IntoResponse for OciError {
    fn into_response(self) -> Response {
        let status = self.code.status();
        let body = Json(ErrorEnvelope {
            errors: [ErrorItem {
                code: self.code.as_str(),
                message: &self.message,
            }],
        });
        let mut response = (status, body).into_response();
        response.headers_mut().insert(
            "docker-distribution-api-version",
            axum::http::HeaderValue::from_static("registry/2.0"),
        );
        if status == StatusCode::SERVICE_UNAVAILABLE {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
        }
        if let Some(challenge) = self.challenge
            && let Ok(value) = axum::http::HeaderValue::from_str(&challenge)
        {
            response
                .headers_mut()
                .insert(axum::http::header::WWW_AUTHENTICATE, value);
        }
        if let Some(total) = self.range_total
            && let Ok(value) = axum::http::HeaderValue::from_str(&format!("bytes */{total}"))
        {
            response
                .headers_mut()
                .insert(axum::http::header::CONTENT_RANGE, value);
        }
        response
    }
}

impl From<crate::packages::PackageError> for OciError {
    fn from(error: crate::packages::PackageError) -> Self {
        match error {
            crate::packages::PackageError::NotFound => {
                Self::new(OciErrorCode::NameUnknown, "repository name not known")
            }
            crate::packages::PackageError::Invalid(msg) => {
                Self::new(OciErrorCode::NameInvalid, msg)
            }
            crate::packages::PackageError::Conflict(msg) => {
                Self::new(OciErrorCode::BlobUploadInvalid, msg)
            }
            crate::packages::PackageError::Storage(err) => err.into(),
            crate::packages::PackageError::Cell(crate::cells::Error::AccessDenied) => {
                Self::denied("registry write access was revoked")
            }
            crate::packages::PackageError::Unavailable | crate::packages::PackageError::Cell(_) => {
                Self::new(OciErrorCode::Unavailable, "package registry unavailable")
            }
        }
    }
}

impl From<crate::packages::storage::PackageStorageError> for OciError {
    fn from(error: crate::packages::storage::PackageStorageError) -> Self {
        use crate::packages::storage::PackageStorageError as S;
        match error {
            S::TooLarge { .. } => Self::new(OciErrorCode::TooLarge, error.to_string()),
            S::DigestMismatch { .. } => Self::new(OciErrorCode::DigestInvalid, error.to_string()),
            S::NotFound => Self::new(OciErrorCode::BlobUnknown, "blob not found"),
            S::Busy | S::Cancelled | S::BodyRead | S::Storage(_) | S::Io(_) => {
                Self::new(OciErrorCode::Unavailable, "package storage unavailable")
            }
        }
    }
}

impl From<crate::cells::Error> for OciError {
    fn from(error: crate::cells::Error) -> Self {
        if matches!(error, crate::cells::Error::AccessDenied) {
            return Self::denied("registry write access was revoked");
        }
        Self::new(OciErrorCode::Unavailable, "registry metadata unavailable")
    }
}
