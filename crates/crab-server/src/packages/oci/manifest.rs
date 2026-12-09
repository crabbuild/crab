use serde::Deserialize;
use serde_json::Value;

use super::error::{OciError, OciErrorCode};
use crate::cells::package_registry::manifests::{ChildKind, ManifestEdgeInput};
use crate::packages::valid_sha256_digest;

pub(crate) const OCI_IMAGE_INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
pub(crate) const OCI_IMAGE_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
pub(crate) const DOCKER_MANIFEST_V2_MEDIA_TYPE: &str =
    "application/vnd.docker.distribution.manifest.v2+json";
pub(crate) const DOCKER_MANIFEST_LIST_V2_MEDIA_TYPE: &str =
    "application/vnd.docker.distribution.manifest.list.v2+json";
pub(crate) const OCI_EMPTY_CONFIG_MEDIA_TYPE: &str = "application/vnd.oci.empty.v1+json";

#[derive(Debug, Clone)]
pub(crate) struct ParsedManifest {
    pub media_type: String,
    pub artifact_type: Option<String>,
    pub subject_digest: Option<String>,
    pub config_digest: Option<String>,
    pub annotations_json: Option<String>,
    pub edges: Vec<ManifestEdgeInput>,
}

#[derive(Deserialize)]
struct RawManifest {
    #[serde(rename = "schemaVersion")]
    schema_version: Option<u64>,
    #[serde(rename = "mediaType")]
    media_type: Option<String>,
    #[serde(rename = "artifactType")]
    artifact_type: Option<String>,
    config: Option<RawDescriptor>,
    layers: Option<Vec<RawDescriptor>>,
    manifests: Option<Vec<RawDescriptor>>,
    subject: Option<RawDescriptor>,
    annotations: Option<Value>,
}

#[derive(Deserialize)]
struct RawDescriptor {
    #[serde(rename = "mediaType")]
    media_type: Option<String>,
    digest: String,
    size: u64,
    platform: Option<Value>,
}

pub(crate) fn parse_manifest(
    raw: &[u8],
    header_media_type: Option<&str>,
) -> Result<ParsedManifest, OciError> {
    let parsed: RawManifest = serde_json::from_slice(raw)
        .map_err(|_| OciError::new(OciErrorCode::ManifestInvalid, "manifest is not valid JSON"))?;

    if let Some(version) = parsed.schema_version
        && version != 2
    {
        return Err(OciError::new(
            OciErrorCode::ManifestInvalid,
            "unsupported manifest schemaVersion",
        ));
    }

    let media_type = parsed
        .media_type
        .as_deref()
        .or(header_media_type)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            if parsed.manifests.is_some() {
                OCI_IMAGE_INDEX_MEDIA_TYPE.to_owned()
            } else {
                OCI_IMAGE_MANIFEST_MEDIA_TYPE.to_owned()
            }
        });

    if !is_supported_manifest_media_type(&media_type) {
        return Err(OciError::new(
            OciErrorCode::ManifestInvalid,
            "unsupported manifest media type",
        ));
    }

    let mut edges = Vec::new();
    let mut config_digest = None;
    let mut artifact_type = parsed.artifact_type.clone();

    if let Some(config) = &parsed.config {
        validate_descriptor(config)?;
        let config_media = config
            .media_type
            .clone()
            .unwrap_or_else(|| "application/vnd.oci.image.config.v1+json".to_owned());
        if artifact_type.is_none() && config_media != OCI_EMPTY_CONFIG_MEDIA_TYPE {
            artifact_type = Some(config_media.clone());
        }
        config_digest = Some(config.digest.clone());
        edges.push(ManifestEdgeInput {
            child_kind: ChildKind::Config,
            child_digest: config.digest.clone(),
            media_type: config_media,
            size: config.size,
            platform_json: None,
        });
    }

    if let Some(layers) = &parsed.layers {
        for layer in layers {
            validate_descriptor(layer)?;
            edges.push(ManifestEdgeInput {
                child_kind: ChildKind::Layer,
                child_digest: layer.digest.clone(),
                media_type: layer
                    .media_type
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".to_owned()),
                size: layer.size,
                platform_json: None,
            });
        }
    }

    if let Some(manifests) = &parsed.manifests {
        for child in manifests {
            validate_descriptor(child)?;
            let platform_json = child
                .platform
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| {
                    OciError::new(OciErrorCode::ManifestInvalid, "invalid child platform")
                })?;
            edges.push(ManifestEdgeInput {
                child_kind: ChildKind::Manifest,
                child_digest: child.digest.clone(),
                media_type: child
                    .media_type
                    .clone()
                    .unwrap_or_else(|| OCI_IMAGE_MANIFEST_MEDIA_TYPE.to_owned()),
                size: child.size,
                platform_json,
            });
        }
    }

    if parsed.manifests.is_none() && parsed.config.is_none() && parsed.layers.is_none() {
        return Err(OciError::new(
            OciErrorCode::ManifestInvalid,
            "manifest must contain config/layers or child manifests",
        ));
    }

    let subject_digest = match &parsed.subject {
        Some(subject) => {
            validate_descriptor(subject)?;
            Some(subject.digest.clone())
        }
        None => None,
    };

    let annotations_json = parsed
        .annotations
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| OciError::new(OciErrorCode::ManifestInvalid, "invalid annotations"))?;

    Ok(ParsedManifest {
        media_type,
        artifact_type,
        subject_digest,
        config_digest,
        annotations_json,
        edges,
    })
}

fn validate_descriptor(desc: &RawDescriptor) -> Result<(), OciError> {
    if !valid_sha256_digest(&desc.digest) {
        return Err(OciError::new(
            OciErrorCode::DigestInvalid,
            "descriptor digest must be sha256:<64 hex>",
        ));
    }
    Ok(())
}

fn is_supported_manifest_media_type(media_type: &str) -> bool {
    let base = media_type
        .split(';')
        .next()
        .map(str::trim)
        .unwrap_or(media_type);
    matches!(
        base,
        OCI_IMAGE_MANIFEST_MEDIA_TYPE
            | OCI_IMAGE_INDEX_MEDIA_TYPE
            | DOCKER_MANIFEST_V2_MEDIA_TYPE
            | DOCKER_MANIFEST_LIST_V2_MEDIA_TYPE
            | "application/vnd.oci.artifact.manifest.v1+json"
    )
}
