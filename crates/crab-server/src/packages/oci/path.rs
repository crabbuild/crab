use uuid::Uuid;

use super::error::{OciError, OciErrorCode};
use crate::packages::{
    valid_image_name, valid_owner, valid_registry_slug, valid_sha256_digest, valid_tag,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OciRepoName {
    pub owner: String,
    pub registry: String,
    pub image: String,
}

impl OciRepoName {
    pub(crate) fn full_name(&self) -> String {
        format!("{}/{}/{}", self.owner, self.registry, self.image)
    }

    pub(crate) fn parse_repository_scope(repo: &str) -> Result<Self, OciError> {
        split_repo_segments(repo)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OciRoute {
    UploadInitiate {
        repo: OciRepoName,
    },
    UploadSession {
        repo: OciRepoName,
        upload_id: Uuid,
    },
    Blob {
        repo: OciRepoName,
        digest: String,
    },
    Manifest {
        repo: OciRepoName,
        reference: String,
    },
    TagsList {
        repo: OciRepoName,
    },
    Referrers {
        repo: OciRepoName,
        digest: String,
    },
}

pub(crate) fn parse_v2_tail(tail: &str) -> Result<OciRoute, OciError> {
    let trimmed = tail.strip_prefix('/').unwrap_or(tail);
    if trimmed.is_empty() || trimmed.contains('\\') {
        return Err(OciError::new(
            OciErrorCode::NameInvalid,
            "invalid OCI repository path",
        ));
    }

    if let Some(prefix) = trimmed.strip_suffix("/blobs/uploads/") {
        return Ok(OciRoute::UploadInitiate {
            repo: split_repo_segments(prefix)?,
        });
    }
    if let Some(prefix) = trimmed.strip_suffix("/blobs/uploads") {
        return Ok(OciRoute::UploadInitiate {
            repo: split_repo_segments(prefix)?,
        });
    }
    if let Some((prefix, upload_id_raw)) = split_known_suffix(trimmed, "/blobs/uploads/") {
        let upload_id = Uuid::parse_str(upload_id_raw)
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or_else(|| OciError::new(OciErrorCode::BlobUploadUnknown, "invalid upload UUID"))?;
        return Ok(OciRoute::UploadSession {
            repo: split_repo_segments(prefix)?,
            upload_id,
        });
    }
    if let Some((prefix, digest)) = split_known_suffix(trimmed, "/blobs/") {
        if !valid_sha256_digest(digest) {
            return Err(OciError::new(
                OciErrorCode::DigestInvalid,
                "invalid blob digest",
            ));
        }
        return Ok(OciRoute::Blob {
            repo: split_repo_segments(prefix)?,
            digest: digest.to_owned(),
        });
    }
    if let Some((prefix, reference)) = split_known_suffix(trimmed, "/manifests/") {
        if !(valid_sha256_digest(reference) || valid_tag(reference)) {
            return Err(OciError::new(
                OciErrorCode::TagInvalid,
                "invalid manifest reference",
            ));
        }
        return Ok(OciRoute::Manifest {
            repo: split_repo_segments(prefix)?,
            reference: reference.to_owned(),
        });
    }
    if let Some(prefix) = trimmed.strip_suffix("/tags/list") {
        return Ok(OciRoute::TagsList {
            repo: split_repo_segments(prefix)?,
        });
    }
    if let Some((prefix, digest)) = split_known_suffix(trimmed, "/referrers/") {
        if !valid_sha256_digest(digest) {
            return Err(OciError::new(
                OciErrorCode::DigestInvalid,
                "invalid referrers digest",
            ));
        }
        return Ok(OciRoute::Referrers {
            repo: split_repo_segments(prefix)?,
            digest: digest.to_owned(),
        });
    }

    Err(OciError::new(
        OciErrorCode::NameInvalid,
        "unsupported OCI endpoint path",
    ))
}

fn split_known_suffix<'a>(path: &'a str, marker: &str) -> Option<(&'a str, &'a str)> {
    let idx = path.rfind(marker)?;
    let prefix = &path[..idx];
    let suffix = &path[idx + marker.len()..];
    if suffix.is_empty() || suffix.contains('/') {
        return None;
    }
    Some((prefix, suffix))
}

fn split_repo_segments(repo: &str) -> Result<OciRepoName, OciError> {
    let mut parts = repo.splitn(3, '/');
    let Some(owner) = parts.next() else {
        return Err(OciError::new(
            OciErrorCode::NameInvalid,
            "repository path must be <owner>/<registry>/<image>",
        ));
    };
    let Some(registry) = parts.next() else {
        return Err(OciError::new(
            OciErrorCode::NameInvalid,
            "repository path must be <owner>/<registry>/<image>",
        ));
    };
    let Some(image) = parts.next() else {
        return Err(OciError::new(
            OciErrorCode::NameInvalid,
            "repository path must be <owner>/<registry>/<image>",
        ));
    };
    if !valid_owner(owner) || !valid_registry_slug(registry) || !valid_image_name(image) {
        return Err(OciError::new(
            OciErrorCode::NameInvalid,
            "invalid repository name; expected <owner>/<registry>/<image>",
        ));
    }
    Ok(OciRepoName {
        owner: owner.to_owned(),
        registry: registry.to_owned(),
        image: image.to_owned(),
    })
}
