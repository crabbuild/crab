use object_store::aws::{AmazonS3Builder, AmazonS3ConfigKey};
use object_store::azure::{AzureConfigKey, MicrosoftAzureBuilder};
use object_store::gcp::{GoogleCloudStorageBuilder, GoogleConfigKey};
use serde::Serialize;

use crate::error::{Result, StorageError};
use crate::identity::{StorageProviderKind, endpoint_identity};

fn digest(fields: &impl Serialize) -> Result<[u8; 32]> {
    let mut hasher = blake3::Hasher::new_derive_key("crab storage transport target v1");
    serde_json::to_writer(&mut hasher, fields).map_err(std::io::Error::other)?;
    Ok(*hasher.finalize().as_bytes())
}

fn flag(value: Option<String>) -> Result<bool> {
    // Match object_store's ConfigValue<bool> contract, including its aliases.
    match value.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "on" | "yes" | "y") => Ok(true),
        None | Some("0" | "false" | "off" | "no" | "n") => Ok(false),
        _ => Err(StorageError::InvalidStaticEnvTarget {
            target: "storage addressing".to_owned(),
            reason: "invalid boolean addressing option".to_owned(),
        }),
    }
}

pub(super) fn s3(builder: &AmazonS3Builder, bucket: &str) -> Result<[u8; 32]> {
    // object_store gives S3Endpoint precedence over Endpoint after all overrides.
    // Identity captures the same immutable builder, never a second env resolution.
    let endpoint = builder
        .get_config_value(&AmazonS3ConfigKey::S3Endpoint)
        .or_else(|| builder.get_config_value(&AmazonS3ConfigKey::Endpoint));
    let endpoint = endpoint.as_deref().map(endpoint_identity).transpose()?;
    let region = builder
        .get_config_value(&AmazonS3ConfigKey::Region)
        .unwrap_or_else(|| "us-east-1".to_owned());
    let virtual_hosted =
        flag(builder.get_config_value(&AmazonS3ConfigKey::VirtualHostedStyleRequest))?;
    let express = flag(builder.get_config_value(&AmazonS3ConfigKey::S3Express))?;
    let fields = (
        StorageProviderKind::S3,
        bucket,
        region,
        endpoint,
        virtual_hosted,
        express,
    );
    digest(&fields)
}

pub(super) fn gcs(
    builder: GoogleCloudStorageBuilder,
    bucket: &str,
) -> Result<(GoogleCloudStorageBuilder, [u8; 32])> {
    let mut base_url = builder.get_config_value(&GoogleConfigKey::BaseUrl);
    if base_url.is_none() {
        let key = match builder.get_config_value(&GoogleConfigKey::ServiceAccountKey) {
            Some(key) => Some(key),
            None => builder
                .get_config_value(&GoogleConfigKey::ServiceAccount)
                .map(std::fs::read_to_string)
                .transpose()?,
        };
        if let Some(key) = key {
            // Deserialize arbitrary JSON before validating its shape: serde's
            // typed data errors may echo a credential-bearing scalar value.
            let parsed: serde_json::Value =
                serde_json::from_str(&key).map_err(std::io::Error::other)?;
            base_url =
                match parsed.as_object().map(|fields| fields.get("gcs_base_url")) {
                    Some(None | Some(serde_json::Value::Null)) => None,
                    Some(Some(serde_json::Value::String(endpoint))) => Some(endpoint.clone()),
                    _ => return Err(StorageError::InvalidStaticEnvTarget {
                        target: "GCS service endpoint".to_owned(),
                        reason:
                            "expected a service-account object with an optional string gcs_base_url"
                                .to_owned(),
                    }),
                };
        }
    }
    // Pin the endpoint selected from service-account configuration before build.
    // Otherwise a credential-file replacement could make identity and transport
    // observe different targets. ADC does not override this object_store default.
    let base_url = base_url.unwrap_or_else(|| "https://storage.googleapis.com".to_owned());
    let endpoint = endpoint_identity(&base_url)?;
    let fields = (StorageProviderKind::Gcs, bucket, endpoint);
    Ok((builder.with_base_url(&base_url), digest(&fields)?))
}

pub(super) fn azure(builder: &MicrosoftAzureBuilder, bucket: &str) -> Result<[u8; 32]> {
    let emulator = flag(builder.get_config_value(&AzureConfigKey::UseEmulator))?;
    let fabric = flag(builder.get_config_value(&AzureConfigKey::UseFabricEndpoint))?;
    let account = builder.get_config_value(&AzureConfigKey::AccountName);
    let endpoint = if emulator {
        Some(
            std::env::var("AZURITE_BLOB_STORAGE_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:10000".to_owned()),
        )
    } else {
        builder.get_config_value(&AzureConfigKey::Endpoint)
    };
    let endpoint = endpoint.as_deref().map(endpoint_identity).transpose()?;
    let fields = (
        StorageProviderKind::Azure,
        bucket,
        account,
        endpoint,
        emulator,
        fabric,
    );
    digest(&fields)
}

pub(super) fn s3_cdn_origin(builder: &AmazonS3Builder, bucket: &str) -> Result<Option<String>> {
    let endpoint = builder
        .get_config_value(&AmazonS3ConfigKey::S3Endpoint)
        .or_else(|| builder.get_config_value(&AmazonS3ConfigKey::Endpoint));
    let express = flag(builder.get_config_value(&AmazonS3ConfigKey::S3Express))?;
    let region = builder.get_config_value(&AmazonS3ConfigKey::Region);
    if let Some(endpoint) = endpoint {
        let origin = format!("{}/{bucket}", endpoint.trim_end_matches('/'));
        let virtual_hosted =
            flag(builder.get_config_value(&AmazonS3ConfigKey::VirtualHostedStyleRequest))?;
        return Ok((!express
            && !virtual_hosted
            && region.as_deref() == Some("auto")
            && crate::cdn::r2_origin_bucket(&origin) == Some(bucket))
        .then_some(origin));
    }
    let commercial = region.as_deref().is_none_or(|region| {
        !["cn-", "us-gov-", "us-iso", "eu-iso", "eusc-"]
            .iter()
            .any(|prefix| region.starts_with(prefix))
    });
    Ok((!express && commercial).then(|| format!("s3://{bucket}")))
}

pub(super) fn gcs_cdn_origin(builder: &GoogleCloudStorageBuilder, bucket: &str) -> Option<String> {
    let base = builder.get_config_value(&GoogleConfigKey::BaseUrl);
    (base.as_deref() == Some("https://storage.googleapis.com")).then(|| format!("gs://{bucket}"))
}

pub(super) fn azure_cdn_origin(
    builder: &MicrosoftAzureBuilder,
    container: &str,
) -> Result<Option<String>> {
    let emulator = flag(builder.get_config_value(&AzureConfigKey::UseEmulator))?;
    let fabric = flag(builder.get_config_value(&AzureConfigKey::UseFabricEndpoint))?;
    if emulator
        || fabric
        || builder
            .get_config_value(&AzureConfigKey::Endpoint)
            .is_some()
    {
        return Ok(None);
    }
    Ok(builder
        .get_config_value(&AzureConfigKey::AccountName)
        .map(|account| format!("https://{account}.blob.core.windows.net/{container}")))
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
