//! Canonical pages for checkpoint catalogs and publication deltas.
use super::object::literal_rows;
use super::*;
use crate::pages::{Kind, PageRef, Rows, Writer};

#[cfg(feature = "storage")]
mod reader;
#[cfg(feature = "storage")]
pub use reader::PointerCatalogLookup;

const MAGIC: &[u8; 8] = b"CRBPCP01";
const TRAILER_BYTES: usize = 12;
const MAX_DESCRIPTOR_BYTES: usize = 4096;
/// Maximum byte length of one encoded pointer catalog.
pub const MAX_CATALOG_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::capsule_protocol) struct Descriptor {
    version: u32,
    body_bytes: u64,
    body_hash: [u8; 32],
    files: Option<PageRef>,
    shards: Option<PageRef>,
    xorbs: Option<PageRef>,
    chunks: Option<PageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    literals: Option<PageRef>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShardRow {
    encoded_size: u64,
    xorbs: Option<PageRef>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct XorbRow {
    encoded_size: u64,
    body_digest: [u8; 32],
    chunks: PageRef,
}

fn json<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|source| MetadataError::PointerCatalogRecord { source })
}

fn from_json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|source| MetadataError::PointerCatalogRecord { source })
}

pub(in crate::capsule_protocol) struct CatalogIndexRow {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub identity: [u8; 32],
}

// Run aggregation retains physical page references but groups immutable values
// by logical content. Page offsets can change without changing a descriptor.
pub(in crate::capsule_protocol) fn index_rows(
    bytes: &[u8],
) -> Result<(u64, [Vec<CatalogIndexRow>; 5])> {
    let catalog = PointerCatalog::decode_delta(bytes)?;
    let descriptor = Descriptor::decode(bytes)?;
    let body = &bytes[..descriptor.body_bytes as usize];
    let mut output = std::array::from_fn(|_| Vec::new());
    let mut visited = BTreeMap::new();
    for (position, (root, kind)) in [
        (descriptor.files.as_ref(), Kind::CatalogFiles),
        (descriptor.shards.as_ref(), Kind::CatalogShards),
        (descriptor.xorbs.as_ref(), Kind::CatalogXorbs),
        (descriptor.chunks.as_ref(), Kind::CatalogChunks),
        (descriptor.literals.as_ref(), Kind::CatalogLiterals),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(root) = root else {
            continue;
        };
        for (key, value) in
            crate::pages::scan(body, root, kind, "pointer catalog pages", &mut visited)?
        {
            let normalized = match kind {
                Kind::CatalogShards => json(
                    catalog
                        .shards
                        .get(&hex(&key)?)
                        .ok_or_else(|| corrupt("indexed shard is absent"))?,
                )?,
                Kind::CatalogXorbs => json(
                    catalog
                        .xorbs
                        .get(&hex(&key)?)
                        .ok_or_else(|| corrupt("indexed xorb is absent"))?,
                )?,
                _ => value.clone(),
            };
            output[position].push(CatalogIndexRow {
                key,
                value,
                identity: semantic_identity(kind, &normalized),
            });
        }
    }
    Ok((descriptor.body_bytes, output))
}

pub(in crate::capsule_protocol) fn semantic_identity(kind: Kind, bytes: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.catalog.value.v1\0");
    hash.update(&[kind as u8]);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

fn tree(writer: &mut Writer, kind: Kind, rows: Rows) -> Result<Option<PageRef>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let root = writer.tree(kind, rows)?;
    if writer.bytes.len() as u64 > MAX_CATALOG_BYTES {
        return Err(contract_error("catalog exceeds its encoded byte bound"));
    }
    Ok(Some(root))
}

pub(super) fn encode(catalog: &PointerCatalog) -> Result<Bytes> {
    encode_version(catalog, 2)
}

pub(in crate::capsule_protocol) fn encode_version(
    catalog: &PointerCatalog,
    version: u32,
) -> Result<Bytes> {
    if !matches!(version, 1 | 2) || (version == 1 && !catalog.literals.is_empty()) {
        return Err(contract_error(
            "catalog version cannot represent literal blobs",
        ));
    }
    admit_catalog_rows(std::slice::from_ref(catalog), MAX_CATALOG_BYTES)?;
    let mut writer = Writer::default();
    let mut chunks = BTreeMap::new();
    let mut xorbs = Vec::new();
    for (xorb_hash, entry) in &catalog.xorbs {
        let xorb_hash = hash(xorb_hash)?;
        let mut rows = Vec::new();
        for (index, chunk) in entry.chunks.iter().enumerate() {
            let index = u32::try_from(index)
                .map_err(|_| contract_error("xorb chunk position exceeds its bound"))?;
            let chunk_hash = hash(&chunk.hash)?;
            let mut value = chunk_hash.to_vec();
            value.extend_from_slice(&chunk.uncompressed_size.to_be_bytes());
            rows.push((index.to_be_bytes().to_vec(), value));
            // Match the original BTreeMap scan: lowest xorb identity wins, then
            // its first occurrence. Repeated chunks retain their full recipe.
            chunks.entry(chunk_hash.to_vec()).or_insert_with(|| {
                let mut value = xorb_hash.to_vec();
                value.extend_from_slice(&index.to_be_bytes());
                value.extend_from_slice(&chunk.uncompressed_size.to_be_bytes());
                value
            });
        }
        let chunks = tree(&mut writer, Kind::CatalogXorbChunks, rows)?
            .ok_or_else(|| contract_error("catalog xorb contains no chunks"))?;
        let row = XorbRow {
            encoded_size: entry.encoded_size,
            body_digest: hash(&entry.body_digest)?,
            chunks,
        };
        xorbs.push((xorb_hash.to_vec(), json(&row)?));
    }
    let xorbs = tree(&mut writer, Kind::CatalogXorbs, xorbs)?;
    let chunks = tree(
        &mut writer,
        Kind::CatalogChunks,
        chunks.into_iter().collect(),
    )?;
    let mut shards = Vec::new();
    for (shard_hash, entry) in &catalog.shards {
        let rows = entry
            .xorb_hashes
            .iter()
            .map(|value| Ok((hash(value)?.to_vec(), Vec::new())))
            .collect::<Result<_>>()?;
        let row = ShardRow {
            encoded_size: entry.encoded_size,
            xorbs: tree(&mut writer, Kind::CatalogShardXorbs, rows)?,
        };
        shards.push((hash(shard_hash)?.to_vec(), json(&row)?));
    }
    let shards = tree(&mut writer, Kind::CatalogShards, shards)?;
    let files = catalog
        .files
        .iter()
        .map(|(file_hash, entry)| {
            let mut value = entry.size.to_be_bytes().to_vec();
            value.extend_from_slice(&hash(&entry.shard_hash)?);
            Ok((hash(file_hash)?.to_vec(), value))
        })
        .collect::<Result<_>>()?;
    let files = tree(&mut writer, Kind::CatalogFiles, files)?;
    let literals = tree(&mut writer, Kind::CatalogLiterals, literal_rows(catalog)?)?;
    let descriptor = Descriptor {
        version,
        body_bytes: writer.bytes.len() as u64,
        body_hash: *blake3::hash(&writer.bytes).as_bytes(),
        files,
        shards,
        xorbs,
        chunks,
        literals,
    };
    let header = json(&descriptor)?;
    if header.len() > MAX_DESCRIPTOR_BYTES {
        return Err(contract_error("catalog descriptor exceeds its byte bound"));
    }
    writer.bytes.extend_from_slice(&header);
    crate::pages::put_u32(&mut writer.bytes, header.len())?;
    writer.bytes.extend_from_slice(MAGIC);
    if writer.bytes.len() as u64 > MAX_CATALOG_BYTES {
        return Err(contract_error("catalog exceeds its encoded byte bound"));
    }
    Ok(writer.bytes.into())
}

pub(super) fn decode(bytes: &[u8]) -> Result<PointerCatalog> {
    let descriptor = Descriptor::decode(bytes)?;
    let body = &bytes[..descriptor.body_bytes as usize];
    if blake3::hash(body).as_bytes() != &descriptor.body_hash {
        return Err(corrupt("catalog page body hash differs"));
    }
    let mut visited = BTreeMap::new();
    let mut scan = |root: Option<&PageRef>, kind| -> Result<Rows> {
        root.map(|root| crate::pages::scan(body, root, kind, "pointer catalog pages", &mut visited))
            .transpose()
            .map(Option::unwrap_or_default)
    };
    let mut catalog = PointerCatalog::new();
    for (key, value) in scan(descriptor.files.as_ref(), Kind::CatalogFiles)? {
        if value.len() != 40 {
            return Err(corrupt("catalog file row has an invalid byte length"));
        }
        let size = u64::from_be_bytes(
            value[..8]
                .try_into()
                .map_err(|_| corrupt("file size is truncated"))?,
        );
        catalog.insert_file(hex(&key)?, FileCatalogEntry::new(size, hex(&value[8..])?))?;
    }
    for (key, value) in scan(descriptor.shards.as_ref(), Kind::CatalogShards)? {
        let row: ShardRow = from_json(&value)?;
        let hashes = scan(row.xorbs.as_ref(), Kind::CatalogShardXorbs)?
            .into_iter()
            .map(|(hash, value)| {
                if !value.is_empty() {
                    return Err(corrupt("shard xorb row has unexpected data"));
                }
                hex(&hash)
            })
            .collect::<Result<_>>()?;
        catalog.insert_shard(hex(&key)?, ShardCatalogEntry::new(row.encoded_size, hashes))?;
    }
    for (key, value) in scan(descriptor.xorbs.as_ref(), Kind::CatalogXorbs)? {
        let row: XorbRow = from_json(&value)?;
        let chunks = scan(Some(&row.chunks), Kind::CatalogXorbChunks)?
            .into_iter()
            .enumerate()
            .map(|(index, (key, value))| {
                if key != (index as u32).to_be_bytes() || value.len() != 36 {
                    return Err(corrupt("xorb chunk row has invalid position or size"));
                }
                let size = u32::from_be_bytes(
                    value[32..]
                        .try_into()
                        .map_err(|_| corrupt("chunk size is truncated"))?,
                );
                Ok(XorbChunkEntry::new(hex(&value[..32])?, size))
            })
            .collect::<Result<_>>()?;
        catalog.insert_xorb(
            hex(&key)?,
            XorbCatalogEntry::new(row.encoded_size, hex(&row.body_digest)?, chunks),
        )?;
    }
    for (key, value) in scan(descriptor.literals.as_ref(), Kind::CatalogLiterals)? {
        catalog.insert_literal(blob_hex(&key)?, literal_size(&value)?)?;
    }
    // Rebuild the reverse chunk index from authenticated xorb order. This also
    // rejects unclaimed bytes, re-signed routing aliases and noncanonical rows.
    if encode_version(&catalog, descriptor.version)?.as_ref() != bytes {
        return Err(corrupt("catalog pages are not canonical"));
    }
    Ok(catalog)
}

impl Descriptor {
    pub(in crate::capsule_protocol) fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < TRAILER_BYTES
            || bytes.len() as u64 > MAX_CATALOG_BYTES
            || bytes.get(bytes.len() - 8..) != Some(MAGIC.as_slice())
        {
            return Err(corrupt("catalog trailer or encoded size is invalid"));
        }
        let end = bytes.len() - TRAILER_BYTES;
        let length = u32::from_le_bytes(
            bytes[end..end + 4]
                .try_into()
                .map_err(|_| corrupt("catalog descriptor length is truncated"))?,
        ) as usize;
        if length == 0 || length > MAX_DESCRIPTOR_BYTES {
            return Err(corrupt("catalog descriptor exceeds its byte bound"));
        }
        let start = end
            .checked_sub(length)
            .ok_or_else(|| corrupt("catalog descriptor span is invalid"))?;
        let descriptor: Self = from_json(&bytes[start..end])?;
        if descriptor.body_bytes != start as u64 {
            return Err(corrupt("catalog body span differs from its descriptor"));
        }
        descriptor.validate(bytes.len() as u64)?;
        Ok(descriptor)
    }

    pub(in crate::capsule_protocol) fn validate(&self, length: u64) -> Result<()> {
        let header = json(self)?;
        if !matches!(self.version, 1 | 2)
            || (self.version == 1 && self.literals.is_some())
            || header.len() > MAX_DESCRIPTOR_BYTES
            || self
                .body_bytes
                .checked_add(header.len() as u64)
                .and_then(|n| n.checked_add(TRAILER_BYTES as u64))
                != Some(length)
            || length > MAX_CATALOG_BYTES
        {
            return Err(corrupt("catalog descriptor version or span is invalid"));
        }
        for (root, kind) in [
            (&self.files, Kind::CatalogFiles),
            (&self.shards, Kind::CatalogShards),
            (&self.xorbs, Kind::CatalogXorbs),
            (&self.chunks, Kind::CatalogChunks),
            (&self.literals, Kind::CatalogLiterals),
        ] {
            if let Some(root) = root {
                root.validate(kind, self.body_bytes)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
