use std::borrow::Cow;

use crab_xet::hash::MerkleHash;
use serde::{Deserialize, Serialize};

use crate::key::CacheKey;

/// Schema identifier for the cache-service route taxonomy.
pub const CACHE_ROUTE_CONTRACT_SCHEMA: &str = "crab-cache-service.routes.v1";

/// Whether a request path refers to an immutable (content-addressed) or
/// mutable (refs, HEAD, manifests, config, locks) object.
///
/// Shared between the cache service router and the client-side `CachingStore`
/// so both sides agree on what gets cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathClass {
    Immutable,
    Mutable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheObjectKind {
    Xorb,
    Shard,
    Pack,
    PackIndex,
    GeneratedPack,
    RefTransaction,
    Metadata,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheObjectPath<'a> {
    pub repo_path: &'a str,
    pub kind: CacheObjectKind,
    pub identity: Cow<'a, str>,
}

/// Machine-readable path taxonomy shared by cache-service clients and servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheRouteContract {
    pub schema: String,
    pub transport_prefix: String,
    pub immutable: Vec<CacheRoutePattern>,
    pub mutable: Vec<CacheRoutePattern>,
}

/// One route pattern in the cache-service path taxonomy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheRoutePattern {
    pub kind: String,
    pub pattern: String,
}

/// Returns the current cache-service route taxonomy.
pub fn cache_route_contract() -> CacheRouteContract {
    CacheRouteContract {
        schema: CACHE_ROUTE_CONTRACT_SCHEMA.to_string(),
        transport_prefix: "/v1/".to_string(),
        immutable: route_patterns(&[
            ("xorb", ".crab/xorbs/{first-two-hex}/{hash}"),
            ("shard", ".crab/shards/{first-two-hex}/{hash}"),
            ("pack", "{repo}/packs/pack-{id}.pack"),
            ("pack_index", "{repo}/packs/pack-{id}.idx"),
            (
                "generated_pack",
                "{repo}/generated-packs/v1/artifacts/{first-two-hex}/{hash}.pack",
            ),
            (
                "generated_pack",
                "{repo}/generated-packs/v1/requests/{first-two-hex}/{hash}.json",
            ),
            (
                "ref_transaction",
                "{repo}/refs/journal/transactions/{hash}.json",
            ),
            ("metadata", "{repo}/file_index_db/compacted/*.sst"),
            ("metadata", "{repo}/file_index_db/manifest/*.manifest"),
            ("metadata", "{repo}/file_index_db/wal/*.sst"),
            ("metadata", "{repo}/file_index_db/compactions/*.compactions"),
            ("metadata", ".crab/chunk_index_db/compacted/*.sst"),
            ("metadata", ".crab/chunk_index_db/manifest/*.manifest"),
            ("metadata", ".crab/chunk_index_db/wal/*.sst"),
            ("metadata", ".crab/chunk_index_db/compactions/*.compactions"),
        ]),
        mutable: route_patterns(&[
            ("control", "{repo}/refs/heads/*"),
            ("control", "{repo}/HEAD"),
            ("control", "{repo}/locks/*"),
            ("control", "{repo}/packs/pack-{id}.meta"),
            ("control", "{repo}/manifests/*"),
            ("control", "{repo}/pack-list"),
            ("control", "{repo}/shard-list"),
            ("control", ".crab/ref-registry/*"),
            ("metadata", "{repo}/file_index_db/manifest/current"),
            ("metadata", ".crab/chunk_index_db/manifest/current"),
        ]),
    }
}

/// Returns true when a remote route taxonomy matches this build exactly.
pub fn cache_route_contract_matches_current(contract: &CacheRouteContract) -> bool {
    contract == &cache_route_contract()
}

fn route_patterns(patterns: &[(&str, &str)]) -> Vec<CacheRoutePattern> {
    patterns
        .iter()
        .map(|(kind, pattern)| CacheRoutePattern {
            kind: (*kind).to_string(),
            pattern: (*pattern).to_string(),
        })
        .collect()
}

/// Classify a URL path as immutable (cacheable) or mutable (never cached).
///
/// Immutable paths are canonical object keys under the optional `/v1/`
/// cache-service route prefix: `.crab/xorbs/`, `.crab/shards/`, repo
/// `packs/`, generated response packs, or versioned SlateDB metadata objects.
/// Everything else —
/// refs, HEAD, config, locks, embedded noncanonical paths, and unversioned
/// metadata discovery — is mutable.
pub fn classify_path(path: &str) -> PathClass {
    if parse_cache_object_path(path).is_some() {
        PathClass::Immutable
    } else {
        PathClass::Mutable
    }
}

pub fn parse_cache_object_path(path: &str) -> Option<CacheObjectPath<'_>> {
    let path = normalize_transport_path(path);
    parse_global_crab_object(path)
        .or_else(|| parse_pack_object(path))
        .or_else(|| parse_generated_pack_object(path))
        .or_else(|| parse_ref_transaction(path))
        .or_else(|| parse_versioned_metadb_object(path))
}

/// Map a cache-service object path to the local disk cache key, when supported.
///
/// Pack and metadata routes are immutable cache-service objects, but the local
/// disk cache stores only xorbs, shards, and ref transactions with native
/// content identities.
#[must_use]
pub fn cache_key_for_path(path: &str) -> Option<CacheKey> {
    let parsed = parse_cache_object_path(path)?;
    match parsed.kind {
        CacheObjectKind::Xorb => Some(CacheKey::Xorb(
            MerkleHash::from_hex(parsed.identity.as_ref()).ok()?,
        )),
        CacheObjectKind::Shard => Some(CacheKey::Shard(
            MerkleHash::from_hex(parsed.identity.as_ref()).ok()?,
        )),
        CacheObjectKind::RefTransaction => Some(CacheKey::RefTransaction(
            blake3::Hash::from_hex(parsed.identity.as_ref()).ok()?,
        )),
        CacheObjectKind::Pack
        | CacheObjectKind::PackIndex
        | CacheObjectKind::GeneratedPack
        | CacheObjectKind::Metadata => None,
    }
}

pub fn parse_mutable_repo_path(path: &str) -> Option<&str> {
    let path = path.trim();
    let path = normalize_transport_path(path).trim_matches('/');
    if parse_cache_object_path(path).is_some() {
        return None;
    }
    if path == ".crab/ref-registry" || path.starts_with(".crab/ref-registry/") {
        return Some(".crab");
    }

    for marker in [
        "/locks/",
        "/refs/",
        "/packs/",
        "/generated-packs/",
        "/manifests/",
        "/file_index_db/",
        "/chunk_index_db/",
    ] {
        if let Some(index) = path.find(marker) {
            return Some(&path[..index]);
        }
    }

    for suffix in [
        "/HEAD",
        "/manifest",
        "/pack-list",
        "/shard-list",
        "/ref-registry",
    ] {
        if let Some(repo_path) = path.strip_suffix(suffix) {
            return Some(repo_path);
        }
    }

    None
}

fn parse_generated_pack_object(path: &str) -> Option<CacheObjectPath<'_>> {
    let marker = "/generated-packs/v1/";
    let marker_position = path.find(marker)?;
    let repo_path = &path[..marker_position];
    let suffix = &path[marker_position + marker.len()..];
    let (kind, extension) = if let Some(suffix) = suffix.strip_prefix("artifacts/") {
        (suffix, ".pack")
    } else {
        (suffix.strip_prefix("requests/")?, ".json")
    };
    let mut parts = kind.split('/');
    let partition = parts.next()?;
    let filename = parts.next()?;
    if repo_path.is_empty() || parts.next().is_some() {
        return None;
    }
    let hash = filename.strip_suffix(extension)?;
    if !is_hash_hex(hash) || partition != hash.get(..2)? {
        return None;
    }
    Some(CacheObjectPath {
        repo_path,
        kind: CacheObjectKind::GeneratedPack,
        identity: Cow::Owned(blake3::hash(path.as_bytes()).to_hex().to_string()),
    })
}

fn parse_ref_transaction(path: &str) -> Option<CacheObjectPath<'_>> {
    let marker = "/refs/journal/transactions/";
    let marker_position = path.find(marker)?;
    let repo_path = &path[..marker_position];
    let filename = &path[marker_position + marker.len()..];
    if repo_path.is_empty() || filename.contains('/') {
        return None;
    }
    let identity = filename.strip_suffix(".json")?;
    if !is_hash_hex(identity) {
        return None;
    }
    Some(CacheObjectPath {
        repo_path,
        kind: CacheObjectKind::RefTransaction,
        identity: Cow::Borrowed(identity),
    })
}

pub(crate) fn normalize_transport_path(path: &str) -> &str {
    let Some(path) = path.strip_prefix('/') else {
        return path;
    };
    path.strip_prefix("v1/").unwrap_or(path)
}

fn parse_global_crab_object(path: &str) -> Option<CacheObjectPath<'_>> {
    let after_global = path.strip_prefix(".crab/")?;
    let mut parts = after_global.split('/');
    let type_str = parts.next()?;
    let partition = parts.next()?;
    let hash = parts.next()?;
    if parts.next().is_some()
        || !is_hash_hex(hash)
        || partition != hash.get(..2)?
        || !partition
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return None;
    }
    let kind = match type_str {
        "xorbs" => CacheObjectKind::Xorb,
        "shards" => CacheObjectKind::Shard,
        _ => return None,
    };
    Some(CacheObjectPath {
        repo_path: ".crab",
        kind,
        identity: Cow::Borrowed(hash),
    })
}

fn parse_pack_object(path: &str) -> Option<CacheObjectPath<'_>> {
    let packs_pos = path.find("/packs/")?;
    let repo_path = &path[..packs_pos];
    let filename = &path[packs_pos + 7..];
    if repo_path.is_empty() || filename.is_empty() || filename.contains('/') {
        return None;
    }

    let (kind, identity) = if let Some(sha) = filename.strip_suffix(".pack") {
        (CacheObjectKind::Pack, sha)
    } else {
        let sha = filename.strip_suffix(".idx")?;
        (CacheObjectKind::PackIndex, sha)
    };
    if identity.is_empty() {
        return None;
    }

    Some(CacheObjectPath {
        repo_path,
        kind,
        identity: Cow::Borrowed(identity),
    })
}

fn parse_versioned_metadb_object(path: &str) -> Option<CacheObjectPath<'_>> {
    for db_name in ["file_index_db", "chunk_index_db"] {
        let db = format!("/{db_name}/");
        let Some(db_start) = path.find(&db) else {
            continue;
        };
        let repo_path = &path[..db_start];
        let suffix = &path[db_start + db.len()..];
        if repo_path.is_empty() || !is_versioned_metadb_suffix(suffix) {
            return None;
        }
        return Some(CacheObjectPath {
            repo_path,
            kind: CacheObjectKind::Metadata,
            identity: Cow::Owned(blake3::hash(path.as_bytes()).to_hex().to_string()),
        });
    }
    None
}

fn is_versioned_metadb_suffix(suffix: &str) -> bool {
    (suffix.starts_with("wal/") && has_extension(suffix, "sst"))
        || (suffix.starts_with("compacted/") && has_extension(suffix, "sst"))
        || (suffix.starts_with("manifest/") && has_extension(suffix, "manifest"))
        || (suffix.starts_with("compactions/") && has_extension(suffix, "compactions"))
}

fn has_extension(path: &str, extension: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(extension))
}

fn is_hash_hex(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

#[cfg(test)]
#[path = "path_class_tests.rs"]
mod tests;
