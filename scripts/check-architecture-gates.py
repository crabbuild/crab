#!/usr/bin/env python3
"""Validate multi-crate architecture guardrails."""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path


OBJECT_STORE_IMPLEMENTATION_FEATURES = {
    "crab-cli": {"aws", "gcp", "azure", "fs"},
    "crab-desktop-agent": {"fs"},
    "crab-storage": {"aws", "gcp", "azure", "fs"},
    "crab-workflow": {"aws", "gcp", "azure", "fs", "http"},
}
OBJECT_STORE_DEV_IMPLEMENTATION_FEATURES = {}
XET_OWNER_PACKAGE = "crab-xet"
XET_FORBIDDEN_PATTERNS = ("xet_core_structures", "xet-core-structures")
XET_MODULE_REQUIRED_NORMAL_PACKAGES = {
    "blake3",
    "bytes",
    "rayon",
    "thiserror",
    "tracing",
    "xet-core-structures",
}
XET_MODULE_OPTIONAL_PACKAGES = {
    "tokio",
    "xet-client",
    "xet-data",
    "xet-runtime",
}
XET_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "AuthServerError",
    "BuiltObjectStore",
    "CacheServerConfig",
    "Config::resolve_local",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "build_url_object_store",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "crab::",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache",
    "crab_coordination",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_storage",
    "crab_workflow",
    "eprintln!",
    "git2::",
    "gix::",
    "object_store",
    "object_store_options_from_env",
    "parse_url_opts",
    "println!",
    "reqwest",
    "rusqlite",
    "slatedb",
    "std::env",
    "std::io::stdin",
    "std::io::stdout",
    "std::process",
}
XET_MODULE_SCAN_PATHS = ("crates/crab-xet/src",)
STORAGE_PROVIDER_HELPER_SCAN_PATHS = (
    "cli/src/auth/mod.rs",
    "cli/src/cmd/auth_status.rs",
    "cli/src/cmd/config.rs",
    "cli/src/cmd/init.rs",
    "cli/src/storage/resolver.rs",
    "cli/src/tier/runtime.rs",
)
STORAGE_PROVIDER_DIRECT_VARIANT_PATTERNS = (
    "StorageProvider::S3",
    "StorageProvider::Gcs",
    "StorageProvider::Azure",
)
STORAGE_PROVIDER_REQUIRED_HELPERS = (
    "pub fn parse_config_value",
    "pub fn toml_value",
    "pub fn label",
    "pub fn credential_discovery_scheme",
    "pub fn storage_provider_kind",
    "pub fn from_storage_provider_kind",
)
CACHE_SERVER_ORIGIN_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "aws-config",
    "aws-sdk-s3",
    "aws-sdk-s3control",
    "aws_config",
    "aws_sdk_s3",
    "aws_sdk_s3control",
    "azure_core",
    "azure_identity",
    "azure_mgmt_storage",
    "azure_storage",
    "azure_storage_blobs",
    "google-cloud-storage",
    "google-cloud-token",
    "google_cloud_storage",
    "google_cloud_token",
    "normalize_env_option_key",
    "object_store::aws",
    "object_store::azure",
    "object_store::gcp",
    "object_store::parse_url",
    "object_store_options_from_env",
    "parse_url_opts",
}
CACHE_SERVER_ORIGIN_SCAN_PATHS = (
    "crates/crab-cache-server/Cargo.toml",
    "crates/crab-cache-server/src",
    "crates/crab-cache-server/tests",
)
CACHE_SERVER_ALLOWED_INTERNAL_NORMAL_PACKAGES = {
    "crab-cache",
    "crab-storage",
    "crab-xet",
}
CACHE_SERVER_SOURCE_FORBIDDEN_PATTERNS = {
    "AuthServerError",
    "BuiltObjectStore",
    "Config::resolve_local",
    "CredentialProvider",
    "ProviderClient",
    "TokenCache",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-workflow",
    "crab::cmd",
    "crab::core",
    "crab::diff",
    "crab::git",
    "crab::lfs",
    "crab::metadata",
    "crab::replication",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache_store",
    "crab_coordination",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_workflow",
    "extern crate crab",
    "git2::",
    "gix::",
    "pub use crab::",
    "slatedb",
    "use crab::",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
CACHE_SERVER_SCOPE_SCAN_PATHS = (
    "crates/crab-cache-server/Cargo.toml",
    "crates/crab-cache-server/src",
)
COORDINATION_RUNTIME_PACKAGES = {
    "aws-config",
    "aws-sdk-dynamodb",
    "azure_core",
    "azure_identity",
    "google-cloud-storage",
    "google-cloud-token",
    "reqwest",
    "urlencoding",
}
COORDINATION_OBJECT_STORE_LOCK_PACKAGES = {
    "bytes",
    "crab-metadata",
    "futures-util",
    "object_store",
    "tokio-util",
    "tracing",
    "uuid",
}
COORDINATION_MODULE_REQUIRED_NORMAL_PACKAGES = {
    "async-trait",
    "blake3",
    "schemars",
    "serde",
    "serde_json",
    "thiserror",
    "tokio",
}
COORDINATION_MODULE_ALLOWED_OPTIONAL_PACKAGES = (
    COORDINATION_RUNTIME_PACKAGES | COORDINATION_OBJECT_STORE_LOCK_PACKAGES
)
COORDINATION_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "AuthServerError",
    "BuiltObjectStore",
    "CacheServerConfig",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "build_static_env",
    "build_url_object_store",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "crab-xet",
    "crab::",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_storage",
    "crab_workflow",
    "crab_xet",
    "eprintln!",
    "git2::",
    "gix::",
    "object_store_options_from_env",
    "parse_url_opts",
    "println!",
    "rusqlite",
    "slatedb",
    "std::io::stdin",
    "std::io::stdout",
    "std::process::Command",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
COORDINATION_MODULE_SCAN_PATHS = ("crates/crab-coordination/src",)
CACHE_DEFAULT_FORBIDDEN_PACKAGES = {
    "crab-cache-server",
    "crab-storage",
    "filetime",
    "object_store",
    "reqwest",
    "rusqlite",
    "tokio",
    "xet-client",
}
CACHE_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "aws-config",
    "aws-sdk-dynamodb",
    "aws-sdk-iam",
    "aws-sdk-s3",
    "aws-sdk-s3control",
    "aws-sdk-sts",
    "azure_core",
    "azure_identity",
    "azure_mgmt_storage",
    "azure_storage",
    "azure_storage_blobs",
    "clap",
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "gix",
    "git2",
    "google-cloud-storage",
    "google-cloud-token",
    "hyper",
    "object_store",
    "slatedb",
    "xet-core-structures",
    "xet-data",
}
CACHE_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "CRAB_AUTH",
    "CRAB_REPLICA",
    "CRAB_STORAGE",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "crab::",
    "crab::core::config",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache_server",
    "crab_cache_store",
    "crab_coordination",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_storage",
    "crab_workflow",
    "eprintln!",
    "git2::",
    "google-cloud",
    "google_cloud",
    "object_store",
    "object_store_options_from_env",
    "parse_url_opts",
    "println!",
    "slatedb::",
    "std::io::stdin",
    "std::io::stdout",
    "token_cache",
    "xet-core-structures",
    "xet-data",
    "xet_core_structures",
    "xet_data",
}
CACHE_MODULE_XET_RUNTIME_PATTERNS = {
    "xet-client",
    "xet-runtime",
    "xet_client",
    "xet_runtime",
}
CACHE_MODULE_SCAN_PATHS = ("crates/crab-cache/src",)
# These exact test lines exercise the real range-cache contract and subprocess
# SQLite lifetime barriers. Keep scanning the rest of each file for policy leaks.
CACHE_MODULE_TEST_LINES = {
    "crates/crab-cache/src/catalog/removal_tests.rs": {
        "use xet_client::cas_types::{ChunkRange, Key};",
    },
    "crates/crab-cache/src/catalog/tests/mod.rs": {
        "use xet_client::cas_types::{ChunkRange, Key};",
    },
    "crates/crab-cache/src/clean_tests.rs": {
        "use xet_client::cas_types::{ChunkRange, Key};",
    },
    "crates/crab-cache/src/local_cache/tests/namespaces.rs": {
        "use xet_client::cas_types::{ChunkRange, Key};",
    },
    "crates/crab-cache/src/private_fs/platform/database/lifetime_tests.rs": {
        'println!("writer-ready");',
        "std::io::stdout().flush().unwrap();",
        "std::io::stdin().read_line(&mut buffer).unwrap();",
        "std::io::stdin().read_exact(&mut [0]).unwrap();",
    },
}
CACHE_STORE_DIRECT_FORBIDDEN_PACKAGES = {
    "aws-config",
    "aws-sdk-dynamodb",
    "aws-sdk-iam",
    "aws-sdk-s3",
    "aws-sdk-s3control",
    "aws-sdk-sts",
    "azure_core",
    "azure_identity",
    "azure_mgmt_storage",
    "azure_storage",
    "azure_storage_blobs",
    "clap",
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-cache-server",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-metadata",
    "crab-read",
    "crab-workflow",
    "gix",
    "git2",
    "google-cloud-storage",
    "google-cloud-token",
    "hyper",
    "reqwest",
    "rusqlite",
    "slatedb",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
}
CACHE_STORE_SOURCE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "BuiltObjectStore",
    "CRAB_",
    "CacheDb",
    "CacheMetrics",
    "CacheObjectKind",
    "CacheServerConfig",
    "CrabError",
    "CredentialProvider",
    "DedupScope",
    "GoogleCloudStorageBuilder",
    "Hydrator",
    "MicrosoftAzureBuilder",
    "MutablePathMode",
    "OriginClient",
    "ProviderClient",
    "ReadReplica",
    "ReadRoutingPolicy",
    "ReadSource",
    "ReadStoreChoice",
    "ReadStoreSelection",
    "ReadinessCheckOptions",
    "ReadinessProbeStats",
    "StaticProvider",
    "StoreClient",
    "TermResolver",
    "StorageProviderKind",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "axum::",
    "azure_identity",
    "build_router",
    "build_static_env",
    "build_url_object_store",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-cache-server",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-workflow",
    "crab::",
    "crab::core::config",
    "crab_auth",
    "crab_auth_server",
    "crab_cache_server",
    "crab_coordination",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_workflow",
    "eprintln!",
    "env::var",
    "git2::",
    "google-cloud",
    "google_cloud",
    "hyper::",
    "normalize_env_option_key",
    "object_store::aws",
    "object_store::azure",
    "object_store::gcp",
    "object_store::parse_url",
    "object_store_options_from_env",
    "parse_cache_object_path",
    "parse_url_opts",
    "path_to_cache_key",
    "println!",
    "reqwest::",
    "rusqlite",
    "select_read_replicas",
    "select_read_store_choice",
    "select_read_store",
    "select_ready_read_replica",
    "slatedb::",
    "start_evictor_task",
    "std::env",
    "std::io::stdin",
    "std::io::stdout",
    "std::process",
    "token_cache",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
# The lfs feature's read-through adapts crab-lfs to the shared disk cache.
CACHE_STORE_FEATURE_SOURCE_PATTERNS = {"crates/crab-cache-store/src/lfs.rs": {"crab_lfs"}}
CACHE_STORE_SCAN_PATHS = ("crates/crab-cache-store/src",)
METADATA_DEFAULT_FORBIDDEN_PACKAGES = {
    "async-trait",
    "moka",
    "crab-storage",
    "futures-util",
    "object_store",
    "rusqlite",
    "slatedb",
    "tokio",
}
AUTH_DEFAULT_FORBIDDEN_PACKAGES = {
    "azure_identity",
    "crab-auth-server",
    "crab-cache-server",
    "crab-storage",
    "object_store",
    "reqwest",
}
AUTH_CLIENT_FEATURE_FORBIDDEN_PACKAGES = {
    "crab-auth-server",
    "crab-cache-server",
    "crab-storage",
    "object_store",
}
AUTH_CLIENT_FEATURE_DEFINITIONS = {
    "aws-oidc-client": ["dep:tokio", "oidc-client"],
    "azure-entra-client": ["dep:tokio", "oidc-client"],
    "azure-management": ["dep:azure_identity", "dep:reqwest"],
    "crab-auth-client": ["dep:tokio", "oidc-client"],
    "gcp-workload-identity-client": ["dep:tokio", "oidc-client"],
    # Private CDN checkout pins an issuer and subject fingerprint across processes.
    "oidc-client": ["dep:reqwest", "dep:sha2", "dep:tokio"],
}
AUTH_CLIENT_FEATURE_REQUIRED_PACKAGES = {
    "aws-oidc-client": {"reqwest", "sha2", "tokio"},
    "azure-entra-client": {"reqwest", "tokio"},
    "crab-auth-client": {"reqwest", "sha2", "tokio"},
    "gcp-workload-identity-client": {"reqwest", "tokio"},
    "oidc-client": {"reqwest", "tokio"},
}
AUTH_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "aws-config",
    "aws-sdk-dynamodb",
    "aws-sdk-iam",
    "aws-sdk-s3",
    "aws-sdk-s3control",
    "aws-sdk-sts",
    "axum",
    "azure_core",
    "azure_identity",
    "azure_mgmt_storage",
    "azure_storage",
    "azure_storage_blobs",
    "clap",
    "crab-cli",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-diff",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "crab-xet",
    "git2",
    "google-cloud-storage",
    "google-cloud-token",
    "gix",
    "hyper",
    "object_store",
    "rusqlite",
    "slatedb",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
}
AUTH_MODULE_SOURCE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthServerError",
    "BuiltObjectStore",
    "CacheServerConfig",
    "CrabError",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "axum::",
    "azure_identity",
    "build_router",
    "build_static_env",
    "build_url_object_store",
    "clap::",
    "crab-cli = {",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-coordination::dynamodb",
    "crab-diff",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "crab-xet",
    "crab::",
    "crab::core::config",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache",
    "crab_coordination::dynamodb",
    "crab_diff",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_storage",
    "crab_workflow",
    "crab_xet",
    "eprintln!",
    "git2::",
    "google_cloud",
    "hyper::",
    "normalize_env_option_key",
    "object_store",
    "object_store_options_from_env",
    "parse_url_opts",
    "println!",
    "rusqlite",
    "select_read_store",
    "slatedb::",
    "std::io::stdin",
    "std::io::stdout",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
AUTH_MODULE_SCAN_PATHS = (
    "crates/crab-auth/Cargo.toml",
    "crates/crab-auth/src",
)
DELETED_AUTH_PROVIDER_REEXPORT_ADAPTER_PATHS = (
    "cli/src/auth/aws_oidc.rs",
    "cli/src/auth/azure_entra.rs",
    "cli/src/auth/crab_auth.rs",
    "cli/src/auth/gcp_federation.rs",
)
DELETED_AUTH_PROVIDER_REEXPORT_ADAPTER_SCAN_PATHS = (
    "cli/src/auth",
    "cli/src/git",
    "cli/src/cmd",
    "cli/tests",
)
DELETED_AUTH_PROVIDER_REEXPORT_ADAPTER_FORBIDDEN_PATTERNS = {
    "crate::auth::aws_oidc::",
    "crate::auth::azure_entra::",
    "crate::auth::crab_auth::",
    "crate::auth::gcp_federation::",
    "super::aws_oidc::",
    "super::azure_entra::",
    "super::crab_auth::",
    "super::gcp_federation::",
    "auth::aws_oidc::",
    "auth::azure_entra::",
    "auth::crab_auth::",
    "auth::gcp_federation::",
    "pub mod aws_oidc;",
    "pub mod azure_entra;",
    "pub mod crab_auth;",
    "pub mod gcp_federation;",
}
AUTH_PROVIDER_DISPATCH_OWNER_REQUIRED_PATTERNS = {
    "crates/crab-auth/src/client_config.rs": (
        "pub enum CredentialProviderConfig",
        "pub fn kind(&self) -> AuthProviderKind",
    ),
    "crates/crab-auth/src/credential_provider.rs": (
        "pub fn create_credential_provider",
        "CredentialProviderConfig::AwsOidc",
        "CredentialProviderConfig::GcpWorkloadIdentity",
        "CredentialProviderConfig::AzureEntra",
        "CredentialProviderConfig::CrabAuth",
        "CredentialProviderConfig::Static",
        "CredentialProviderConfig::None",
    ),
}
AUTH_PROVIDER_DISPATCH_CALLER_REQUIRED_PATTERNS = {
    "cli/src/auth/mod.rs": (
        "::crab_auth::create_credential_provider",
        "fn credential_provider_config",
        "CredentialProviderConfig::AwsOidc",
        "CredentialProviderConfig::GcpWorkloadIdentity",
        "CredentialProviderConfig::AzureEntra",
        "CredentialProviderConfig::CrabAuth",
        "CredentialProviderConfig::Static",
        "CredentialProviderConfig::None",
    ),
    "cli/src/git/protected_push.rs": (
        "crab_auth::create_crab_auth_provider",
        "crate::auth::crab_auth_client_config",
    ),
}
AUTH_PROVIDER_DISPATCH_CALLER_FORBIDDEN_PATTERNS = {
    "AwsOidcProvider::new(",
    "GcpFederationProvider::new(",
    "AzureEntraProvider::new(",
    "CrabAuthProvider::new(",
    "StaticProvider::new(",
}
AUTH_STORE_FEATURE_DEFINITIONS = {
    "default": [],
    "refreshing-store": [
        "dep:async-trait",
        "dep:blake3",
        "dep:futures-util",
        "dep:object_store",
        "dep:reqwest",
        "dep:tokio",
        "dep:tracing",
        "dep:url",
        "dep:uuid",
    ],
}
AUTH_STORE_REFRESHING_REQUIRED_PACKAGES = {
    "async-trait",
    "blake3",
    "futures-util",
    "object_store",
    "reqwest",
    "tokio",
    "tracing",
    "url",
    "uuid",
}
AUTH_STORE_DIRECT_FORBIDDEN_PACKAGES = {
    "crab-cli",
    "crab-auth-server",
    "crab-cache",
    "crab-cache-server",
    "crab-read",
    "rusqlite",
    "slatedb",
}
AUTH_STORE_SOURCE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "AuthProvider",
    "CrabError",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "crab-cli = {",
    "crab-auth-server",
    "crab-cache-server",
    "crab::",
    "crab_auth_server",
    "device_code",
    "google-cloud",
    "google_cloud",
    "object_store::aws",
    "object_store::azure",
    "object_store::gcp",
}
AUTH_STORE_SCAN_PATHS = (
    "crates/crab-auth-store/Cargo.toml",
    "crates/crab-auth-store/src",
)
AUTH_SERVER_RUNTIME_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_core",
    "azure_identity",
    "azure_mgmt_storage",
    "azure_storage",
    "azure_storage_blobs",
    "crab-cli = {",
    "crab::",
    "device_code",
    "google-cloud",
    "google_cloud",
    "normalize_env_option_key",
    "object_store::aws",
    "object_store::azure",
    "object_store::gcp",
    "object_store::parse_url",
    "object_store_options_from_env",
    "parse_url_opts",
    "reqwest::Client",
    "token_cache",
}
AUTH_SERVER_RUNTIME_SCAN_PATHS = (
    "crates/crab-auth-server/Cargo.toml",
    "crates/crab-auth-server/src",
)
AUTH_SERVER_PACK_FILENAME_SCAN_PATHS = (
    "crates/crab-auth-server/src/receive/git_workspace.rs",
)
AUTH_SERVER_PACK_FILENAME_FORBIDDEN_PATTERNS = (
    'strip_prefix("pack-")',
    'strip_suffix(".pack")',
    "pack object filename hash",
)
AUTH_SERVER_PACK_ENTRY_SCAN_PATHS = (
    "crates/crab-auth-server/src/receive/mod.rs",
    "crates/crab-auth-server/src/receive/git_workspace.rs",
)
AUTH_SERVER_PACK_ENTRY_FORBIDDEN_PATTERNS = (
    "validate_pack_entry",
    "invalid pack metadata JSON",
    "pack metadata content_hash must match pack_id",
    "pack metadata entry must describe a non-empty pack",
    "pack metadata object_count does not match pack entry",
    "pack metadata ref_tips do not match pack entry",
)
AUTH_SERVER_SEGMENT_INDEX_SCAN_PATHS = (
    "crates/crab-auth-server/src/receive/mod.rs",
    "crates/crab-auth-server/src/receive/git_workspace.rs",
)
AUTH_SERVER_SEGMENT_INDEX_FORBIDDEN_PATTERNS = (
    "pub fn validate_segment_index_shape",
    "pub fn validate_append_only_index",
    "from_jsonl::<ShardSegmentEntry>",
    "from_jsonl::<PackManifestEntry>",
    "parse_segment_records::<PackManifestEntry>",
    "validate_pack_manifest_entry(&entry)",
    "invalid segment index JSON",
    "metadata segment path does not match its hash",
    "metadata index totals do not match segments",
    "metadata index dropped base segments",
    "metadata index rewrote base segments",
    "metadata index changed without appended segments",
    "metadata index generation moved backwards",
    "shard metadata segment record count mismatch",
    "pack metadata segment record count mismatch",
    "shard segment entry hash",
)
AUTH_SERVER_MANIFEST_PAYLOAD_SCAN_PATHS = (
    "crates/crab-auth-server/src/receive/mod.rs",
    "crates/crab-auth-server/src/receive/git_workspace.rs",
)
AUTH_SERVER_MANIFEST_PAYLOAD_FORBIDDEN_PATTERNS = (
    "candidate manifest must use version 1",
    "candidate manifest HEAD does not resolve to a ref",
    "candidate manifest index hash",
)
READ_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-cache-server",
}
READ_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "CRAB_REPLICA",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "crab-cli = {",
    "crab::core::config",
    "crab-auth-server",
    "crab-auth",
    "crab-cache-server",
    "crab::",
    "crab_auth_server",
    "crab_auth",
    "crab_cache_server",
    "google-cloud",
    "google_cloud",
    "object_store::aws",
    "object_store::azure",
    "object_store::gcp",
    "object_store::parse_url",
    "parse_url_opts",
    "std::env::var(\"CRAB_REPLICA",
    "token_cache",
    "xet-core-structures",
    "xet_core_structures",
}
# Registers pointer-catalog captures for readers in other processes, so it owns
# the coordination types that the rest of crab-read leaves to callers.
READ_MODULE_CAPTURE_OWNERS = {"crates/crab-read/src/read_retention.rs"}
READ_MODULE_SCAN_PATHS = (
    "crates/crab-read/Cargo.toml",
    "crates/crab-read/src",
)
READ_REPLICA_CANDIDATE_SCAN_PATHS = (
    "cli/src/replication/mod.rs",
)
READ_REPLICA_CANDIDATE_FORBIDDEN_PATTERNS = (
    re.compile(
        r"ReadReplicaCandidate::new\s*\(\s*replica\.name(?:\.clone\(\)|\.to_owned\(\)|\.to_string\(\))?\s*,\s*replica\.read",
        re.MULTILINE,
    ),
)
READ_PROBE_RESULT_SCAN_PATHS = (
    "cli/src/replication/mod.rs",
)
READ_PROBE_RESULT_FORBIDDEN_PATTERNS = (
    "ReadReplicaProbeResult::Ready(",
    "ReadReplicaProbeResult::Fallback(",
    "ReadyReadReplica {",
)
READ_FETCH_ADMISSION_SCAN_PATHS = (
    "cli/src/git/remote_helper.rs",
)
READ_FETCH_ADMISSION_FORBIDDEN_PATTERNS = (
    "manifest_reachable_objects",
    "let tip_set",
    "let mut reachable_set",
    "std::collections::HashSet<&str>",
)
READ_REF_ADVERTISEMENT_SCAN_PATHS = (
    "cli/src/git/remote_helper.rs",
)
READ_REF_ADVERTISEMENT_FORBIDDEN_PATTERNS = (
    "globset::GlobSet",
    "GlobSetBuilder",
    "manifest.peeled_refs",
    "manifest HEAD does not match any live ref",
)
GIT_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-xet",
    "object_store",
    "reqwest",
    "rusqlite",
    "slatedb",
    "tokio",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
}
GIT_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "crab-cli = {",
    "crab-auth",
    "crab-cache",
    "crab-coordination",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-xet",
    "crab::",
    "crab::core::config",
    "crab_auth",
    "crab_cache",
    "crab_coordination",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_storage",
    "crab_xet",
    "google-cloud",
    "google_cloud",
    "object_store",
    "parse_url_opts",
    "reqwest",
    "rusqlite",
    "slatedb",
    "env::var(\"CRAB_",
    "std::env::var(\"CRAB_",
    "tokio::",
    "token_cache",
    "xet-core-structures",
    "xet-client",
    "xet-data",
    "xet-runtime",
    "xet_core_structures",
    "xet_client",
    "xet_data",
    "xet_runtime",
}
GIT_MODULE_SCAN_PATHS = (
    "crates/crab-git/Cargo.toml",
    "crates/crab-git/src",
)
GIT_DELETED_CLI_OWNER_PATHS = (
    "cli/src/git/facade.rs",
    "cli/src/git/filter_attr_cache.rs",
    "cli/src/git/odb_adapter.rs",
    "cli/src/git/push_state.rs",
    "cli/src/git/refname.rs",
    "cli/src/git/reject_reason.rs",
    "cli/src/git/walk.rs",
)
GIT_PUSH_HEAD_SCAN_PATHS = (
    "cli/src/git/push.rs",
    "cli/src/git/capsule_push/mod.rs",
)
GIT_PUSH_HEAD_FORBIDDEN_PATTERNS = (
    "try_find(\"HEAD\")",
    "resolve_local_head_at(",
    "resolve_head_symref",
)
GIT_TAG_PEEL_SCAN_PATHS = (*GIT_PUSH_HEAD_SCAN_PATHS, "cli/src/cmd/push.rs")
GIT_TAG_PEEL_REQUIRED_DELEGATIONS = {
    "cli/src/git/capsule_push/mod.rs": "crab_git::tag::peeled_revision_targets_at",
    "cli/src/cmd/push.rs": "crab_git::tag::annotated_tag_refs_strict_at",
}
GIT_TAG_PEEL_FORBIDDEN_PATTERNS = (
    "peel_to_commit",
    "TargetRef::Object",
    "TargetRef::Symbolic",
    "find_object(",
)
STORAGE_PACK_LAYOUT_REQUIRED_DELEGATIONS = {
    # Push policy no longer materializes remote packs; keep scanning its source.
    "cli/src/git/push.rs": (),
    "cli/src/git/remote_helper.rs": ("pack_path(", "pack_index_path("),
    # Snapshot readers use the range-backed v2 installer; pack naming and
    # selection remain owned by crab-read.
    "cli/src/read/mod.rs": ("crab_read::capsule_protocol::install_git_packs_from_store(",),
    "cli/src/cmd/gc/mod.rs": ("pack_path(", "pack_metadata_path("),
    "cli/src/cmd/fsck_store/mod.rs": ("repo_pack_path(",),
    "cli/src/cmd/fsck_store/tests.rs": (
        "pack_path(",
        "pack_metadata_path(",
    ),
    "cli/src/cmd/repack.rs": (
        "root: crab_metadata::capsule_protocol::RootSnapshot,",
        "crab_storage::StoreLayout::with_global_prefix(",
        "crab_read::capsule_protocol::open_git_view_from_root(",
        "crab_remote::checkpoint::repack_capsule_repository_from_view(",
    ),
    "cli/src/replication/mod.rs": ("check_capsule_read_replica_readiness(",),
    "crates/crab-auth-server/src/receive/mod.rs": (
        "canonical_global_content_path(",
        "content_hash_from_path(",
    ),
    "crates/crab-auth-server/src/receive/git_workspace.rs": (
        "crab_read::capsule_protocol::install_git_packs_with_candidates_from_store(",
    ),
    "crates/crab-auth-server/src/view/mod.rs": (
        "ViewGitWorkspace::create(",
        "publish_filtered_capsule_view(",
    ),
}
STORAGE_PACK_LAYOUT_FORBIDDEN_DELEGATIONS = {
    "cli/src/git/push.rs": (
        "read_manifest(",
        "write_manifest_cas(",
        "materialize_remote_git_packs(",
        "run_bounded_pack_materialization(",
        "rebuild_split_commit_graph_from_remote_packs_if_current(",
        "rebuild_shallow_closure_index_from_remote_packs_if_current(",
    ),
    "cli/src/cmd/repack.rs": (
        "read_manifest(",
        "write_manifest_cas(",
        "upload_segmented_bulk(",
    ),
}
STORAGE_PACK_LAYOUT_FORBIDDEN_PATTERNS = (
    'repo_path(&format!("packs/pack-',
    'ObjectPath::from(format!("{prefix}/packs/pack-',
)
DIFF_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "gix",
    "gix-diff",
    "gix-hash",
    "gix-object",
    "gix-packetline",
    "gix-ref",
    "gix-revision",
    "gix-traverse",
    "gix-url",
    "object_store",
    "reqwest",
    "rusqlite",
    "serde_json",
    "slatedb",
    "tokio",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
}
DIFF_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "CRAB_",
    "Config::",
    "CrabError",
    "CredentialProvider",
    "File::open",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-storage",
    "crab-workflow",
    "crab::",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache",
    "crab_cache_server",
    "crab_cache_store",
    "crab_coordination",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_storage",
    "crab_workflow",
    "eprintln!",
    "env::var",
    "gix-",
    "gix::",
    "gix_",
    "google-cloud",
    "google_cloud",
    "object_store",
    "parse_url_opts",
    "println!",
    "reqwest",
    "rusqlite",
    "serde_json",
    "slatedb",
    "std::env",
    "std::fs",
    "tokio::",
    "token_cache",
    "xet-core-structures",
    "xet-client",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
DIFF_MODULE_SCAN_PATHS = (
    "crates/crab-diff/Cargo.toml",
    "crates/crab-diff/src",
)
LFS_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "axum",
    "clap",
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-metadata",
    "crab-read",
    "crab-workflow",
    "crab-xet",
    "gix",
    "git2",
    "hyper",
    "reqwest",
    "rusqlite",
    "slatedb",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
}
LFS_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "CRAB_",
    "Config::",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-metadata",
    "crab-read",
    "crab-workflow",
    "crab-xet",
    "crab::",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache",
    "crab_cache_server",
    "crab_cache_store",
    "crab_coordination",
    "crab_metadata",
    "crab_read",
    "crab_workflow",
    "crab_xet",
    "eprintln!",
    "env::var",
    "git2::",
    "google-cloud",
    "google_cloud",
    "object_store::aws",
    "object_store::azure",
    "object_store::gcp",
    "object_store::parse_url",
    "parse_url_opts",
    "println!",
    "reqwest",
    "rusqlite",
    "slatedb",
    "std::env",
    "std::io::stdin",
    "std::io::stdout",
    "token_cache",
    "tokio::io::stdin",
    "tokio::io::stdout",
    "xet-core-structures",
    "xet-client",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
LFS_MODULE_SCAN_PATHS = (
    "crates/crab-lfs/Cargo.toml",
    "crates/crab-lfs/src",
)
STORAGE_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "axum",
    "clap",
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-workflow",
    "crab-xet",
    "gix",
    "git2",
    "rusqlite",
    "slatedb",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
}
STORAGE_MODULE_FORBIDDEN_PATTERNS = {
    "AuthConfig",
    "CrabError",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-workflow",
    "crab-xet",
    "crab::",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache",
    "crab_cache_server",
    "crab_cache_store",
    "crab_coordination",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_workflow",
    "crab_xet",
    "eprintln!",
    "git2::",
    "google-cloud",
    "google_cloud",
    "lfs/objects",
    "println!",
    "rusqlite",
    "slatedb",
    "std::io::stdin",
    "std::io::stdout",
    "std::process",
    "token_cache",
    "xet-core-structures",
    "xet-client",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
# A fixture may name another domain's keys without depending on it: the CDN tests
# check cache namespaces for LFS object paths.
STORAGE_MODULE_FIXTURE_PATTERNS = {
    "crates/crab-storage/src/cdn/tests.rs": {"lfs/objects"},
}
STORAGE_MODULE_SCAN_PATHS = (
    "crates/crab-storage/Cargo.toml",
    "crates/crab-storage/src",
)
METADATA_MODULE_DIRECT_FORBIDDEN_PACKAGES = {
    "axum",
    "clap",
    "crab-cli",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-read",
    "crab-workflow",
    "gix",
    "git2",
    "hyper",
    "reqwest",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
}
METADATA_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "CRAB_",
    "CrabError",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "azure_identity",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-lfs",
    "crab-read",
    "crab-workflow",
    "crab::",
    "crab::core::config",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_cache",
    "crab_cache_server",
    "crab_cache_store",
    "crab_coordination",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_read",
    "crab_workflow",
    "eprintln!",
    "git2::",
    "google-cloud",
    "google_cloud",
    "object_store::aws",
    "object_store::azure",
    "object_store::gcp",
    "object_store::parse_url",
    "parse_url_opts",
    "println!",
    "reqwest",
    "std::env",
    "std::io::stdin",
    "std::io::stdout",
    "std::process",
    "token_cache",
    "tracing::error",
    "xet-core-structures",
    "xet-client",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
METADATA_MODULE_SCAN_PATHS = (
    "crates/crab-metadata/Cargo.toml",
    "crates/crab-metadata/src",
)
DELETED_METADATA_REEXPORT_ADAPTER_PATHS = (
    "cli/src/metadata/file_index_lookup.rs",
)
DELETED_METADATA_REEXPORT_ADAPTER_SCAN_PATHS = (
    "cli",
    "crates",
    "server",
)
DELETED_METADATA_REEXPORT_ADAPTER_FORBIDDEN_PATTERNS = {
    "crate::metadata::file_index_lookup",
    "crate::metadata::{file_index_lookup",
    "crab::metadata::file_index_lookup",
    "use crate::metadata::file_index_lookup",
    "use crab::metadata::file_index_lookup",
}
WORKFLOW_MODULE_ALLOWED_NORMAL_PACKAGES = {
    # Results rendering and opt-in schema derive stay with their contract owner.
    "base64",
    "schemars",
    "blake3",
    "bytes",
    "crab-coordination",
    "crab-storage",
    "crab-types",
    "futures-util",
    "fs4",
    "gix",
    "gix-discover",
    "gix-hash",
    "gix-object",
    "gix-odb",
    "globset",
    "libc",
    "md-5",
    "nix",
    "notify",
    "object_store",
    "petgraph",
    "reqwest",
    "rusqlite",
    "serde",
    "serde_json",
    "serde_yaml",
    "tempfile",
    "thiserror",
    "toml",
    "tokio",
    "tokio-util",
    "tracing",
    "unicode-normalization",
    "url",
    "uuid",
}
WORKFLOW_MODULE_FORBIDDEN_PATTERNS = {
    "AmazonS3Builder",
    "AuthConfig",
    "AuthServerError",
    "BuiltObjectStore",
    "CacheServerConfig",
    "CredentialProvider",
    "GoogleCloudStorageBuilder",
    "MicrosoftAzureBuilder",
    "ProviderClient",
    "TokenCache",
    "aws-config",
    "aws-sdk",
    "aws_config",
    "aws_sdk",
    "axum::",
    "azure_identity",
    "build_static_env",
    "build_url_object_store",
    "clap::",
    "crab-cli = {",
    "crab-auth",
    "crab-auth-server",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-server",
    "crab-cache-store",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-xet",
    "crab::",
    "crab_auth",
    "crab_auth_server",
    "crab_auth_store",
    "crab_diff",
    "crab_git",
    "crab_lfs",
    "crab_metadata",
    "crab_read",
    "crab_xet",
    "git2::",
    "google-cloud",
    "google_cloud",
    "hyper::",
    "object_store_options_from_env",
    "slatedb",
    "std::io::stdin",
    "std::io::stdout",
    "xet-client",
    "xet-core-structures",
    "xet-data",
    "xet-runtime",
    "xet_client",
    "xet_core_structures",
    "xet_data",
    "xet_runtime",
}
WORKFLOW_MODULE_SCAN_PATHS = (
    "crates/crab-workflow/Cargo.toml",
    "crates/crab-workflow/src",
)
DELETED_WORKFLOW_REEXPORT_ADAPTER_PATHS = (
    "cli/src/workflow/template/mod.rs",
    "cli/src/workflow/graph.rs",
    "cli/src/workflow/lockfile.rs",
    "cli/src/workflow/retry.rs",
    "cli/src/workflow/run_state.rs",
    "cli/src/workflow/state.rs",
    "cli/src/workflow/status.rs",
    "cli/src/workflow/yaml.rs",
    "cli/src/workflow/migrate_dvc.rs",
)
DELETED_WORKFLOW_REEXPORT_ADAPTER_SCAN_PATHS = (
    "cli/src/workflow",
    "cli/src/cmd",
    "cli/tests",
)
DELETED_WORKFLOW_REEXPORT_ADAPTER_FORBIDDEN_PATTERNS = {
    "crate::workflow::template",
    "crate::workflow::graph",
    "crate::workflow::lockfile::",
    "crate::workflow::retry",
    "crate::workflow::run_state",
    "crate::workflow::state",
    "crate::workflow::status",
    "crate::workflow::yaml::",
    "crate::workflow::migrate_dvc",
    "crate::workflow::{yaml",
    "crate::workflow::{params, yaml",
    "use crate::workflow::yaml",
    "use crate::workflow::migrate_dvc",
    "crate::workflow::parse_yaml",
    "super::template",
    "super::graph",
    "super::lockfile::",
    "super::retry",
    "super::run_state",
    "super::state",
    "super::status",
    "workflow::template",
    "workflow::graph",
    "crab::workflow::lockfile::",
    "crab::workflow::graph",
    "workflow::retry",
    "workflow::run_state",
    "workflow::state",
    "workflow::status",
    "workflow::migrate_dvc",
    "crab::workflow::yaml::",
    "use crab::workflow::yaml",
    "crab::workflow::parse_yaml",
    "pub mod template;",
    "pub mod graph;",
    "pub mod retry;",
    "pub mod run_state;",
    "pub mod state;",
    "pub mod yaml;",
    "pub mod migrate_dvc;",
    "pub use state::StageState",
    "pub use yaml::",
}
PRIVATE_INTERNAL_PACKAGES = {
    "crab-server-sql-worker",
    "crab-server-query-placement",
    "crab-server-sql-protocol",
    "crab-cli-hosted-target",
    "crab-server-iceberg-metadata",
    "crab-server-discussion-search",
    "crab-server-graphql",
    "crab-server-actions-plan",
    "crab-server-dataset-conversion",
    "crab-server-cell-records",
    "crab-server-cell-protocol",
    "crab-server-cell-application",
    "crab-server-cell-client",
    "crab-server-xet-index",
    "crab-server-dataset-filter",
    "crab-server-dataset-schema",
    "crab-xtask",
    "crab-server",
    "crab-s3-gateway",
    "crab-vfs",
}
# Results exposes workflow reader contracts through the SDK, so Cargo must
# resolve the workflow library from the same package closure as other features.
PUBLISHED_LIBRARY_PACKAGES = {
    "crab-auth",
    "crab-auth-store",
    "crab-cache",
    "crab-cache-store",
    "crab-coordination",
    "crab-diff",
    "crab-git",
    "crab-lfs",
    "crab-metadata",
    "crab-read",
    "crab-remote",
    "crab-remote-git",
    "crab-sdk",
    "crab-staging",
    "crab-storage",
    "crab-types",
    "crab-workflow",
    "crab-write",
    "crab-xet",
}
SHIPPED_BINARY_PACKAGES = {
    "crab-cli": {"crab"},
    "crab-auth-server": {"crab-auth-receive", "crab-auth-view"},
    "crab-cache-server": {"crab-cache-server"},
    "crab-desktop-agent": {"crab-desktop-agent"},
}
SERVER_PACKAGES = {
    "crab-auth-server",
    "crab-cache-server",
    "crab-server",
    "crab-s3-gateway",
}
ALLOWED_SERVER_DEV_FIXTURES = {
    "crab-server": set(),
    "crab-auth-server": set(),
    "crab-cache-server": {"crab-cli", "crab-cache-store"},
    "crab-s3-gateway": set(),
}
# Records feed both durable rows and submission digests. Their encoding must
# remain usable without an HTTP stack or the server's generated UI bundle.
CELL_RECORD_DEPENDENCIES = {"bytes", "serde", "serde_json", "thiserror"}
CELL_RECORD_UI_OR_HTTP = re.compile(
    r"\b(?:axum|http|hyper|crab_server_http|crab_server_assets)\s*::"
    r"|\bcrate::(?:assets|server::http)\b|packages/ui/dist/|/assets\.rs\b"
)
CELL_RUNTIME_SERVER_SOURCE_PATHS = ("server/src", "server/crates")
LEGACY_CELL_PACKAGES = frozenset(
    {"crab-cell-runtime", "crab-cell-app", "crab-cell-host", "crab-cell-peer-http", "crab-ltx", "cellule-runtime", "cellule-app", "cellule-host", "cellule-store", "cellule-ltx"}
)
LEGACY_CELL_IMPORT_PATTERNS = (
    "crab_cell_runtime::", "crab_cell_app::", "crab_cell_host::",
    "crab_cell_peer_http::", "crab_ltx::",
    "cellule_runtime::", "cellule_app::", "cellule_host::", "cellule_store::", "cellule_ltx::",
)
CELL_RUNTIME_SERVER_CONSTRUCTOR_PATTERNS = (
    "CellRuntime::new(",
    "CellRuntime::new_with_replica_host(",
    "CellRuntime::new_with_replica_host_requiring_node_lease(",
    "DurabilityGate::new(",
    "NodeDurability::new(",
    "NodeLogShipper::new_with_telemetry(",
)
CELL_RUNTIME_SERVER_COMPONENT_FIELDS = frozenset(
    {
        "cell_runtime",
        "scheduler_status",
        "peer_receiver",
        "follower_store",
        "node_log_transport",
    }
)
WORKSPACE_DEPENDENCY_POLICY = {
    "crab-desktop-agent": {
        "normal": {
            "crab-auth",
            "crab-auth-store",
            "crab-cache",
            "crab-diff",
            "crab-git",
            "crab-metadata",
            "crab-sdk",
            "crab-storage",
            "crab-types",
            "crab-workflow",
            "crab-xet",
        },
        "dev": {"crab-sdk"},
    },
    "crab-remote": {
        "normal": {"crab-auth", "crab-coordination", "crab-git", "crab-lfs", "crab-metadata", "crab-read", "crab-remote-git", "crab-staging", "crab-storage", "crab-types", "crab-write", "crab-xet"},
        # Checkpoint cancellation fixtures need storage's test-only fault hooks.
        "dev": {"crab-cache", "crab-cache-store", "crab-storage"},
    },
    "crab-sdk": {
        "normal": {"crab-auth", "crab-auth-store", "crab-cache", "crab-cache-store", "crab-coordination", "crab-git", "crab-lfs", "crab-metadata", "crab-read", "crab-remote", "crab-remote-git", "crab-staging", "crab-storage", "crab-types", "crab-workflow", "crab-write", "crab-xet"},
        "dev": {"crab-git", "crab-xet"},
    },
    "crab-write": {"normal": {"crab-coordination", "crab-types", "crab-git", "crab-metadata", "crab-remote-git", "crab-storage", "crab-xet"}},
    # The server composes Git and native Cellar. Hub and package adapters
    # also use the Xet wire format and chunker directly.
    "crab-server-actions-plan": {},
    "crab-server-dataset-conversion": {"normal": {"crab-server-dataset-schema"}},
    "crab-server-cell-records": {},
    "crab-server-cell-protocol": {},
    "crab-server-cell-application": {"normal": {"crab-server-cell-protocol"}},
    "crab-server-cell-client": {"normal": {"crab-server-cell-protocol"}},
    "crab-server-xet-index": {"normal": {"crab-metadata", "crab-server-cell-application", "crab-server-cell-protocol"}},
    "crab-server-dataset-filter": {},
    "crab-server-dataset-schema": {},
    "crab-server-discussion-search": {},
    "crab-server-graphql": {},
    "crab-server-iceberg-metadata": {},
    "crab-server-query-placement": {"normal": {"crab-server-sql-protocol"}},
    "crab-server-sql-protocol": {},
    "crab-server-sql-worker": {"normal": {"crab-server-sql-protocol"}},
    "crab-server": {
        "normal": {
            "crab-server-sql-worker",
            "crab-server-query-placement",
            "crab-server-sql-protocol",
            "crab-server-iceberg-metadata",
            "crab-server-discussion-search",
            "crab-server-graphql",
            "crab-server-actions-plan",
            "crab-server-dataset-conversion",
            "crab-server-cell-records",
            "crab-server-cell-protocol",
            "crab-server-cell-application",
            "crab-server-cell-client",
            "crab-server-xet-index",
            "crab-server-dataset-filter",
            "crab-server-dataset-schema",
            "crab-coordination",
            "crab-git",
            "crab-lfs",
            "crab-metadata",
            "crab-read",
            "crab-remote-git",
            "crab-s3-gateway",
            "crab-storage",
            "crab-types",
            "crab-workflow",
            "crab-write",
            "crab-xet",
            "crab-remote",
        },
    },
    "crab-cli-hosted-target": {},
    "crab-cli": {
        "normal": {
            "crab-cli-hosted-target",
            "crab-auth",
            "crab-auth-store",
            "crab-cache",
            "crab-cache-store",
            "crab-coordination",
            "crab-diff",
            "crab-git",
            "crab-lfs",
            "crab-metadata",
            "crab-read",
            "crab-remote-git",
            "crab-staging",
            "crab-storage",
            "crab-types",
            "crab-workflow",
            "crab-write",
            "crab-xet",
            "crab-vfs",
            "crab-remote",
        },
        "dev": {"crab-cache-server", "crab-storage", "crab-workflow"},
    },
    "crab-auth": {"normal": {"crab-coordination", "crab-git", "crab-types"}},
    "crab-auth-server": {
        "normal": {
            "crab-auth",
            "crab-cache",
            "crab-cache-store",
            "crab-coordination",
            "crab-git",
            "crab-lfs",
            "crab-metadata",
            "crab-read",
            "crab-staging",
            "crab-storage",
            "crab-types",
            "crab-write",
            "crab-xet",
            "crab-remote",
        },
    },
    "crab-auth-store": {
        # view-retention renews captured CDN views with coordination leases.
        "normal": {"crab-auth", "crab-coordination", "crab-git", "crab-storage", "crab-types"},
    },
    "crab-cache": {"normal": {"crab-types", "crab-xet"}},
    "crab-cache-server": {
        "normal": {"crab-cache", "crab-storage", "crab-xet"},
        "dev": {"crab-cache"},
    },
    "crab-cache-store": {
        # The lfs feature keeps CDN LFS reads in the shared disk cache.
        "normal": {"crab-cache", "crab-lfs", "crab-storage", "crab-xet"},
        "dev": {"crab-cache-server", "crab-storage"},
    },
    "crab-coordination": {"normal": {"crab-metadata"}},
    "crab-diff": {"normal": {"crab-types", "crab-xet"}},
    "crab-git": {"normal": {"crab-types"}},
    "crab-lfs": {"normal": {"crab-git", "crab-storage"}},
    "crab-metadata": {"normal": {"crab-storage", "crab-xet"}},
    "crab-read": {
        "normal": {
            "crab-cache",
            "crab-cache-store",
            "crab-coordination",
            "crab-diff",
            "crab-git",
            "crab-lfs",
            "crab-metadata",
            "crab-remote-git",
            "crab-staging",
            "crab-storage",
            "crab-types",
            "crab-xet",
        },
    },
    # The S3 gateway is a product composition boundary for protocol, repository,
    # remote publication, read, write, coordination, LFS, cache, and storage
    # behavior.
    "crab-s3-gateway": {
        "normal": {
            "crab-cache",
            "crab-cache-store",
            "crab-coordination",
            "crab-git",
            "crab-lfs",
            "crab-metadata",
            "crab-read",
            "crab-remote",
            "crab-remote-git",
            "crab-storage",
            "crab-write",
        },
    },
    "crab-remote-git": {
        "normal": {"crab-git", "crab-metadata", "crab-storage", "crab-xet"},
        "dev": {"crab-metadata"},
    },
    "crab-staging": {"normal": {"crab-diff", "crab-xet"}},
    "crab-storage": {"normal": {"crab-types"}},
    "crab-types": {},
    "crab-vfs": {
        "normal": {
            "crab-cache",
            "crab-cache-store",
            "crab-git",
            "crab-lfs",
            "crab-read",
            "crab-staging",
            "crab-storage",
            "crab-types",
            "crab-xet",
        },
        # Retention tests hold coordination claims while mounts read.
        "dev": {"crab-coordination", "crab-metadata", "crab-storage"},
    },
    "crab-workflow": {
        "normal": {"crab-coordination", "crab-storage", "crab-types"}
    },
    "crab-xet": {},
    "crab-xtask": {},
}
WORKSPACE_DEPENDENCY_PATHS = {
    "crab-server-sql-worker": "server/crates/sql-worker",
    "crab-server-query-placement": "server/crates/query-placement",
    "crab-server-sql-protocol": "server/crates/sql-protocol",
    "crab-cli-hosted-target": "cli/crates/hosted-target",
    "crab-server-iceberg-metadata": "server/crates/iceberg-metadata",
    "crab-server-discussion-search": "server/crates/discussion-search",
    "crab-server-graphql": "server/crates/graphql",
    "crab-server-actions-plan": "server/crates/actions-plan",
    "crab-server-dataset-conversion": "server/crates/dataset-conversion",
    "crab-server-cell-records": "server/crates/cell-records",
    "crab-server-cell-protocol": "server/crates/cell-protocol",
    "crab-server-cell-application": "server/crates/cell-application",
    "crab-server-cell-client": "server/crates/cell-client",
    "crab-server-xet-index": "server/crates/xet-index",
    "crab-server-dataset-filter": "server/crates/dataset-filter",
    "crab-server-dataset-schema": "server/crates/dataset-schema",
    "crab-write": "crates/crab-write",
    "crab-server": "server",
    "crab-auth": "crates/crab-auth",
    "crab-auth-server": "crates/crab-auth-server",
    "crab-auth-store": "crates/crab-auth-store",
    "crab-cache": "crates/crab-cache",
    "crab-cache-server": "crates/crab-cache-server",
    "crab-cache-store": "crates/crab-cache-store",
    "crab-coordination": "crates/crab-coordination",
    "crab-diff": "crates/crab-diff",
    "crab-git": "crates/crab-git",
    "crab-lfs": "crates/crab-lfs",
    "crab-metadata": "crates/crab-metadata",
    "crab-read": "crates/crab-read",
    "crab-remote": "crates/crab-remote",
    "crab-remote-git": "crates/crab-remote-git",
    "crab-sdk": "crates/crab-sdk",
    "crab-s3-gateway": "crates/crab-s3-gateway",
    "crab-staging": "crates/crab-staging",
    "crab-storage": "crates/crab-storage",
    "crab-types": "crates/crab-types",
    "crab-vfs": "crates/crab-vfs",
    "crab-workflow": "crates/crab-workflow",
    "crab-xet": "crates/crab-xet",
}
WORKSPACE_XET_DEPENDENCY_VERSIONS = {
    "xet-client": "=1.8.1",
    "xet-core-structures": "=1.8.1",
    "xet-data": "=1.8.1",
    "xet-runtime": "=1.8.1",
}
WORKSPACE_GITOXIDE_DEPENDENCIES = {
    "gix": "0.83.0",
    "gix-attributes": "0.33.0",
    "gix-config": "0.56.0",
    "gix-credentials": "0.38.0",
    "gix-diff": {"version": "0.63.0", "default-features": False},
    "gix-dir": "0.25.0",
    "gix-discover": "0.51.0",
    "gix-features": "0.48.0",
    "gix-filter": "0.30.0",
    "gix-fsck": "0.21.0",
    "gix-glob": "0.26.0",
    "gix-hash": "0.25.0",
    "gix-ignore": "0.21.0",
    "gix-index": "0.51.0",
    "gix-lock": "23.0.0",
    "gix-negotiate": "0.31.0",
    "gix-object": "0.60.0",
    "gix-odb": "0.80.0",
    "gix-pack": "0.70.0",
    "gix-packetline": "0.21.3",
    "gix-pathspec": "0.18.0",
    "gix-prompt": "0.15.0",
    "gix-protocol": "0.61.0",
    "gix-ref": "0.63.0",
    "gix-refspec": "0.41.0",
    "gix-revwalk": "0.31.0",
    "gix-shallow": "0.12.0",
    "gix-status": "0.30.0",
    "gix-tempfile": "23.0.0",
    "gix-transport": "0.57.0",
    "gix-traverse": "0.57.0",
    "gix-url": "0.36.0",
    "gix-validate": "0.11.1",
    "gix-worktree": "0.52.0",
    "gix-worktree-state": "0.30.0",
}
WORKSPACE_PROVIDER_SDK_DEPENDENCIES = {
    "aws-config": "1.13.4",
    "aws-sdk-dynamodb": "1.141.0",
    "aws-sdk-iam": "1.141.0",
    "aws-sdk-s3": "1.163.0",
    "aws-sdk-s3control": "1.143.0",
    "aws-sdk-sts": "1.130.0",
    "azure_core": "0.21",
    "azure_identity": {
        "version": "0.21", "default-features": False,
        "features": ["development", "enable_reqwest_rustls", "old_azure_cli"],
    },
    "azure_mgmt_storage": {
        "version": "0.21", "default-features": False,
        "features": ["default_tag", "enable_reqwest_rustls"],
    },
    "azure_storage": {
        "version": "0.21", "default-features": False,
        "features": ["enable_reqwest_rustls", "hmac_rust"],
    },
    "azure_storage_blobs": {
        "version": "0.21", "default-features": False,
        "features": ["enable_reqwest_rustls", "hmac_rust"],
    },
    "google-cloud-storage": {
        "version": "0.24", "default-features": False,
        "features": ["auth", "rustls-tls"],
    },
    "google-cloud-token": "0.1.2",
}
WORKSPACE_THIRD_PARTY_DEPENDENCIES = {
    "async-trait": "0.1",
    "blake3": "1.8.9",
    "bytes": "1.12.2",
    "futures-util": "0.3",
    "object_store": {"version": "0.14.2", "default-features": False},
    "reqwest": {
        "version": "0.12", "default-features": False,
        "features": ["rustls-tls-native-roots"],
    },
    "rusqlite": {
        "version": "=0.40.2",
        "default-features": False,
        "features": ["bundled", "cache", "fallible_uint"],
    },
    "schemars": "0.8",
    "serde": {"version": "1", "features": ["derive"]},
    "serde_json": "1",
    "serde_yaml": "0.9",
    "tempfile": "3",
    "thiserror": "2.0",
    "tokio": "1.54.1",
    "tokio-util": "0.7.20",
    "toml": "0.8",
    "tracing": "0.1",
}


def repo_root() -> Path:
    return Path(__file__).resolve().parents[1]


def run(args: list[str], root: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )


def cargo_metadata(root: Path, cargo: str) -> dict:
    result = run([cargo, "metadata", "--format-version", "1", "--no-deps"], root)
    if result.returncode != 0:
        raise RuntimeError(result.stdout)
    return json.loads(result.stdout)


def package_roots(metadata: dict) -> dict[str, Path]:
    roots = {}
    for package in metadata["packages"]:
        roots[package["name"]] = Path(package["manifest_path"]).parent
    return roots


def package_by_name(metadata: dict, name: str) -> dict:
    for package in metadata["packages"]:
        if package["name"] == name:
            return package
    raise KeyError(name)


def normal_dependency(package: dict, name: str) -> dict | None:
    for dependency in package["dependencies"]:
        if dependency["name"] == name and dependency["kind"] is None:
            return dependency
    return None


def dev_dependency(package: dict, name: str) -> dict | None:
    for dependency in package["dependencies"]:
        if dependency["name"] == name and dependency["kind"] == "dev":
            return dependency
    return None


def feature(package: dict, name: str) -> list[str]:
    return sorted(package["features"].get(name, []))


def binary_targets(package: dict) -> set[str]:
    return {
        target["name"]
        for target in package["targets"]
        if "bin" in target["kind"]
    }


def check_feature_definitions(package: dict, expected: dict[str, list[str]]) -> list[str]:
    violations: list[str] = []
    for name, expected_values in expected.items():
        actual = feature(package, name)
        expected_sorted = sorted(expected_values)
        if actual != expected_sorted:
            violations.append(
                f"{package['name']}: feature {name} is {actual}; expected {expected_sorted}"
            )
    return violations


def check_object_store_features(metadata: dict) -> bool:
    violations: list[str] = []
    checked = 0
    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        for dependency in package["dependencies"]:
            if dependency["name"] != "object_store":
                continue
            checked += 1
            name = package["name"]
            features = set(dependency["features"])
            if dependency["uses_default_features"]:
                violations.append(f"{name}: object_store uses upstream default features")

            policies = (
                OBJECT_STORE_DEV_IMPLEMENTATION_FEATURES
                if dependency_kind(dependency) == "dev"
                else OBJECT_STORE_IMPLEMENTATION_FEATURES
            )
            allowed = policies.get(name, set())
            if features != allowed:
                expected = ", ".join(sorted(allowed)) or "(none)"
                actual = ", ".join(sorted(features)) or "(none)"
                violations.append(
                    f"{name}: object_store features are {actual}; expected {expected}"
                )

    if not violations:
        print(f"ok: {checked} direct object_store dependencies have explicit feature ownership")
        return True

    print("error: object_store feature ownership drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_product_crates(metadata: dict) -> bool:
    """Keep product-private libraries below their application in every feature set."""
    root = Path(metadata["workspace_root"])
    owners = {"crab-server": "server", "crab-cli": "cli"}
    private = {}
    errors = []
    for package in metadata["packages"]:
        name = package["name"]
        directory = Path(package["manifest_path"]).parent.relative_to(root)
        for product, folder in owners.items():
            prefix = product + "-"
            if not name.startswith(prefix) and not directory.is_relative_to(f"{folder}/crates"):
                continue
            expected = Path(folder, "crates", name.removeprefix(prefix))
            if not name.startswith(prefix) or directory != expected:
                errors.append(f"{name}: expected {prefix}<name> in {folder}/crates/<name>")
            if package["publish"] != []:
                errors.append(f"{name}: product crates must set publish = false")
            private[name] = product

    # Cargo metadata reports the original package name even for renamed,
    # optional and target-specific dependencies. Include build and dev edges.
    for package in metadata["packages"]:
        source = package["name"]
        for dependency in package["dependencies"]:
            target = dependency["name"]
            if source == "crab-server-cell-records" and target not in CELL_RECORD_DEPENDENCIES:
                errors.append(f"{source}: {target} is outside the record encoding dependencies")
            if target in private and private[target] != private.get(source, source):
                errors.append(f"{source}: cannot use {target}, private to {private[target]}")
            if source in private and target in owners:
                errors.append(f"{source}: cannot depend on application {target}")

    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if not errors:
        print(f"ok: {len(private)} product-private crates respect application ownership")
    return not errors


def check_package_release_policy(metadata: dict) -> bool:
    violations: list[str] = []
    product_version = package_by_name(metadata, "crab-cli")["version"]

    classified = (
        PRIVATE_INTERNAL_PACKAGES
        | PUBLISHED_LIBRARY_PACKAGES
        | set(SHIPPED_BINARY_PACKAGES)
    )
    workspace_packages = {package["name"] for package in metadata["packages"]}
    for name in sorted(workspace_packages - classified):
        violations.append(f"{name}: missing package release policy")
    for name in sorted(classified - workspace_packages):
        violations.append(f"{name}: release policy exists for missing package")

    for name in sorted(PRIVATE_INTERNAL_PACKAGES):
        package = package_by_name(metadata, name)
        if package["version"] != "0.1.0":
            violations.append(f"{name}: private split crate version is {package['version']}; expected 0.1.0")
        if package["publish"] != []:
            violations.append(f"{name}: private split crate must set publish = false")

    for name in sorted(PUBLISHED_LIBRARY_PACKAGES):
        package = package_by_name(metadata, name)
        if package["version"] != "0.1.0":
            violations.append(
                f"{name}: SDK dependency version is {package['version']}; expected 0.1.0"
            )
        if package["publish"] == []:
            violations.append(f"{name}: SDK dependency must be publishable")
        # Cargo resolves optional and build dependencies while packaging, even
        # when the consumer disables the feature that uses them.
        for dependency in package["dependencies"]:
            if dependency_kind(dependency) != "dev" and dependency["name"] in PRIVATE_INTERNAL_PACKAGES:
                violations.append(f"{name}: package dependency {dependency['name']} is private")

    for name, expected_bins in sorted(SHIPPED_BINARY_PACKAGES.items()):
        package = package_by_name(metadata, name)
        if package["version"] != product_version:
            violations.append(
                f"{name}: shipped package version is {package['version']}; expected {product_version}"
            )
        actual_bins = binary_targets(package)
        missing = sorted(expected_bins - actual_bins)
        if missing:
            violations.append(f"{name}: missing shipped binary target(s): {', '.join(missing)}")

    if not violations:
        print(
            f"ok: {len(PUBLISHED_LIBRARY_PACKAGES)} SDK libraries are publishable, "
            f"{len(PRIVATE_INTERNAL_PACKAGES)} private crates stay unpublished, "
            "and shipped package versions align"
        )
        return True

    print("error: package release policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_server_fixture_dependencies(metadata: dict) -> bool:
    violations: list[str] = []
    seen_dev_fixtures: dict[str, set[str]] = {
        name: set() for name in SERVER_PACKAGES
    }

    for package in metadata["packages"]:
        package_name = package["name"]
        for dependency in package["dependencies"]:
            server_name = dependency["name"]
            if server_name not in SERVER_PACKAGES:
                continue

            if dependency["kind"] == "dev":
                seen_dev_fixtures[server_name].add(package_name)
                allowed = ALLOWED_SERVER_DEV_FIXTURES[server_name]
                if package_name not in allowed:
                    violations.append(
                        f"{package_name}: dev-depends on {server_name}; expected one of {sorted(allowed)}"
                    )
                continue

            kind = dependency["kind"] or "normal"
            # The browser server hosts the gateway's existing lifecycle. This
            # one-way composition must not admit other server or library edges.
            if (kind == "normal" and package_name == "crab-server"
                    and server_name == "crab-s3-gateway"):
                continue
            violations.append(
                f"{package_name}: {kind}-depends on server package {server_name}"
            )

    for server_name, expected in sorted(ALLOWED_SERVER_DEV_FIXTURES.items()):
        actual = seen_dev_fixtures[server_name]
        if actual != expected:
            violations.append(
                f"{server_name}: dev fixture consumers are {sorted(actual)}; expected {sorted(expected)}"
            )

    if not violations:
        fixture_count = sum(len(consumers) for consumers in seen_dev_fixtures.values())
        print(
            f"ok: server packages stay isolated except the hosted S3 gateway, with {fixture_count} approved dev fixture edges"
        )
        return True

    print("error: server fixture dependency policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def rust_brace_delta(line: str, state: dict[str, object]) -> int:
    """Count Rust braces while ignoring comments and string/character bodies."""
    delta = 0
    index = 0
    while index < len(line):
        if state.get("block_comment", 0):
            end = line.find("*/", index)
            if end < 0:
                return delta
            state["block_comment"] = int(state["block_comment"]) - 1
            index = end + 2
            continue

        raw_hashes = state.get("raw_hashes")
        if raw_hashes is not None:
            terminator = '"' + ("#" * int(raw_hashes))
            end = line.find(terminator, index)
            if end < 0:
                return delta
            state["raw_hashes"] = None
            index = end + len(terminator)
            continue

        string = state.get("string")
        if string is not None:
            if line[index] == "\\":
                index += 2
                continue
            if line[index] == string:
                state["string"] = None
            index += 1
            continue

        if line.startswith("//", index):
            break
        if line.startswith("/*", index):
            state["block_comment"] = int(state.get("block_comment", 0)) + 1
            index += 2
            continue
        if line.startswith("r", index):
            raw = re.match(r'r(#+)?"', line[index:])
            if raw:
                state["raw_hashes"] = len(raw.group(1) or "")
                index += len(raw.group(0))
                continue
        if line[index] == '"':
            state["string"] = '"'
            index += 1
            continue
        if line[index] == "'":
            # Rust lifetimes (`'a`) are not character literals. Only enter
            # character mode when a closing quote is visible on this line.
            escaped = index + 1 < len(line) and line[index + 1] == "\\"
            character = escaped and index + 3 < len(line) and line[index + 3] == "'"
            character = character or index + 2 < len(line) and line[index + 2] == "'"
            if character:
                state["string"] = "'"
                index += 1
                continue
            index += 1
            continue
        if line[index] == "{":
            delta += 1
        elif line[index] == "}":
            delta -= 1
        index += 1
    return delta


def rust_test_module(path: Path) -> bool:
    """Recognize external unit tests only when their owner gates the module."""
    if path.name == "tests.rs":
        owners = [path.with_name(name) for name in ("mod.rs", "lib.rs", "main.rs")]
        declaration = "mod tests;"
    elif path.name.endswith("_tests.rs"):
        owners = [path.with_name(path.stem.removesuffix("_tests") + ".rs")]
        declaration = f'#[path = "{path.name}"]\nmod tests;'
    else:
        return False
    pattern = r"(?m)^#\[cfg\(test\)\]\n(?:#\[[^\]]*\]\n)*" + re.escape(declaration)
    return any(owner.is_file() and re.search(pattern, owner.read_text(encoding="utf-8")) for owner in owners)


def rust_test_only_lines(text: str) -> set[int]:
    """Return one-based lines enclosed by cfg(test) modules or test functions."""
    allowed: set[int] = set()
    state: dict[str, object] = {"block_comment": 0, "raw_hashes": None, "string": None}
    depth = 0
    pending_test_block = False
    active_test_bases: list[int] = []
    for number, line in enumerate(text.splitlines(), start=1):
        if re.search(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]", line):
            pending_test_block = True
        if re.search(r"#\s*\[\s*(?:tokio::)?test(?:\s*\([^]]*\))?\s*\]", line):
            pending_test_block = True

        before = depth
        delta = rust_brace_delta(line, state)
        if active_test_bases or (pending_test_block and delta > 0):
            allowed.add(number)
        if pending_test_block and line.rstrip().endswith(";") and delta == 0:
            pending_test_block = False
        if pending_test_block and delta > 0:
            active_test_bases.append(before)
            pending_test_block = False

        depth += delta
        while active_test_bases and depth <= active_test_bases[-1]:
            active_test_bases.pop()
    return allowed


def rust_struct_body(text: str, name: str) -> list[str] | None:
    """Return one Rust struct body without interpreting nested item bodies."""
    lines = text.splitlines()
    start = next(
        (
            index
            for index, line in enumerate(lines)
            if re.search(rf"\bstruct\s+{re.escape(name)}\s*\{{", line)
        ),
        None,
    )
    if start is None:
        return None
    state: dict[str, object] = {"block_comment": 0, "raw_hashes": None, "string": None}
    depth = 0
    body: list[str] = []
    for index in range(start, len(lines)):
        delta = rust_brace_delta(lines[index], state)
        if index == start and delta == 0:
            return [lines[index].split("{", 1)[1].rsplit("}", 1)[0]]
        if index > start:
            body.append(lines[index])
        depth += delta
        if index > start and depth == 0:
            return body[:-1]
    return None


def production_struct_fields(text: str, name: str) -> set[str]:
    """Find unguarded fields in one production struct."""
    body = rust_struct_body(text, name)
    if body is None:
        return set()
    fields: set[str] = set()
    cfg_test = False
    for line in body:
        stripped = line.strip()
        if re.search(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]", stripped):
            cfg_test = True
            continue
        if stripped.startswith("#") or not stripped:
            continue
        matches = list(re.finditer(r"(?:^|,)\s*(?:pub(?:\([^)]*\))?\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:", stripped))
        if matches:
            if not cfg_test:
                fields.update(match.group(1) for match in matches)
            cfg_test = False
        elif not stripped.startswith(","):
            cfg_test = False
    return fields


def check_cell_runtime_server_boundary(root: Path, metadata: dict) -> bool:
    """Keep the removed Cell crates out of the workspace and HTTP server."""
    violations: list[str] = []
    for package in metadata["packages"]:
        if package["name"] in LEGACY_CELL_PACKAGES:
            violations.append(f"{package['name']}: removed Cell package remains in metadata")
        for dependency in package["dependencies"]:
            if dependency["name"] in LEGACY_CELL_PACKAGES:
                violations.append(
                    f"{package['name']}: depends on removed {dependency['name']} package"
                )

    for relative_path in CELL_RUNTIME_SERVER_SOURCE_PATHS:
        path = root / relative_path
        if not path.exists():
            violations.append(f"{relative_path}: missing Cell runtime boundary scan path")
            continue
        candidates = [path] if path.is_file() else sorted(path.rglob("*.rs"))
        for candidate in candidates:
            relative = rel(root, candidate)
            text = candidate.read_text(encoding="utf-8")
            codec = relative == "server/src/cells/records.rs" or relative.startswith(
                "server/crates/cell-records/"
            )
            allowed_lines = rust_test_only_lines(text)
            if (
                candidate.name == "tests.rs"
                or candidate.name.endswith("_tests.rs")
                or "tests" in candidate.relative_to(path).parts
            ):
                allowed_lines.update(range(1, len(text.splitlines()) + 1))
            for number, line in enumerate(text.splitlines(), start=1):
                code = line.split("//", 1)[0]
                if codec and CELL_RECORD_UI_OR_HTTP.search(code):
                    violations.append(f"{relative}:{number}: record codecs must stay independent of HTTP and UI")
                if any(pattern in line for pattern in LEGACY_CELL_IMPORT_PATTERNS):
                    violations.append(f"{relative}:{number}: {line.strip()}")
                if (
                    number not in allowed_lines
                    and relative != "server/src/cells/runtime.rs"
                    and (
                        # Renaming Node or taking a function pointer still transfers startup.
                        re.search(r"::\s*start_external\b", code)
                        or any(pattern in code for pattern in CELL_RUNTIME_SERVER_CONSTRUCTOR_PATTERNS)
                    )
                ):
                    violations.append(
                        f"{relative}:{number}: native Cellar construction belongs in cells/runtime.rs"
                    )
            if re.search(r"\bstruct\s+Server\b", text):
                production = "\n".join(
                    line for number, line in enumerate(text.splitlines(), 1) if number not in allowed_lines
                )
                escaped = production_struct_fields(production, "Server") & CELL_RUNTIME_SERVER_COMPONENT_FIELDS
                for field in sorted(escaped):
                    violations.append(
                        f"{relative}: production Server field {field!r} is a retired runtime component; retain native ownership inside Cellar"
                    )

    if not violations:
        print("ok: removed Cell packages stay outside the workspace and server")
        return True

    print("error: crab-server escaped the canonical Cell runtime boundary:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def dependency_kind(dependency: dict) -> str:
    return dependency["kind"] or "normal"


# Edges that only provider-cdn may add, and what else that feature may enable
# besides the operator CDN adapter.
OPTIONAL_CDN_COMPOSITION = {
    "crab-server": {
        "edges": {"crab-auth-store": [], "crab-cache": ["local-cache"], "crab-cache-store": []},
        "enables": {"dep:crab-cache", "dep:crab-cache-store", "crab-cache-store/lfs", "crab-s3-gateway/provider-cdn"},
        "qualification": {"crab-s3-gateway/provider-cdn-qualification"},
    },
    "crab-s3-gateway": {
        "edges": {"crab-auth-store": []},
        "enables": {"crab-cache-store/lfs"},
        "qualification": set(),
    },
}


def is_optional_cdn_composition(package: dict, dependency: dict) -> bool:
    composition = OPTIONAL_CDN_COMPOSITION.get(package["name"])
    if composition is None:
        return False
    edges = composition["edges"]
    name = dependency["name"]
    if (name not in edges or dependency_kind(dependency) != "normal"
            or not dependency.get("optional") or dependency.get("uses_default_features", True)
            or dependency.get("features") != edges[name] or dependency.get("rename") is not None):
        return False
    features = package.get("features", {})
    adapter = {"dep:crab-auth-store", "crab-auth-store/operator-cdn"}
    if not adapter <= set(features.get("provider-cdn", [])) <= adapter | composition["enables"]:
        return False
    qualification = {"provider-cdn", "crab-storage/provider-cdn-qualification"} | composition["qualification"]
    if set(features.get("provider-cdn-qualification", [])) != qualification:
        return False
    # Any additional path into these features could activate the adapter on an
    # ordinary build, including through an intermediate feature.
    protected = {"provider-cdn", "provider-cdn-qualification"} | set(edges) | {f"dep:{edge}" for edge in edges}
    protected |= composition["enables"] | composition["qualification"]
    scoped = tuple(f"{edge}{separator}" for edge in edges for separator in ("/", "?/"))
    return all(item not in protected and not item.startswith(scoped)
               for feature, enabled in features.items()
               if feature not in {"provider-cdn", "provider-cdn-qualification"}
               for item in enabled)


def check_workspace_dependency_policy(metadata: dict) -> bool:
    violations: list[str] = []
    workspace_packages = {package["name"] for package in metadata["packages"]}

    missing_policy = sorted(workspace_packages - set(WORKSPACE_DEPENDENCY_POLICY))
    for name in missing_policy:
        violations.append(f"{name}: missing workspace dependency policy entry")

    stale_policy = sorted(set(WORKSPACE_DEPENDENCY_POLICY) - workspace_packages)
    for name in stale_policy:
        violations.append(f"{name}: policy exists for package missing from cargo metadata")

    checked_edges = 0
    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        package_name = package["name"]
        allowed_by_kind = WORKSPACE_DEPENDENCY_POLICY.get(package_name, {})
        for feature, enabled in package.get("features", {}).items():
            if {"crab-storage/test-support", "crab-storage?/test-support"} & set(enabled):
                violations.append(f"{package_name}/{feature}: cannot enable storage test-support outside dev dependencies")
        for dependency in package["dependencies"]:
            dependency_name = dependency["name"]
            if dependency_name not in workspace_packages:
                continue
            checked_edges += 1
            kind = dependency_kind(dependency)
            allowed = allowed_by_kind.get(kind, set())
            if dependency_name == "crab-storage" and "test-support" in dependency.get("features", []):
                if (kind != "dev" or dependency["features"] != ["test-support"]
                        or dependency.get("uses_default_features", True) or dependency.get("rename") is not None):
                    violations.append(f"{package_name}: storage test-support requires a dev-only feature overlay")
                    continue
                # A feature overlay on an admitted production dependency adds
                # test hooks without introducing another crate to the graph.
                if (dependency_name in allowed_by_kind.get("normal", set())
                        and normal_dependency(package, dependency_name) is not None):
                    continue
            if dependency_name not in allowed and not is_optional_cdn_composition(package, dependency):
                expected = {
                    allowed_kind: sorted(dependencies)
                    for allowed_kind, dependencies in sorted(allowed_by_kind.items())
                    if dependencies
                }
                violations.append(
                    f"{package_name}: {kind}-depends on {dependency_name}; expected policy {expected}"
                )

    if not violations:
        print(
            f"ok: {checked_edges} direct workspace dependency edges match production/dev policy"
        )
        return True

    print("error: workspace dependency production/dev policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def manifest_dependency_tables(manifest: dict) -> list[tuple[str, dict]]:
    tables: list[tuple[str, dict]] = []
    for table_name in ("dependencies", "dev-dependencies", "build-dependencies"):
        table = manifest.get(table_name)
        if isinstance(table, dict):
            tables.append((table_name, table))

    target = manifest.get("target")
    if isinstance(target, dict):
        for target_name, target_manifest in sorted(target.items()):
            if not isinstance(target_manifest, dict):
                continue
            for table_name in ("dependencies", "dev-dependencies", "build-dependencies"):
                table = target_manifest.get(table_name)
                if isinstance(table, dict):
                    tables.append((f"target.{target_name}.{table_name}", table))

    return tables


def rel(root: Path, path: Path) -> str:
    try:
        return path.relative_to(root).as_posix()
    except ValueError:
        return path.as_posix()


def normalized_workspace_entry(entry: object) -> object:
    if not isinstance(entry, dict):
        return entry

    normalized: dict[str, object] = {}
    for key, value in sorted(entry.items()):
        if key == "features" and isinstance(value, list):
            normalized[key] = sorted(value)
            continue
        normalized[key] = value
    return normalized


def check_workspace_dependency_sources(root: Path, metadata: dict) -> bool:
    violations: list[str] = []
    inherited_refs = 0

    root_manifest_path = root / "Cargo.toml"
    root_manifest = tomllib.loads(root_manifest_path.read_text(encoding="utf-8"))
    workspace_dependencies = root_manifest.get("workspace", {}).get("dependencies", {})

    for name, expected_path in sorted(WORKSPACE_DEPENDENCY_PATHS.items()):
        entry = workspace_dependencies.get(name)
        if not isinstance(entry, dict):
            violations.append(f"Cargo.toml: workspace dependency {name} must be a table")
            continue
        if entry.get("path") != expected_path:
            violations.append(
                f"Cargo.toml: workspace dependency {name} path is {entry.get('path')!r}; expected {expected_path!r}"
            )
        if entry.get("default-features") is not False:
            violations.append(
                f"Cargo.toml: workspace dependency {name} must set default-features = false"
            )

    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        manifest_path = Path(package["manifest_path"])
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        for table_name, table in manifest_dependency_tables(manifest):
            for dependency_name, dependency in sorted(table.items()):
                if dependency_name not in WORKSPACE_DEPENDENCY_PATHS:
                    continue
                inherited_refs += 1
                label = f"{rel(root, manifest_path)}:{table_name}.{dependency_name}"
                if (
                    package["name"] in PUBLISHED_LIBRARY_PACKAGES
                    and table_name.endswith("dev-dependencies")
                    and dependency_name in SERVER_PACKAGES
                ):
                    expected_path = Path(
                        os.path.relpath(
                            root / WORKSPACE_DEPENDENCY_PATHS[dependency_name],
                            manifest_path.parent,
                        )
                    ).as_posix()
                    if dependency != {"path": expected_path}:
                        violations.append(
                            f"{label}: publishable crate server fixture must be the path-only dependency {expected_path!r}"
                        )
                    continue
                if not isinstance(dependency, dict):
                    violations.append(f"{label}: internal Crab dependency must inherit workspace")
                    continue
                if "path" in dependency:
                    violations.append(
                        f"{label}: inline path {dependency['path']!r} must move to workspace.dependencies"
                    )
                if dependency.get("workspace") is not True:
                    violations.append(f"{label}: missing workspace = true")

    if not violations:
        print(
            f"ok: {len(WORKSPACE_DEPENDENCY_PATHS)} internal workspace dependencies are centralized with {inherited_refs} inherited refs"
        )
        return True

    print("error: internal workspace dependency source policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_workspace_xet_dependency_sources(root: Path, metadata: dict) -> bool:
    violations: list[str] = []
    inherited_refs = 0

    root_manifest_path = root / "Cargo.toml"
    root_manifest = tomllib.loads(root_manifest_path.read_text(encoding="utf-8"))
    workspace_dependencies = root_manifest.get("workspace", {}).get("dependencies", {})

    for name, expected_version in sorted(WORKSPACE_XET_DEPENDENCY_VERSIONS.items()):
        entry = workspace_dependencies.get(name)
        if isinstance(entry, str):
            actual_version = entry
        elif isinstance(entry, dict):
            actual_version = entry.get("version")
            if "path" in entry:
                violations.append(
                    f"Cargo.toml: workspace Xet dependency {name} must use crates.io, not path {entry['path']!r}"
                )
        else:
            violations.append(
                f"Cargo.toml: workspace Xet dependency {name} must declare version {expected_version!r}"
            )
            continue

        if actual_version != expected_version:
            violations.append(
                f"Cargo.toml: workspace Xet dependency {name} version is {actual_version!r}; expected {expected_version!r}"
            )

    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        manifest_path = Path(package["manifest_path"])
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        for table_name, table in manifest_dependency_tables(manifest):
            for dependency_name, dependency in sorted(table.items()):
                if dependency_name not in WORKSPACE_XET_DEPENDENCY_VERSIONS:
                    continue
                inherited_refs += 1
                label = f"{rel(root, manifest_path)}:{table_name}.{dependency_name}"
                if not isinstance(dependency, dict):
                    violations.append(f"{label}: Xet dependency must inherit workspace")
                    continue
                if "path" in dependency:
                    violations.append(
                        f"{label}: inline path {dependency['path']!r} must move to workspace.dependencies"
                    )
                if dependency.get("workspace") is not True:
                    violations.append(f"{label}: missing workspace = true")

    if not violations:
        print(
            f"ok: {len(WORKSPACE_XET_DEPENDENCY_VERSIONS)} published Xet dependencies are centralized with {inherited_refs} inherited refs"
        )
        return True

    print("error: Xet workspace dependency source policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_workspace_gitoxide_dependency_sources(root: Path, metadata: dict) -> bool:
    violations: list[str] = []
    inherited_refs = 0

    root_manifest_path = root / "Cargo.toml"
    root_manifest = tomllib.loads(root_manifest_path.read_text(encoding="utf-8"))
    workspace_dependencies = root_manifest.get("workspace", {}).get("dependencies", {})

    for name, expected_entry in sorted(WORKSPACE_GITOXIDE_DEPENDENCIES.items()):
        entry = workspace_dependencies.get(name)
        if normalized_workspace_entry(entry) != normalized_workspace_entry(expected_entry):
            violations.append(
                f"Cargo.toml: workspace Gitoxide dependency {name} is {entry!r}; expected {expected_entry!r}"
            )

    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        manifest_path = Path(package["manifest_path"])
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        for table_name, table in manifest_dependency_tables(manifest):
            for dependency_name, dependency in sorted(table.items()):
                if dependency_name not in WORKSPACE_GITOXIDE_DEPENDENCIES:
                    continue
                inherited_refs += 1
                label = f"{rel(root, manifest_path)}:{table_name}.{dependency_name}"
                if not isinstance(dependency, dict):
                    violations.append(f"{label}: Gitoxide dependency must inherit workspace")
                    continue
                if "path" in dependency:
                    violations.append(
                        f"{label}: inline path {dependency['path']!r} must move to workspace.dependencies"
                    )
                if "version" in dependency:
                    violations.append(
                        f"{label}: local version {dependency['version']!r} must move to workspace.dependencies"
                    )
                if dependency.get("workspace") is not True:
                    violations.append(f"{label}: missing workspace = true")

    if not violations:
        print(
            f"ok: {len(WORKSPACE_GITOXIDE_DEPENDENCIES)} Gitoxide dependencies are centralized with {inherited_refs} inherited refs"
        )
        return True

    print("error: Gitoxide workspace dependency source policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_workspace_provider_sdk_dependency_sources(root: Path, metadata: dict) -> bool:
    violations: list[str] = []
    inherited_refs = 0

    root_manifest_path = root / "Cargo.toml"
    root_manifest = tomllib.loads(root_manifest_path.read_text(encoding="utf-8"))
    workspace_dependencies = root_manifest.get("workspace", {}).get("dependencies", {})

    for name, expected_entry in sorted(WORKSPACE_PROVIDER_SDK_DEPENDENCIES.items()):
        entry = workspace_dependencies.get(name)
        if normalized_workspace_entry(entry) != normalized_workspace_entry(expected_entry):
            violations.append(
                f"Cargo.toml: workspace provider SDK dependency {name} is {entry!r}; expected {expected_entry!r}"
            )

    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        manifest_path = Path(package["manifest_path"])
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        for table_name, table in manifest_dependency_tables(manifest):
            for dependency_name, dependency in sorted(table.items()):
                if dependency_name not in WORKSPACE_PROVIDER_SDK_DEPENDENCIES:
                    continue
                inherited_refs += 1
                label = f"{rel(root, manifest_path)}:{table_name}.{dependency_name}"
                if not isinstance(dependency, dict):
                    violations.append(f"{label}: provider SDK dependency must inherit workspace")
                    continue
                if "version" in dependency:
                    violations.append(
                        f"{label}: local version {dependency['version']!r} must move to workspace.dependencies"
                    )
                if "default-features" in dependency:
                    violations.append(
                        f"{label}: local default-features must move to workspace.dependencies"
                    )
                if dependency.get("workspace") is not True:
                    violations.append(f"{label}: missing workspace = true")

    if not violations:
        print(
            f"ok: {len(WORKSPACE_PROVIDER_SDK_DEPENDENCIES)} cloud/provider SDK dependency versions are centralized with {inherited_refs} inherited refs"
        )
        return True

    print("error: provider SDK workspace dependency source policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_workspace_third_party_dependency_sources(root: Path, metadata: dict) -> bool:
    violations: list[str] = []
    inherited_refs = 0

    root_manifest_path = root / "Cargo.toml"
    root_manifest = tomllib.loads(root_manifest_path.read_text(encoding="utf-8"))
    workspace_dependencies = root_manifest.get("workspace", {}).get("dependencies", {})

    for name, expected_entry in sorted(WORKSPACE_THIRD_PARTY_DEPENDENCIES.items()):
        entry = workspace_dependencies.get(name)
        if normalized_workspace_entry(entry) != normalized_workspace_entry(expected_entry):
            violations.append(
                f"Cargo.toml: workspace dependency {name} is {entry!r}; expected {expected_entry!r}"
            )

    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        manifest_path = Path(package["manifest_path"])
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        for table_name, table in manifest_dependency_tables(manifest):
            for dependency_name, dependency in sorted(table.items()):
                if dependency_name not in WORKSPACE_THIRD_PARTY_DEPENDENCIES:
                    continue
                inherited_refs += 1
                label = f"{rel(root, manifest_path)}:{table_name}.{dependency_name}"
                if not isinstance(dependency, dict):
                    violations.append(f"{label}: third-party dependency must inherit workspace")
                    continue
                if "version" in dependency:
                    violations.append(
                        f"{label}: local version {dependency['version']!r} must move to workspace.dependencies"
                    )
                if "default-features" in dependency:
                    violations.append(
                        f"{label}: local default-features must move to workspace.dependencies"
                    )
                if dependency.get("workspace") is not True:
                    violations.append(f"{label}: missing workspace = true")

    if not violations:
        print(
            f"ok: {len(WORKSPACE_THIRD_PARTY_DEPENDENCIES)} shared third-party dependency versions are centralized with {inherited_refs} inherited refs"
        )
        return True

    print("error: shared third-party dependency source policy drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def cargo_tree_lines(root: Path, cargo: str, args: list[str]) -> list[str]:
    # Keep Cargo's download/progress chatter out of the machine-parsed tree.
    result = run([cargo, "tree", "--quiet", *args], root)
    if result.returncode != 0:
        raise RuntimeError(result.stdout)
    return [
        line
        for line in result.stdout.splitlines()
        if line.strip() and "Blocking waiting for file lock" not in line
    ]


def tree_contains_package(lines: list[str], package: str) -> bool:
    marker = f"{package} v"
    return any(marker in line for line in lines)


def check_tree_packages(
    root: Path,
    cargo: str,
    label: str,
    args: list[str],
    *,
    required: set[str] | None = None,
    forbidden: set[str] | None = None,
) -> bool:
    required = required or set()
    forbidden = forbidden or set()

    try:
        lines = cargo_tree_lines(root, cargo, args)
    except RuntimeError as error:
        print(f"error: cargo tree for {label} failed:", file=sys.stderr)
        print(error, file=sys.stderr)
        return False

    missing = sorted(package for package in required if not tree_contains_package(lines, package))
    present_forbidden = sorted(
        package for package in forbidden if tree_contains_package(lines, package)
    )

    if not missing and not present_forbidden:
        print(f"ok: {label}")
        return True

    print(f"error: dependency budget drifted for {label}:", file=sys.stderr)
    for package in missing:
        print(f"  missing expected package: {package}", file=sys.stderr)
    for package in present_forbidden:
        print(f"  unexpected package: {package}", file=sys.stderr)
    return False


def check_reverse_dependency_is_self(root: Path, cargo: str, package: str) -> bool:
    try:
        lines = cargo_tree_lines(
            root,
            cargo,
            ["-i", package, "--edges", "normal", "--depth", "2"],
        )
    except RuntimeError as error:
        print(f"error: cargo tree -i {package} failed:", file=sys.stderr)
        print(error, file=sys.stderr)
        return False

    if len(lines) == 1 and lines[0].startswith(f"{package} "):
        print(f"ok: {package} has no normal reverse consumers")
        return True

    print(f"error: {package} has unexpected normal reverse consumers:", file=sys.stderr)
    for line in lines:
        print(f"  {line}", file=sys.stderr)
    return False


def check_xet_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-xet")
    violations: list[str] = []

    for name in XET_MODULE_REQUIRED_NORMAL_PACKAGES:
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-xet: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-xet: {name} must stay non-optional")

    for dependency in package["dependencies"]:
        if dependency["kind"] is not None:
            continue
        name = dependency["name"]
        if dependency["optional"]:
            if name not in XET_MODULE_OPTIONAL_PACKAGES:
                violations.append(f"crab-xet: optional dependency {name} is not admitted")
        elif name not in XET_MODULE_REQUIRED_NORMAL_PACKAGES:
            violations.append(f"crab-xet: normal dependency {name} is not admitted")

    tokio = normal_dependency(package, "tokio")
    if tokio is not None and sorted(tokio["features"]) != ["sync"]:
        violations.append(
            f"crab-xet: optional tokio features must stay ['sync'], got {sorted(tokio['features'])}"
        )

    for scan_path in XET_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in XET_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")
                if candidate.name != "chunker.rs" and "xet_data::" in line:
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")
                if candidate.name != "upload_concurrency.rs" and (
                    "xet_client::" in line or "xet_runtime::" in line or "tokio::" in line
                ):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-xet stays Xet data-plane owned without domain policy")
        return True

    print("error: crab-xet data-plane scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_xet_feature_budget(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-xet")
    violations = check_feature_definitions(
        package,
        {
            "default": [],
            "chunker": ["dep:xet-data"],
            "upload-concurrency": ["dep:tokio", "dep:xet-client", "dep:xet-runtime"],
        },
    )

    for name in ("tokio", "xet-client", "xet-data", "xet-runtime"):
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-xet: {name} must stay optional")

    checks = [
        check_tree_packages(
            root,
            cargo,
            "default crab-xet exposes only the Xet compatibility tax",
            ["-p", "crab-xet", "--edges", "normal", "--depth", "2"],
            required={"xet-core-structures", "xet-runtime"},
            forbidden={"xet-data", "xet-client"},
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-xet/chunker exposes the CDC chunker cost",
            [
                "-p",
                "crab-xet",
                "--features",
                "chunker",
                "--edges",
                "normal",
                "--depth",
                "2",
            ],
            required={"xet-data", "xet-client"},
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-xet/upload-concurrency exposes upload controller cost",
            [
                "-p",
                "crab-xet",
                "--features",
                "upload-concurrency",
                "--edges",
                "normal",
                "--depth",
                "2",
            ],
            required={"xet-client", "xet-runtime"},
            forbidden={"xet-data"},
        ),
    ]

    if not violations:
        print("ok: crab-xet feature budget is explicit")
        return all(checks)

    print("error: crab-xet manifest feature budget drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_coordination_feature_budget(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-coordination")
    violations = check_feature_definitions(
        package,
        {
            "default": [],
            "object-store-lock": [
                "dep:bytes",
                "dep:crab-metadata",
                "dep:futures-util",
                "dep:object_store",
                "dep:tokio-util",
                "dep:tracing",
                "dep:uuid",
                "tokio/macros",
                "tokio/rt",
                "tokio/time",
            ],
            "coordinator-cosmosdb": [
                "dep:azure_core",
                "dep:azure_identity",
                "dep:reqwest",
                "dep:urlencoding",
            ],
            "coordinator-dynamodb": ["dep:aws-config", "dep:aws-sdk-dynamodb"],
            "coordinator-spanner": [
                "dep:google-cloud-storage",
                "dep:google-cloud-token",
                "dep:reqwest",
            ],
        },
    )

    for name in COORDINATION_RUNTIME_PACKAGES:
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-coordination: {name} must stay optional")

    for name in COORDINATION_OBJECT_STORE_LOCK_PACKAGES:
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-coordination: {name} must stay optional")

    tree_ok = check_tree_packages(
        root,
        cargo,
        "default crab-coordination excludes provider runtimes",
        ["-p", "crab-coordination", "--edges", "normal", "--depth", "2"],
        forbidden=COORDINATION_RUNTIME_PACKAGES | COORDINATION_OBJECT_STORE_LOCK_PACKAGES,
    )

    if not violations:
        print("ok: crab-coordination optional runtimes are feature-gated")
        return tree_ok

    print("error: crab-coordination feature budget drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_coordination_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-coordination")
    violations: list[str] = []

    # Revocation must decode the canonical ref head, without pulling in persistence.
    for name, enabled in package.get("features", {}).items():
        for item in enabled:
            if item.startswith(("crab-metadata/", "crab-metadata?/")) or (
                item in {"dep:crab-metadata", "crab-metadata"} and name != "object-store-lock"
            ):
                violations.append(f"crab-coordination/{name}: cannot enable {item}")

    for name in COORDINATION_MODULE_REQUIRED_NORMAL_PACKAGES:
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-coordination: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-coordination: {name} must stay non-optional")

    tokio = normal_dependency(package, "tokio")
    if tokio is not None and sorted(tokio["features"]) != ["sync"]:
        violations.append(
            f"crab-coordination: default tokio features must stay ['sync'], got {sorted(tokio['features'])}"
        )

    for dependency in package["dependencies"]:
        if dependency["kind"] is not None:
            continue
        name = dependency["name"]
        if name == "crab-metadata" and (
            dependency["features"] or dependency["uses_default_features"] or dependency["rename"]
        ):
            violations.append("crab-coordination: require the featureless crab-metadata codec without aliases")
        if dependency["optional"]:
            if name not in COORDINATION_MODULE_ALLOWED_OPTIONAL_PACKAGES:
                violations.append(f"crab-coordination: optional dependency {name} is not admitted")
        elif name not in COORDINATION_MODULE_REQUIRED_NORMAL_PACKAGES:
            violations.append(f"crab-coordination: normal dependency {name} is not admitted")

    for scan_path in COORDINATION_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            source = candidate.relative_to(root / scan_path)
            for index, line in enumerate(text.splitlines(), start=1):
                # Keep checking the rest of the line for unrelated imports.
                checked = line
                if source == Path("error.rs"):
                    checked = checked.replace("crab_metadata::error::MetadataError", "")
                elif source.parent == Path("gc_fence"):
                    checked = re.sub(
                        r"\bcrab_metadata::capsule_protocol::(?:capsule_ref_name_(?:from_)?key\b"
                        r"|\{CapsuleRefHead, capsule_ref_name_key\})", "", line,
                    )
                if any(pattern in checked for pattern in COORDINATION_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-coordination stays coordination-owned without cross-domain policy")
        return True

    print("error: crab-coordination coordination scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_cache_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-cache")
    violations: list[str] = []

    for name in ("crab-types", "crab-xet", "serde", "thiserror", "tracing"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-cache: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-cache: {name} must stay non-optional")

    xet_dependency = normal_dependency(package, "crab-xet")
    if xet_dependency is not None and xet_dependency["features"]:
        violations.append("crab-cache: crab-xet dependency must not enable chunker/client features")

    for name in CACHE_MODULE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-cache: {name} must not be a normal dependency")

    for scan_path in CACHE_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if line.strip() in CACHE_MODULE_TEST_LINES.get(rel(root, candidate), set()):
                    continue
                if any(pattern in line for pattern in CACHE_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")
                if candidate.name != "xet_chunk_cache.rs" and any(
                    pattern in line for pattern in CACHE_MODULE_XET_RUNTIME_PATTERNS
                ):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-cache stays client/shared cache without server or storage policy")
        return True

    print("error: crab-cache client/shared cache scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_cache_feature_budget(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-cache")
    violations = check_feature_definitions(
        package,
        {
            "default": [],
            "active-probe": ["dep:reqwest"],
            "local-cache": [
                "dep:errno", "dep:filetime", "dep:fs4", "dep:libc",
                "dep:rusqlite", "rusqlite?/hooks", "dep:sha2", "dep:tokio", "dep:tokio-util",
            ],
            "remote-client": ["active-probe", "dep:futures-util", "dep:tokio"],
            "xet-chunk-cache": [
                "dep:async-trait",
                "dep:crc32fast",
                "dep:errno",
                "dep:fs4",
                "dep:libc",
                "dep:rusqlite",
                "dep:tokio",
                "dep:tokio-util",
                "dep:xet-client",
                "dep:xet-runtime",
            ],
        },
    )

    for name in (
        "async-trait",
        "crc32fast",
        "errno",
        "filetime",
        "fs4",
        "libc",
        "reqwest",
        "rusqlite",
        "sha2",
        "tokio",
        "tokio-util",
        "xet-client",
        "xet-runtime",
    ):
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-cache: {name} must stay optional")

    if normal_dependency(package, "crab-cache-server") is not None:
        violations.append("crab-cache: crab-cache-server must not be a normal dependency")

    checks = [
        check_tree_packages(
            root,
            cargo,
            "default crab-cache excludes persistence, HTTP, storage, and server runtime",
            ["-p", "crab-cache", "--edges", "normal", "--depth", "2"],
            forbidden=CACHE_DEFAULT_FORBIDDEN_PACKAGES,
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-cache/local-cache exposes only local persistence cost",
            [
                "-p",
                "crab-cache",
                "--features",
                "local-cache",
                "--edges",
                "normal",
                "--depth",
                "2",
            ],
            required={"errno", "filetime", "fs4", "libc", "rusqlite", "sha2", "tokio", "tokio-util"},
            forbidden={"crab-cache-server", "crab-storage", "object_store", "reqwest", "xet-client"},
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-cache/active-probe exposes only active probe HTTP cost",
            [
                "-p",
                "crab-cache",
                "--features",
                "active-probe",
                "--edges",
                "normal",
                "--depth",
                "2",
            ],
            required={"reqwest"},
            forbidden={"crab-cache-server", "crab-storage", "filetime", "object_store", "rusqlite", "xet-client"},
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-cache/remote-client exposes only HTTP client cost",
            [
                "-p",
                "crab-cache",
                "--features",
                "remote-client",
                "--edges",
                "normal",
                "--depth",
                "2",
            ],
            required={"reqwest", "tokio"},
            forbidden={"crab-cache-server", "crab-storage", "filetime", "object_store", "rusqlite", "xet-client"},
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-cache/xet-chunk-cache exposes only range-cache and private catalog cost",
            [
                "-p",
                "crab-cache",
                "--features",
                "xet-chunk-cache",
                "--edges",
                "normal",
                "--depth",
                "2",
            ],
            required={
                "async-trait",
                "crc32fast",
                "errno",
                "fs4",
                "libc",
                "rusqlite",
                "tokio",
                "tokio-util",
                "xet-client",
                "xet-runtime",
            },
            forbidden={"crab-cache-server", "crab-storage", "filetime", "object_store"},
        ),
    ]

    if not violations:
        print("ok: crab-cache feature costs are explicit")
        return all(checks)

    print("error: crab-cache feature budget drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_cache_store_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-cache-store")
    violations: list[str] = []

    for name in (
        "async-trait",
        "bytes",
        "crab-cache",
        "crab-storage",
        "crab-xet",
        "futures-util",
        "object_store",
        "thiserror",
        "tracing",
    ):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-cache-store: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-cache-store: {name} must stay non-optional")

    cache_dependency = normal_dependency(package, "crab-cache")
    if cache_dependency is not None and sorted(cache_dependency["features"]) != ["local-cache"]:
        violations.append(
            "crab-cache-store: normal crab-cache dependency must enable only local-cache"
        )

    object_store = normal_dependency(package, "object_store")
    if object_store is not None:
        if object_store["uses_default_features"]:
            violations.append("crab-cache-store: object_store must disable default features")
        if object_store["features"]:
            violations.append("crab-cache-store: object_store must stay featureless")

    for name in CACHE_STORE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-cache-store: {name} must not be a normal dependency")

    lfs = normal_dependency(package, "crab-lfs")
    if lfs is not None and (
        not lfs["optional"] or "dep:crab-lfs" not in package.get("features", {}).get("lfs", [])
    ):
        violations.append("crab-cache-store: crab-lfs must stay lfs-gated")

    if dev_dependency(package, "crab-cache-server") is None:
        violations.append("crab-cache-store: cache-server fixture dependency should stay dev-only")

    for scan_path in CACHE_STORE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            if rust_test_module(candidate):
                continue
            production_text = text.partition("\n#[cfg(test)]")[0]
            patterns = CACHE_STORE_SOURCE_FORBIDDEN_PATTERNS - CACHE_STORE_FEATURE_SOURCE_PATTERNS.get(
                rel(root, candidate), set()
            )
            for index, line in enumerate(production_text.splitlines(), start=1):
                if any(pattern in line for pattern in patterns):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-cache-store stays a cache/storage Adapter without server policy")
        return True

    print("error: crab-cache-store Adapter scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_cache_store_budget(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-cache-store")
    violations = check_feature_definitions(
        package,
        {
            "default": [],
            "remote-client": ["crab-cache/remote-client"],
        },
    )

    cache_dependency = normal_dependency(package, "crab-cache")
    if cache_dependency is None:
        violations.append("crab-cache-store: missing normal crab-cache dependency")
    elif sorted(cache_dependency["features"]) != ["local-cache"]:
        violations.append(
            "crab-cache-store: normal crab-cache dependency must enable only local-cache"
        )

    object_store = normal_dependency(package, "object_store")
    if object_store is None:
        violations.append("crab-cache-store: missing object_store Adapter dependency")
    else:
        if object_store["uses_default_features"]:
            violations.append("crab-cache-store: object_store must disable default features")
        if object_store["features"]:
            violations.append("crab-cache-store: object_store must stay featureless")

    if normal_dependency(package, "crab-cache-server") is not None:
        violations.append("crab-cache-store: crab-cache-server must not be a normal dependency")
    if dev_dependency(package, "crab-cache-server") is None:
        violations.append("crab-cache-store: cache-server fixture dependency should stay dev-only")

    checks = [
        check_tree_packages(
            root,
            cargo,
            "crab-cache-store no-default build excludes cache server runtime",
            [
                "-p",
                "crab-cache-store",
                "--no-default-features",
                "--edges",
                "normal",
                "--depth",
                "3",
            ],
            forbidden={"crab-cache-server"},
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-cache-store/remote-client keeps cache server runtime out of production",
            [
                "-p",
                "crab-cache-store",
                "--no-default-features",
                "--features",
                "crab-cache-store/remote-client",
                "--edges",
                "normal",
                "--depth",
                "3",
            ],
            required={"reqwest"},
            forbidden={"crab-cache-server"},
        ),
    ]

    if not violations:
        print("ok: crab-cache-store keeps cache/storage Adapter costs explicit")
        return all(checks)

    print("error: crab-cache-store budget drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_metadata_feature_budget(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-metadata")
    violations = check_feature_definitions(
        package,
        {
            "default": [],
            "file-index-reader": [
                "dep:futures-util",
                "dep:object_store",
                "slatedb-cache",
                "dep:tokio",
                "dep:tokio-util",
                "storage",
            ],
            "local-index": ["dep:rusqlite"],
            "remote-index": [
                "dep:futures-util",
                "dep:object_store",
                "slatedb-cache",
                "storage",
            ],
            "slatedb-cache": ["dep:async-trait", "dep:moka", "dep:slatedb"],
            "storage": [
                "dep:base64",
                "dep:crab-storage",
                "dep:futures-util",
                "dep:object_store",
                "dep:tokio",
            ],
        },
    )

    for name in (
        "async-trait",
        "moka",
        "base64",
        "crab-storage",
        "futures-util",
        "object_store",
        "rusqlite",
        "slatedb",
        "tokio",
        "tokio-util",
    ):
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-metadata: {name} must stay optional")

    checks = [
        check_tree_packages(
            root,
            cargo,
            "crab-metadata/slatedb-cache isolates the coalescing memory cache",
            [
                "-p",
                "crab-metadata",
                "--no-default-features",
                "--features",
                "slatedb-cache",
                "--edges",
                "normal",
            ],
            required={"moka", "slatedb"},
            forbidden={"crab-storage", "fastant", "foyer", "rusqlite"},
        ),
        check_tree_packages(
            root,
            cargo,
            "default crab-metadata excludes persistence and SlateDB runtimes",
            ["-p", "crab-metadata", "--edges", "normal", "--depth", "2"],
            forbidden=METADATA_DEFAULT_FORBIDDEN_PACKAGES,
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-metadata/local-index exposes only SQLite index cost",
            [
                "-p",
                "crab-metadata",
                "--features",
                "local-index",
                "--edges",
                "normal",
                "--depth",
                "1",
            ],
            required={"rusqlite"},
            forbidden={"crab-storage", "object_store", "slatedb"},
        ),
    ]

    if not violations:
        print("ok: crab-metadata runtime costs are feature-gated")
        return all(checks)

    print("error: crab-metadata feature budget drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-auth")
    violations: list[str] = []

    for name in ("crab-coordination", "crab-types", "serde", "serde_json", "thiserror", "tracing"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-auth: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-auth: {name} must stay non-optional")

    coordination = normal_dependency(package, "crab-coordination")
    if coordination is not None and coordination["features"]:
        violations.append("crab-auth: crab-coordination dependency must stay payload-only")

    for dependency in package["dependencies"]:
        name = dependency["name"]
        if name in AUTH_MODULE_DIRECT_FORBIDDEN_PACKAGES:
            kind = dependency_kind(dependency)
            if (name == "azure_identity" and kind == "normal" and dependency["optional"]
                    and not dependency.get("uses_default_features", True)
                    and set(dependency["features"]) == set(WORKSPACE_PROVIDER_SDK_DEPENDENCIES[name]["features"])
                    and dependency.get("rename") is None):
                continue
            violations.append(f"crab-auth: {kind}-depends on forbidden package {name}")

    # Restrict the credential SDK to the explicit ARM authentication feature.
    for feature, enabled in package.get("features", {}).items():
        if feature != "azure-management" and any(
            item in {"azure-management", "azure_identity", "dep:azure_identity"}
            or item.startswith(("azure_identity/", "azure_identity?/")) for item in enabled
        ):
            violations.append(f"crab-auth/{feature}: Azure SDK is reserved for ARM authentication")

    for scan_path in AUTH_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            relative = rel(root, candidate)
            for index, line in enumerate(text.splitlines(), start=1):
                patterns = AUTH_MODULE_SOURCE_FORBIDDEN_PATTERNS
                if relative == "crates/crab-auth/src/azure_management.rs" or (
                    relative == "crates/crab-auth/Cargo.toml" and line.split(" = ", 1)[0] in {"azure-management", "azure_identity"}
                ):
                    patterns = patterns - {"azure_identity"}
                if any(pattern in line for pattern in patterns):
                    violations.append(f"{relative}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-auth stays client/shared auth without server or storage policy")
        return True

    print("error: crab-auth client/shared scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_default_budget(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-auth")
    violations = check_feature_definitions(package, {"default": []})
    for name in ("crab-storage", "object_store"):
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-auth: {name} must not be a normal dependency")

    tree_ok = check_tree_packages(
        root,
        cargo,
        "default crab-auth excludes storage, HTTP, and server runtime",
        ["-p", "crab-auth", "--edges", "normal", "--depth", "2"],
        forbidden=AUTH_DEFAULT_FORBIDDEN_PACKAGES,
    )

    if not violations:
        print("ok: crab-auth default stays client/shared and storage-free")
        return tree_ok

    print("error: crab-auth default budget drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_client_feature_budget(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-auth")
    violations = check_feature_definitions(package, AUTH_CLIENT_FEATURE_DEFINITIONS)

    for name in ("reqwest", "sha2", "tokio"):
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-auth: {name} must stay optional")

    for name in AUTH_CLIENT_FEATURE_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-auth: {name} must not be a normal dependency")

    checks = [
        check_tree_packages(
            root,
            cargo,
            f"crab-auth/{feature_name} keeps server and storage runtime out",
            [
                "-p",
                "crab-auth",
                "--features",
                feature_name,
                "--edges",
                "normal",
                "--depth",
                "2",
            ],
            required=required,
            forbidden=AUTH_CLIENT_FEATURE_FORBIDDEN_PACKAGES | {"azure_identity"},
        )
        for feature_name, required in sorted(AUTH_CLIENT_FEATURE_REQUIRED_PACKAGES.items())
    ]
    checks.append(check_tree_packages(
        root, cargo, "crab-auth/azure-management includes only the Azure identity SDK for ARM authentication",
        ["-p", "crab-auth", "--features", "azure-management", "--edges", "normal", "--depth", "2"],
        required={"azure_identity", "reqwest"},
        forbidden=AUTH_CLIENT_FEATURE_FORBIDDEN_PACKAGES | {"azure_mgmt_storage", "azure_storage", "azure_storage_blobs"},
    ))

    if not violations:
        print("ok: crab-auth client feature costs are explicit")
        return all(checks)

    print("error: crab-auth client feature budget drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_xet_owner_imports(metadata: dict) -> bool:
    roots = package_roots(metadata)
    violations: list[str] = []

    for name, root in sorted(roots.items()):
        if name == XET_OWNER_PACKAGE:
            continue
        candidates = [root / "Cargo.toml"]
        candidates.extend(path for path in root.rglob("*.rs") if "target" not in path.parts)
        for path in candidates:
            if not path.is_file():
                continue
            try:
                text = path.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in XET_FORBIDDEN_PATTERNS):
                    violations.append(f"{path}:{index}: {line.strip()}")

    if not violations:
        print("ok: direct xet-core-structures imports stay inside crab-xet")
        return True

    print("error: direct xet-core-structures imports escaped crab-xet:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_storage_provider_identity_helpers(root: Path) -> bool:
    violations: list[str] = []
    config_path = root / "cli/src/core/config.rs"
    config_text = config_path.read_text(encoding="utf-8")

    for helper in STORAGE_PROVIDER_REQUIRED_HELPERS:
        if helper not in config_text:
            violations.append(f"cli/src/core/config.rs: missing StorageProvider helper {helper}")

    for scan_path in STORAGE_PROVIDER_HELPER_SCAN_PATHS:
        path = root / scan_path
        text = path.read_text(encoding="utf-8")
        production_text = text.partition("\n#[cfg(test)]")[0]
        for index, line in enumerate(production_text.splitlines(), start=1):
            if any(pattern in line for pattern in STORAGE_PROVIDER_DIRECT_VARIANT_PATTERNS):
                violations.append(f"{scan_path}:{index}: {line.strip()}")

    if not violations:
        print("ok: CLI StorageProvider identity conversions stay helper-owned")
        return True

    print("error: StorageProvider concrete identity leaked outside helpers:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_cache_server_origin_construction(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in CACHE_SERVER_ORIGIN_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in CACHE_SERVER_ORIGIN_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: cache-server origin construction stays behind crab-storage")
        return True

    print("error: cache-server regained storage-provider construction:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_cache_server_runtime_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-cache-server")
    violations: list[str] = []

    for dependency in package["dependencies"]:
        if dependency["kind"] is not None:
            continue
        name = dependency["name"]
        if name.startswith("crab-") and (
            name not in CACHE_SERVER_ALLOWED_INTERNAL_NORMAL_PACKAGES
        ):
            violations.append(f"crab-cache-server: internal dependency {name} is not admitted")
        if name in {"xet-client", "xet-core-structures", "xet-data", "xet-runtime"}:
            violations.append(
                f"crab-cache-server: direct upstream Xet dependency {name} is not admitted"
            )

    object_store = normal_dependency(package, "object_store")
    if object_store is not None:
        if object_store["features"]:
            violations.append(
                f"crab-cache-server: object_store features must stay empty, got {sorted(object_store['features'])}"
            )
        if object_store["uses_default_features"]:
            violations.append("crab-cache-server: object_store default features must stay disabled")

    crab_cache = normal_dependency(package, "crab-cache")
    if crab_cache is not None and sorted(crab_cache["features"]) != ["active-probe"]:
        violations.append(
            f"crab-cache-server: crab-cache features must stay ['active-probe'], got {sorted(crab_cache['features'])}"
        )

    crab_xet = normal_dependency(package, "crab-xet")
    if crab_xet is not None and crab_xet["features"]:
        violations.append("crab-cache-server: crab-xet dependency must not enable chunker/client features")

    for scan_path in CACHE_SERVER_SCOPE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in CACHE_SERVER_SOURCE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: cache-server runtime stays server-owned")
        return True

    print("error: cache-server runtime scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_store_adapter_scope(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-auth-store")
    violations = check_feature_definitions(package, AUTH_STORE_FEATURE_DEFINITIONS)

    for name in ("crab-auth", "crab-storage", "thiserror"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-auth-store: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-auth-store: {name} must stay non-optional")

    for name in AUTH_STORE_REFRESHING_REQUIRED_PACKAGES:
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-auth-store: {name} must stay optional")

    object_store = normal_dependency(package, "object_store")
    if object_store is None:
        violations.append("crab-auth-store: missing optional object_store refresh dependency")
    else:
        if object_store["uses_default_features"]:
            violations.append("crab-auth-store: object_store must disable default features")
        if object_store["features"]:
            violations.append("crab-auth-store: object_store must stay featureless")

    for name in AUTH_STORE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-auth-store: {name} must not be a normal dependency")

    for scan_path in AUTH_STORE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in AUTH_STORE_SOURCE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    checks = [
        check_tree_packages(
            root,
            cargo,
            "default crab-auth-store stays a narrow auth/storage Adapter",
            ["-p", "crab-auth-store", "--edges", "normal", "--depth", "1"],
            required={"crab-auth", "crab-storage", "thiserror"},
            forbidden=AUTH_STORE_REFRESHING_REQUIRED_PACKAGES
            | AUTH_STORE_DIRECT_FORBIDDEN_PACKAGES,
        ),
        check_tree_packages(
            root,
            cargo,
            "crab-auth-store/refreshing-store exposes only refresh-wrapper cost",
            [
                "-p",
                "crab-auth-store",
                "--features",
                "refreshing-store",
                "--edges",
                "normal",
                "--depth",
                "1",
            ],
            required=AUTH_STORE_REFRESHING_REQUIRED_PACKAGES
            | {"crab-auth", "crab-storage", "thiserror"},
            forbidden=AUTH_STORE_DIRECT_FORBIDDEN_PACKAGES,
        ),
    ]

    if not violations:
        print("ok: crab-auth-store Adapter scope is narrow and feature-gated")
        return all(checks)

    print("error: crab-auth-store Adapter scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_server_runtime_scope(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in AUTH_SERVER_RUNTIME_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in AUTH_SERVER_RUNTIME_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: auth-server runtime stays separate from CLI and provider construction")
        return True

    print("error: auth-server runtime scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_server_pack_filename_validation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in AUTH_SERVER_PACK_FILENAME_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in AUTH_SERVER_PACK_FILENAME_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: validate pack object filenames through crab-git"
                )

    if not violations:
        print("ok: auth-server pack filename validation stays in crab-git")
        return True

    print("error: auth-server pack filename validation drifted out of crab-git:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_server_pack_entry_validation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in AUTH_SERVER_PACK_ENTRY_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in AUTH_SERVER_PACK_ENTRY_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: validate PackManifestEntry through crab-metadata"
                )

    if not violations:
        print("ok: auth-server pack manifest entry validation stays in crab-metadata")
        return True

    print(
        "error: auth-server pack manifest entry validation drifted out of crab-metadata:",
        file=sys.stderr,
    )
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_server_segment_index_validation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in AUTH_SERVER_SEGMENT_INDEX_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in AUTH_SERVER_SEGMENT_INDEX_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: validate segmented metadata through crab-metadata"
                )

    if not violations:
        print("ok: auth-server segmented metadata validation stays in crab-metadata")
        return True

    print(
        "error: auth-server segmented metadata validation drifted out of crab-metadata:",
        file=sys.stderr,
    )
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_server_manifest_payload_validation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in AUTH_SERVER_MANIFEST_PAYLOAD_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in AUTH_SERVER_MANIFEST_PAYLOAD_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: validate manifest payloads through crab-metadata"
                )

    if not violations:
        print("ok: auth-server manifest payload validation stays in crab-metadata")
        return True

    print(
        "error: auth-server manifest payload validation drifted out of crab-metadata:",
        file=sys.stderr,
    )
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_read_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-read")
    violations: list[str] = []

    object_store = normal_dependency(package, "object_store")
    if object_store is None:
        violations.append("crab-read: missing direct object_store Interface dependency")
    else:
        if object_store["uses_default_features"]:
            violations.append("crab-read: object_store must disable default features")
        if object_store["features"]:
            violations.append("crab-read: object_store must stay featureless")

    coordination = normal_dependency(package, "crab-coordination")
    if (coordination is None or not coordination["optional"]
            or coordination["uses_default_features"]
            or set(coordination["features"]) != {"object-store-lock"}):
        violations.append("crab-read: retention must use optional object-store-lock coordination only")
    if "dep:crab-coordination" not in package.get("features", {}).get("hydration", []):
        violations.append("crab-read: coordination must remain hydration-gated")

    for name in READ_MODULE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-read: {name} must not be a normal dependency")

    for scan_path in READ_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            test_module = rust_test_module(candidate)
            test_lines = rust_test_only_lines(text) if candidate.suffix == ".rs" else set()
            for index, line in enumerate(text.splitlines(), start=1):
                if (
                    candidate.suffix == ".rs"
                    and not test_module
                    and index not in test_lines
                    and rel(root, candidate) not in READ_MODULE_CAPTURE_OWNERS
                ):
                    modules = re.findall(r"\bcrab_coordination(?:::([A-Za-z_]\w*))?", line)
                    invalid_module = any(module not in {"read_retention_runtime", "CoordinationError"} for module in modules)
                    owns_capture = re.search(
                        r"\b(?:ReadRetentionLease|ReadRetentionSession|ReadRetentionCapture|GcReadBarrier|GcFenceLease|PushLock|WriteCoordinator)\b"
                        r"|crab_coordination::read_retention_runtime::\*", line,
                    )
                    if invalid_module or owns_capture:
                        violations.append(f"{rel(root, candidate)}:{index}: capture registration and write coordination belong to callers")
                if any(pattern in line for pattern in READ_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-read stays shared read orchestration without CLI/auth/server policy")
        return True

    print("error: crab-read shared read scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_read_replica_candidate_derivation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in READ_REPLICA_CANDIDATE_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        for pattern in READ_REPLICA_CANDIDATE_FORBIDDEN_PATTERNS:
            for match in pattern.finditer(text):
                line = text.count("\n", 0, match.start()) + 1
                violations.append(
                    f"{rel(root, path)}:{line}: derive ReplicaConfig read candidates through crab-read"
                )

    if not violations:
        print("ok: read replica candidates derive ReplicaConfig fields in crab-read")
        return True

    print("error: read replica candidate derivation drifted out of crab-read:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_read_probe_result_construction(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in READ_PROBE_RESULT_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in READ_PROBE_RESULT_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: construct read probe results through crab-read"
                )

    if not violations:
        print("ok: read probe result construction stays in crab-read")
        return True

    print("error: read probe result construction drifted out of crab-read:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_read_fetch_admission_delegation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in READ_FETCH_ADMISSION_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        if "crab_read::validate_fetch_wants_with_manifest" not in text:
            violations.append(
                f"{rel(root, path)}: remote-helper fetch admission must delegate to crab-read"
            )
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in READ_FETCH_ADMISSION_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: fetch admission policy belongs in crab-read"
                )

    if not violations:
        print("ok: remote-helper fetch admission delegates to crab-read")
        return True

    print("error: remote-helper fetch admission ownership drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_read_ref_advertisement_delegation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in READ_REF_ADVERTISEMENT_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        if "crab_read::manifest_ref_advertisement" not in text:
            violations.append(
                f"{rel(root, path)}: remote-helper manifest ref advertisement must delegate to crab-read"
            )
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in READ_REF_ADVERTISEMENT_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: manifest ref advertisement policy belongs in crab-read"
                )

    if not violations:
        print("ok: remote-helper manifest ref advertisement delegates to crab-read")
        return True

    print("error: remote-helper manifest ref advertisement ownership drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_git_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-git")
    violations: list[str] = []

    for name in GIT_MODULE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-git: {name} must not be a normal dependency")

    for relative_path in GIT_DELETED_CLI_OWNER_PATHS:
        if (root / relative_path).exists():
            violations.append(
                f"{relative_path}: Git contract implementation belongs in crab-git"
            )

    for scan_path in GIT_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in GIT_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-git stays low-dependency Git and URL shape logic")
        return True

    print("error: crab-git low-dependency scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_git_push_head_authority(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in GIT_PUSH_HEAD_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            violations.append(f"{scan_path}: push owner source is missing")
            continue
        text = path.read_text(encoding="utf-8")
        if scan_path == "cli/src/git/capsule_push/mod.rs" and (
            "current_branch_is_denied(config, root.head(), &spec.dst)" not in text
        ):
            violations.append(
                f"{rel(root, path)}: current-branch policy must use captured Capsule root HEAD"
            )
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in GIT_PUSH_HEAD_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: push policy must not substitute local HEAD for remote root HEAD"
                )

    if not violations:
        print("ok: push HEAD policy uses Capsule root authority")
        return True

    print("error: push HEAD authority drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_git_tag_peel_delegation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path in GIT_TAG_PEEL_SCAN_PATHS:
        path = root / scan_path
        if not path.is_file():
            violations.append(f"{scan_path}: push owner source is missing")
            continue
        text = path.read_text(encoding="utf-8")
        required = GIT_TAG_PEEL_REQUIRED_DELEGATIONS.get(scan_path)
        if required is not None and required not in text:
            violations.append(f"{rel(root, path)}: annotated tag peeling must delegate to crab-git")
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in GIT_TAG_PEEL_FORBIDDEN_PATTERNS):
                violations.append(
                    f"{rel(root, path)}:{index}: annotated tag object peeling belongs in crab-git"
                )

    if not violations:
        print("ok: push annotated tag peeling delegates to crab-git")
        return True

    print("error: push annotated tag peeling ownership drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_storage_pack_layout_delegation(root: Path) -> bool:
    violations: list[str] = []

    for scan_path, required_patterns in STORAGE_PACK_LAYOUT_REQUIRED_DELEGATIONS.items():
        path = root / scan_path
        if not path.is_file():
            violations.append(f"{scan_path}: pack layout owner source is missing")
            continue
        text = path.read_text(encoding="utf-8")
        for required in required_patterns:
            if required not in text:
                violations.append(
                    f"{rel(root, path)}: pack object layout must retain its delegated owner"
                )
        forbidden = (
            *STORAGE_PACK_LAYOUT_FORBIDDEN_PATTERNS,
            *STORAGE_PACK_LAYOUT_FORBIDDEN_DELEGATIONS.get(scan_path, ()),
        )
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in forbidden):
                violations.append(
                    f"{rel(root, path)}:{index}: pack object layout belongs in crab-storage"
                )

    if not violations:
        print("ok: pack object layout delegates to crab-storage")
        return True

    print("error: pack object layout ownership drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_diff_module_scope(root: Path, cargo: str, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-diff")
    violations: list[str] = []

    for name in ("crab-types", "crab-xet", "serde", "tracing"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-diff: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-diff: {name} must stay non-optional")

    xet_dependency = normal_dependency(package, "crab-xet")
    if xet_dependency is not None and xet_dependency["features"]:
        violations.append("crab-diff: crab-xet dependency must not enable chunker/client features")

    for name in DIFF_MODULE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-diff: {name} must not be a normal dependency")

    for scan_path in DIFF_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in DIFF_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    tree_check = check_tree_packages(
        root,
        cargo,
        "crab-diff avoids Xet chunker/client runtime stacks",
        ["-p", "crab-diff", "--edges", "normal", "--depth", "3"],
        required={"crab-types", "crab-xet"},
        forbidden={"xet-client", "xet-data"},
    )

    if not violations and tree_check:
        print("ok: crab-diff stays pure comparison without runtime or policy deps")
        return True

    print("error: crab-diff pure diff scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_lfs_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-lfs")
    violations: list[str] = []

    for name in ("crab-git", "crab-storage", "object_store", "sha2", "thiserror"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-lfs: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-lfs: {name} must stay non-optional")

    object_store = normal_dependency(package, "object_store")
    if object_store is not None:
        if object_store["uses_default_features"]:
            violations.append("crab-lfs: object_store must disable default features")
        if object_store["features"]:
            violations.append("crab-lfs: object_store must stay featureless")

    for name in LFS_MODULE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-lfs: {name} must not be a normal dependency")

    object_store_rs = root / "crates/crab-lfs/src/object_store/mod.rs"
    if object_store_rs.is_file():
        object_store_text = object_store_rs.read_text(encoding="utf-8")
        if "pub fn object_path_for_prefix(" not in object_store_text:
            violations.append(
                "crates/crab-lfs/src/object_store/mod.rs: LFS layout helper must stay crate-owned"
            )

    for scan_path in LFS_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                # Git LFS owns this documented storage override. Other environment
                # reads and all CLI/provider policy remain forbidden.
                scoped_line = re.sub(r'\benv::var\("GIT_LFS_DIR"\)', "", line)
                if any(pattern in scoped_line for pattern in LFS_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-lfs stays LFS object storage without CLI/provider/server policy")
        return True

    print("error: crab-lfs object-storage scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_storage_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-storage")
    violations: list[str] = []

    for name in ("crab-types", "object_store", "thiserror", "tokio", "tracing"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-storage: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-storage: {name} must stay non-optional")

    object_store = normal_dependency(package, "object_store")
    if object_store is not None:
        if object_store["uses_default_features"]:
            violations.append("crab-storage: object_store must disable default features")
        expected_features = {"aws", "gcp", "azure", "fs"}
        observed_features = set(object_store["features"])
        if observed_features != expected_features:
            violations.append(
                "crab-storage: object_store features must stay "
                f"{sorted(expected_features)}, got {sorted(observed_features)}"
            )

    for name in STORAGE_MODULE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-storage: {name} must not be a normal dependency")

    for scan_path in STORAGE_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            patterns = STORAGE_MODULE_FORBIDDEN_PATTERNS - STORAGE_MODULE_FIXTURE_PATTERNS.get(
                rel(root, candidate), set()
            )
            for index, line in enumerate(text.splitlines(), start=1):
                # A dependency prefix may name a crate family (aws_sdk_*), but
                # embedded words in a test/function name are not imports.
                if any(
                    re.search(r"(?<!\w)" + re.escape(pattern), line)
                    for pattern in patterns
                ):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-storage stays provider construction without cross-domain policy")
        return True

    print("error: crab-storage provider/storage scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_metadata_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-metadata")
    violations: list[str] = []

    for name in ("crab-xet", "serde", "serde_json", "thiserror", "tracing"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-metadata: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-metadata: {name} must stay non-optional")

    xet_dependency = normal_dependency(package, "crab-xet")
    if xet_dependency is not None and xet_dependency["features"]:
        violations.append("crab-metadata: crab-xet dependency must not enable chunker/client features")

    for name in (
        "crab-storage",
        "futures-util",
        "object_store",
        "rusqlite",
        "slatedb",
        "tokio",
    ):
        dependency = normal_dependency(package, name)
        if dependency is None or not dependency["optional"]:
            violations.append(f"crab-metadata: {name} must stay optional")

    object_store = normal_dependency(package, "object_store")
    if object_store is not None:
        if object_store["uses_default_features"]:
            violations.append("crab-metadata: object_store must disable default features")
        if object_store["features"]:
            violations.append("crab-metadata: object_store must stay featureless")

    for name in METADATA_MODULE_DIRECT_FORBIDDEN_PACKAGES:
        if normal_dependency(package, name) is not None:
            violations.append(f"crab-metadata: {name} must not be a normal dependency")

    for scan_path in METADATA_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in METADATA_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-metadata stays metadata-owned without CLI or side-domain policy")
        return True

    print("error: crab-metadata metadata scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_deleted_metadata_reexport_adapters_removed(root: Path) -> bool:
    violations: list[str] = []

    for adapter_path in DELETED_METADATA_REEXPORT_ADAPTER_PATHS:
        if (root / adapter_path).exists():
            violations.append(f"{adapter_path}: remove CLI metadata re-export Adapter")

    metadata_mod_path = root / "cli/src/metadata/mod.rs"
    if metadata_mod_path.is_file():
        metadata_mod_text = metadata_mod_path.read_text(encoding="utf-8")
        if "pub mod file_index_lookup;" in metadata_mod_text:
            violations.append("cli/src/metadata/mod.rs: pub mod file_index_lookup;")

    for scan_path in DELETED_METADATA_REEXPORT_ADAPTER_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix == ".rs" and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            if rel(root, candidate) in DELETED_METADATA_REEXPORT_ADAPTER_PATHS:
                continue
            text = candidate.read_text(encoding="utf-8")
            for index, line in enumerate(text.splitlines(), start=1):
                if any(
                    pattern in line
                    for pattern in DELETED_METADATA_REEXPORT_ADAPTER_FORBIDDEN_PATTERNS
                ):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: deleted CLI metadata re-export Adapters stay removed")
        return True

    print("error: deleted CLI metadata re-export Adapter path regressed:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_workflow_module_scope(root: Path, metadata: dict) -> bool:
    package = package_by_name(metadata, "crab-workflow")
    violations: list[str] = []

    for name in ("crab-types", "serde", "serde_json", "serde_yaml", "thiserror"):
        dependency = normal_dependency(package, name)
        if dependency is None:
            violations.append(f"crab-workflow: missing normal {name} dependency")
        elif dependency["optional"]:
            violations.append(f"crab-workflow: {name} must stay non-optional")

    for dependency in package["dependencies"]:
        if dependency["kind"] is not None:
            continue
        name = dependency["name"]
        if name not in WORKFLOW_MODULE_ALLOWED_NORMAL_PACKAGES:
            violations.append(f"crab-workflow: normal dependency {name} is not admitted")

    for scan_path in WORKFLOW_MODULE_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix in {".rs", ".toml"} and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            try:
                text = candidate.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            for index, line in enumerate(text.splitlines(), start=1):
                if any(pattern in line for pattern in WORKFLOW_MODULE_FORBIDDEN_PATTERNS):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: crab-workflow stays workflow contracts without runtime transport policy")
        return True

    print("error: crab-workflow workflow-contract scope drifted:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_deleted_workflow_reexport_adapters_removed(root: Path) -> bool:
    violations: list[str] = []

    for adapter_path in DELETED_WORKFLOW_REEXPORT_ADAPTER_PATHS:
        if (root / adapter_path).exists():
            violations.append(f"{adapter_path}: remove CLI workflow re-export Adapter")

    workflow_mod_path = root / "cli/src/workflow/mod.rs"
    if workflow_mod_path.is_file():
        workflow_mod_text = workflow_mod_path.read_text(encoding="utf-8")
        for module_name in (
            "template",
            "graph",
            "lockfile",
            "retry",
            "run_state",
            "state",
            "status",
            "yaml",
            "migrate_dvc",
        ):
            module_decl = f"pub mod {module_name};"
            if module_decl in workflow_mod_text:
                violations.append(f"cli/src/workflow/mod.rs: {module_decl}")

    for scan_path in DELETED_WORKFLOW_REEXPORT_ADAPTER_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix == ".rs" and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            if rel(root, candidate) in DELETED_WORKFLOW_REEXPORT_ADAPTER_PATHS:
                continue
            text = candidate.read_text(encoding="utf-8")
            for index, line in enumerate(text.splitlines(), start=1):
                if any(
                    pattern in line
                    for pattern in DELETED_WORKFLOW_REEXPORT_ADAPTER_FORBIDDEN_PATTERNS
                ):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: deleted CLI workflow re-export Adapters stay removed")
        return True

    print("error: deleted CLI workflow re-export Adapter path regressed:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_deleted_auth_provider_reexport_adapters_removed(root: Path) -> bool:
    violations: list[str] = []

    for adapter_path in DELETED_AUTH_PROVIDER_REEXPORT_ADAPTER_PATHS:
        if (root / adapter_path).exists():
            violations.append(f"{adapter_path}: remove CLI auth provider re-export Adapter")

    for scan_path in DELETED_AUTH_PROVIDER_REEXPORT_ADAPTER_SCAN_PATHS:
        path = root / scan_path
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.suffix == ".rs" and "target" not in candidate.parts
            )
        else:
            continue

        for candidate in candidates:
            if rel(root, candidate) in DELETED_AUTH_PROVIDER_REEXPORT_ADAPTER_PATHS:
                continue
            text = candidate.read_text(encoding="utf-8")
            for index, line in enumerate(text.splitlines(), start=1):
                if any(
                    pattern in line
                    for pattern in DELETED_AUTH_PROVIDER_REEXPORT_ADAPTER_FORBIDDEN_PATTERNS
                ):
                    violations.append(f"{rel(root, candidate)}:{index}: {line.strip()}")

    if not violations:
        print("ok: deleted CLI auth provider re-export Adapters stay removed")
        return True

    print("error: deleted CLI auth provider re-export Adapter path regressed:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def check_auth_provider_dispatch_owner(root: Path) -> bool:
    violations: list[str] = []

    for relative_path, required_patterns in AUTH_PROVIDER_DISPATCH_OWNER_REQUIRED_PATTERNS.items():
        path = root / relative_path
        text = path.read_text(encoding="utf-8") if path.exists() else ""
        if not text:
            violations.append(f"{relative_path}: missing auth provider dispatch owner source")
            continue
        for pattern in required_patterns:
            if pattern not in text:
                violations.append(f"{relative_path}: missing {pattern!r}")

    for relative_path, required_patterns in AUTH_PROVIDER_DISPATCH_CALLER_REQUIRED_PATTERNS.items():
        path = root / relative_path
        text = path.read_text(encoding="utf-8") if path.exists() else ""
        if not text:
            violations.append(f"{relative_path}: missing auth provider dispatch caller source")
            continue
        for pattern in required_patterns:
            if pattern not in text:
                violations.append(f"{relative_path}: missing {pattern!r}")
        for index, line in enumerate(text.splitlines(), start=1):
            if any(pattern in line for pattern in AUTH_PROVIDER_DISPATCH_CALLER_FORBIDDEN_PATTERNS):
                violations.append(f"{relative_path}:{index}: {line.strip()}")

    if not violations:
        print("ok: auth provider dispatch stays behind crab-auth")
        return True

    print("error: auth provider dispatch escaped crab-auth:", file=sys.stderr)
    for violation in violations:
        print(f"  {violation}", file=sys.stderr)
    return False


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Validate architecture guardrails for the Crab multi-crate split.",
    )
    parser.add_argument(
        "--cargo",
        default="cargo",
        help="Cargo executable to use for dependency checks.",
    )
    args = parser.parse_args()

    root = repo_root()
    try:
        metadata = cargo_metadata(root, args.cargo)
    except RuntimeError as error:
        print("error: cargo metadata failed:", file=sys.stderr)
        print(error, file=sys.stderr)
        return 1

    checks = [
        check_object_store_features(metadata),
        check_product_crates(metadata),
        check_package_release_policy(metadata),
        check_server_fixture_dependencies(metadata),
        check_cell_runtime_server_boundary(root, metadata),
        check_workspace_dependency_policy(metadata),
        check_workspace_dependency_sources(root, metadata),
        check_workspace_xet_dependency_sources(root, metadata),
        check_workspace_gitoxide_dependency_sources(root, metadata),
        check_workspace_provider_sdk_dependency_sources(root, metadata),
        check_workspace_third_party_dependency_sources(root, metadata),
        check_reverse_dependency_is_self(root, args.cargo, "crab-cli"),
        check_reverse_dependency_is_self(root, args.cargo, "crab-auth-server"),
        check_reverse_dependency_is_self(root, args.cargo, "crab-cache-server"),
        check_xet_owner_imports(metadata),
        check_storage_provider_identity_helpers(root),
        check_cache_server_origin_construction(root),
        check_cache_server_runtime_scope(root, metadata),
        check_auth_store_adapter_scope(root, args.cargo, metadata),
        check_auth_server_runtime_scope(root),
        check_auth_server_pack_filename_validation(root),
        check_auth_server_pack_entry_validation(root),
        check_auth_server_segment_index_validation(root),
        check_auth_server_manifest_payload_validation(root),
        check_read_module_scope(root, metadata),
        check_read_replica_candidate_derivation(root),
        check_read_probe_result_construction(root),
        check_read_fetch_admission_delegation(root),
        check_read_ref_advertisement_delegation(root),
        check_git_module_scope(root, metadata),
        check_git_push_head_authority(root),
        check_git_tag_peel_delegation(root),
        check_storage_pack_layout_delegation(root),
        check_diff_module_scope(root, args.cargo, metadata),
        check_lfs_module_scope(root, metadata),
        check_storage_module_scope(root, metadata),
        check_metadata_module_scope(root, metadata),
        check_deleted_metadata_reexport_adapters_removed(root),
        check_workflow_module_scope(root, metadata),
        check_deleted_workflow_reexport_adapters_removed(root),
        check_xet_module_scope(root, metadata),
        check_xet_feature_budget(root, args.cargo, metadata),
        check_coordination_module_scope(root, metadata),
        check_coordination_feature_budget(root, args.cargo, metadata),
        check_cache_module_scope(root, metadata),
        check_cache_feature_budget(root, args.cargo, metadata),
        check_cache_store_module_scope(root, metadata),
        check_cache_store_budget(root, args.cargo, metadata),
        check_metadata_feature_budget(root, args.cargo, metadata),
        check_auth_module_scope(root, metadata),
        check_deleted_auth_provider_reexport_adapters_removed(root),
        check_auth_provider_dispatch_owner(root),
        check_auth_default_budget(root, args.cargo, metadata),
        check_auth_client_feature_budget(root, args.cargo, metadata),
    ]
    return 0 if all(checks) else 1


if __name__ == "__main__":
    raise SystemExit(main())
