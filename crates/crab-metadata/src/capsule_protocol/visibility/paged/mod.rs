//! Canonical authenticated pages for one capsule visibility delta.
use super::*;
use crate::git_visibility::{
    GIT_VISIBILITY_EDIT_VERSION, MAX_GIT_VISIBILITY_INDEX_BYTES, decode_oid, encode_oid,
};
use crate::pages::{Kind, PageRef, Writer};
use crate::shared_visibility as shared;

const SHARED_LEAF_BYTES: usize = 8 * 1024;
const INLINE_ROOT_BYTES: usize = 4 * 1024;

#[cfg(feature = "storage")]
mod reader;
#[cfg(feature = "storage")]
pub use reader::{CapsuleVisibilityReader, VisibilityChange};

const MAGIC: &[u8; 8] = b"CRBVSD01";
const TRAILER_BYTES: usize = 12;
const MAX_HEADER_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Descriptor {
    version: u32,
    body_bytes: u64,
    body_hash: [u8; 32],
    refs: PageRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<shared::Descriptor>,
}

/// Authenticated scalar edit metadata and opaque added/removed set roots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisibilityEditHeader {
    name: String,
    old_oid: Option<String>,
    new_oid: String,
    replaces: bool,
    added: Option<PageRef>,
    removed: Option<PageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<SharedEdits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inline_added_root: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inline_removed_root: Option<Vec<u8>>,
    /// See [`GitVisibilityEdit::borrows`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    borrows: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedEdits {
    binding: [u8; 32],
    added: Option<shared::SetRoot>,
    removed: Option<shared::SetRoot>,
}

pub(super) fn encode(delta: &CapsuleVisibilityDelta) -> Result<Bytes> {
    let shared = delta.edits.values().any(|edit| {
        edit.added.shared_dictionary().is_some() || edit.removed.shared_dictionary().is_some()
    });
    let compact = delta.edits.len() == 1 && !shared;
    // Singleton routing roots fit inline. Shared and multi-ref edits retain
    // wider directories so point proofs do not repeat unrelated history.
    let mut writer = if compact {
        Writer::with_targets(4 * 1024, 4 * 1024)
    } else {
        Writer::with_targets(SHARED_LEAF_BYTES, 32 * 1024)
    };
    if shared {
        return encode_shared(delta, writer);
    }
    // Admit encoded OID work before allocating row buffers. Ref headers and page
    // directories are checked against the same proof-byte ceiling after encoding.
    let minimum = delta.edits.iter().try_fold(0u64, |total, (_, edit)| {
        let rows = (edit.added.len() as u64).checked_add(edit.removed.len() as u64)?;
        total.checked_add(rows.checked_mul(24)?)
    });
    if minimum.is_none_or(|bytes| bytes > MAX_GIT_VISIBILITY_INDEX_BYTES) {
        return Err(delta_limit());
    }
    let mut refs = BTreeMap::new();
    for (name, edit) in &delta.edits {
        let added = objects(&mut writer, &edit.added)?;
        let removed = objects(&mut writer, &edit.removed)?;
        let (inline_added_root, inline_removed_root) = if compact {
            (
                inline_root(&writer, added.as_ref())?,
                inline_root(&writer, removed.as_ref())?,
            )
        } else {
            (None, None)
        };
        let row = VisibilityEditHeader {
            name: name.clone(),
            old_oid: edit.old_oid.clone(),
            new_oid: edit.new_oid.clone(),
            replaces: edit.replaces,
            added,
            removed,
            shared: None,
            inline_added_root,
            inline_removed_root,
            borrows: edit.borrows,
        };
        let key = blake3::hash(name.as_bytes()).as_bytes().to_vec();
        let value = serde_json::to_vec(&row)
            .map_err(|error| MetadataError::CapsuleVisibilityRecord { source: error })?;
        if refs.insert(key, value).is_some() {
            return Err(contract_error("visibility ref-name hash collision"));
        }
    }
    let refs = writer.tree(Kind::VisibilityRefs, refs.into_iter().collect())?;
    finish(writer, refs, None)
}

fn encode_shared(delta: &CapsuleVisibilityDelta, mut writer: Writer) -> Result<Bytes> {
    let prepared = shared::Prepared::new(
        delta
            .edits
            .values()
            .flat_map(|edit| [&edit.added, &edit.removed]),
    )?;
    let (descriptor, sets) = prepared.encode(&mut writer)?;
    let binding = descriptor.binding()?;
    let mut sets = sets.into_iter();
    let mut refs = BTreeMap::new();
    for (name, edit) in &delta.edits {
        let added = sets
            .next()
            .ok_or_else(|| contract_error("missing prepared added visibility set"))?;
        let removed = sets
            .next()
            .ok_or_else(|| contract_error("missing prepared removed visibility set"))?;
        let row = VisibilityEditHeader {
            name: name.clone(),
            old_oid: edit.old_oid.clone(),
            new_oid: edit.new_oid.clone(),
            replaces: edit.replaces,
            added: None,
            removed: None,
            shared: Some(SharedEdits {
                binding,
                added,
                removed,
            }),
            inline_added_root: None,
            inline_removed_root: None,
            borrows: edit.borrows,
        };
        let key = blake3::hash(name.as_bytes()).as_bytes().to_vec();
        let value = serde_json::to_vec(&row)
            .map_err(|source| MetadataError::CapsuleVisibilityRecord { source })?;
        if refs.insert(key, value).is_some() {
            return Err(contract_error("visibility ref-name hash collision"));
        }
    }
    let refs = writer.tree(Kind::VisibilityRefs, refs.into_iter().collect())?;
    finish(writer, refs, Some(descriptor))
}

fn finish(mut writer: Writer, refs: PageRef, shared: Option<shared::Descriptor>) -> Result<Bytes> {
    let descriptor = Descriptor {
        version: VISIBILITY_DELTA_VERSION,
        body_bytes: writer.bytes.len() as u64,
        body_hash: *blake3::hash(&writer.bytes).as_bytes(),
        refs,
        shared,
    };
    let header = serde_json::to_vec(&descriptor)
        .map_err(|error| MetadataError::CapsuleVisibilityRecord { source: error })?;
    if header.len() > MAX_HEADER_BYTES {
        return Err(contract_error(
            "visibility descriptor exceeds its byte bound",
        ));
    }
    writer.bytes.extend_from_slice(&header);
    crate::pages::put_u32(&mut writer.bytes, header.len())?;
    writer.bytes.extend_from_slice(MAGIC);
    if writer.bytes.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
        return Err(delta_limit());
    }
    Ok(writer.bytes.into())
}

fn delta_limit() -> MetadataError {
    MetadataError::VisibilityProofLimit {
        proof: "Git visibility delta",
        unit: "byte",
        maximum: MAX_GIT_VISIBILITY_INDEX_BYTES,
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<CapsuleVisibilityDelta> {
    let descriptor = Descriptor::decode(bytes)?;
    let body = &bytes[..descriptor.body_bytes as usize];
    if blake3::hash(body).as_bytes() != &descriptor.body_hash {
        return Err(corrupt("visibility page body hash differs"));
    }
    let mut visited = BTreeMap::new();
    let refs = crate::pages::scan(
        body,
        &descriptor.refs,
        Kind::VisibilityRefs,
        "capsule visibility refs",
        &mut visited,
    )?;
    let mut shared_decode = descriptor
        .shared
        .as_ref()
        .map(|shared| shared::Decoded::new(body, shared, &mut visited))
        .transpose()?;
    let mut edits = BTreeMap::new();
    let mut change_bytes = 0u64;
    for (key, value) in refs {
        let row = VisibilityEditHeader::decode(&key, &value, &descriptor)?;
        if let (Some(decoded), Some(shared_descriptor), Some(sets)) =
            (&mut shared_decode, &descriptor.shared, &row.shared)
        {
            let added = decoded.set(body, shared_descriptor, sets.added.as_ref(), &mut visited)?;
            let removed =
                decoded.set(body, shared_descriptor, sets.removed.as_ref(), &mut visited)?;
            let edit = GitVisibilityEdit {
                version: GIT_VISIBILITY_EDIT_VERSION,
                old_oid: row.old_oid,
                new_oid: row.new_oid,
                replaces: row.replaces,
                added,
                removed,
                borrows: row.borrows,
            };
            if edits.insert(row.name, edit).is_some() {
                return Err(corrupt("visibility ref repeats"));
            }
            continue;
        }
        let count = row.added.as_ref().map_or(0, |root| u64::from(root.count))
            + row.removed.as_ref().map_or(0, |root| u64::from(root.count));
        change_bytes = change_bytes
            .checked_add(count * 24)
            .filter(|bytes| *bytes <= MAX_GIT_VISIBILITY_INDEX_BYTES)
            .ok_or_else(|| corrupt("visibility decoded changes exceed their byte bound"))?;
        let mut read_objects = |root: Option<&PageRef>| -> Result<Vec<String>> {
            root.map(|root| {
                crate::pages::scan(
                    body,
                    root,
                    Kind::VisibilityChanges,
                    "capsule visibility objects",
                    &mut visited,
                )
            })
            .transpose()?
            .unwrap_or_default()
            .into_iter()
            .map(|(oid, value)| {
                if !value.is_empty() {
                    return Err(corrupt("visibility object row has unexpected payload"));
                }
                Ok(encode_oid(&oid.try_into().map_err(|_| {
                    corrupt("visibility OID has invalid length")
                })?))
            })
            .collect()
        };
        let added = read_objects(row.added.as_ref())?;
        let removed = read_objects(row.removed.as_ref())?;
        let edit = GitVisibilityEdit {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid: row.old_oid,
            new_oid: row.new_oid,
            replaces: row.replaces,
            added: added.into(),
            removed: removed.into(),
            borrows: row.borrows,
        };
        if edits.insert(row.name, edit).is_some() {
            return Err(corrupt("visibility ref repeats"));
        }
    }
    let delta = CapsuleVisibilityDelta::new(edits).map_err(as_corruption)?;
    // Rebuilding verifies canonical page placement and rejects unclaimed bytes,
    // aliases with conflicting counts, and semantically re-signed malformed data.
    if encode(&delta)?.as_ref() != bytes {
        return Err(corrupt("visibility pages are not canonical"));
    }
    Ok(delta)
}

fn objects(
    writer: &mut Writer,
    oids: &crate::git_visibility::GitVisibilityObjects,
) -> Result<Option<PageRef>> {
    if oids.is_empty() {
        return Ok(None);
    }
    let rows = oids
        .iter()
        .map(|oid| Ok((decode_oid(oid)?.to_vec(), Vec::new())))
        .collect::<Result<Vec<_>>>()?;
    writer.tree(Kind::VisibilityChanges, rows).map(Some)
}

fn inline_root(writer: &Writer, root: Option<&PageRef>) -> Result<Option<Vec<u8>>> {
    let Some(root) =
        root.filter(|root| root.height > 0 && root.bytes as usize <= INLINE_ROOT_BYTES)
    else {
        return Ok(None);
    };
    let start = usize::try_from(root.offset)
        .map_err(|_| contract_error("inline root offset cannot be represented"))?;
    let end = start
        .checked_add(root.bytes as usize)
        .ok_or_else(|| contract_error("inline root span overflows"))?;
    writer
        .bytes
        .get(start..end)
        .map(|bytes| Some(bytes.to_vec()))
        .ok_or_else(|| contract_error("inline root is outside its visibility body"))
}

impl Descriptor {
    fn singleton(&self) -> bool {
        self.shared.is_none() && self.refs.count == 1
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < TRAILER_BYTES
            || bytes.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES
            || &bytes[bytes.len() - MAGIC.len()..] != MAGIC
        {
            return Err(corrupt("visibility page trailer or size is invalid"));
        }
        let end = bytes.len() - TRAILER_BYTES;
        let length = u32::from_le_bytes(
            bytes[end..end + 4]
                .try_into()
                .map_err(|_| corrupt("visibility descriptor length is truncated"))?,
        ) as usize;
        if length == 0 || length > MAX_HEADER_BYTES {
            return Err(corrupt("visibility descriptor length exceeds its bound"));
        }
        let start = end
            .checked_sub(length)
            .ok_or_else(|| corrupt("visibility descriptor range is invalid"))?;
        let descriptor: Self = serde_json::from_slice(&bytes[start..end])
            .map_err(|error| MetadataError::CapsuleVisibilityRecord { source: error })?;
        if descriptor.version != VISIBILITY_DELTA_VERSION || descriptor.body_bytes != start as u64 {
            return Err(corrupt(
                "visibility descriptor version or body span is invalid",
            ));
        }
        descriptor.validate_region(bytes.len() as u64)?;
        Ok(descriptor)
    }

    pub(crate) fn validate_region(&self, length: u64) -> Result<()> {
        let header = serde_json::to_vec(self)
            .map_err(|source| MetadataError::CapsuleVisibilityRecord { source })?;
        if self.version != VISIBILITY_DELTA_VERSION
            || header.len() > MAX_HEADER_BYTES
            || self
                .body_bytes
                .checked_add(header.len() as u64)
                .and_then(|n| n.checked_add(TRAILER_BYTES as u64))
                != Some(length)
            || length > MAX_GIT_VISIBILITY_INDEX_BYTES
        {
            return Err(corrupt(
                "visibility descriptor differs from its section span",
            ));
        }
        if let Some(shared) = &self.shared {
            shared.validate(self.body_bytes)?;
        }
        self.refs.validate(Kind::VisibilityRefs, self.body_bytes)?;
        if self.refs.count as usize > crate::git_visibility::MAX_GIT_VISIBILITY_REFS {
            return Err(corrupt("visibility delta contains too many refs"));
        }
        Ok(())
    }
}

#[cfg(feature = "storage")]
impl VisibilityEditHeader {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Return the prior tip used by the edit.
    pub fn old_oid(&self) -> Option<&str> {
        self.old_oid.as_deref()
    }

    /// Return the tip of another ref whose closure this evidence extends.
    pub(crate) fn borrowed_base(&self) -> Option<&str> {
        self.old_oid().filter(|_| self.borrows)
    }

    /// Whether this evidence names a closure that an edit of `expected_old` can extend.
    pub(crate) fn extends(&self, expected_old: Option<&str>) -> bool {
        crate::git_visibility::extends(expected_old, self.old_oid(), self.borrows)
    }

    /// Return the edit's new tip.
    pub fn new_oid(&self) -> &str {
        &self.new_oid
    }

    /// Whether the added set replaces the prior closure.
    pub fn replaces(&self) -> bool {
        self.replaces
    }

    /// Return the exact authenticated added-set count.
    pub fn added_count(&self) -> u32 {
        self.shared.as_ref().map_or_else(
            || self.added.as_ref().map_or(0, |root| root.count),
            |sets| sets.added.as_ref().map_or(0, |root| root.count),
        )
    }

    /// Return the exact authenticated removed-set count.
    pub fn removed_count(&self) -> u32 {
        self.shared.as_ref().map_or_else(
            || self.removed.as_ref().map_or(0, |root| root.count),
            |sets| sets.removed.as_ref().map_or(0, |root| root.count),
        )
    }
}

impl VisibilityEditHeader {
    fn decode(key: &[u8], bytes: &[u8], descriptor: &Descriptor) -> Result<Self> {
        let row: Self = serde_json::from_slice(bytes)
            .map_err(|error| MetadataError::CapsuleVisibilityRecord { source: error })?;
        if (row.inline_added_root.is_some() || row.inline_removed_root.is_some())
            && !descriptor.singleton()
        {
            return Err(corrupt(
                "inline roots require singleton visibility encoding",
            ));
        }
        if !row.name.starts_with("refs/")
            || !valid_ref_name(&row.name)
            || blake3::hash(row.name.as_bytes()).as_bytes() != key
        {
            return Err(corrupt("visibility ref key differs from its name"));
        }
        if let Some(old) = &row.old_oid {
            decode_oid(old)?;
        }
        decode_oid(&row.new_oid)?;
        if row.borrows && (row.replaces || row.old_oid.is_none()) {
            return Err(corrupt("visibility edit borrows no closure"));
        }
        if let Some(shared_descriptor) = &descriptor.shared {
            let sets = row
                .shared
                .as_ref()
                .ok_or_else(|| corrupt("shared visibility header has no sets"))?;
            if row.added.is_some()
                || row.removed.is_some()
                || sets.binding != shared_descriptor.binding()?
            {
                return Err(corrupt(
                    "shared visibility header has mixed or unbound roots",
                ));
            }
            let count = sets.added.as_ref().map_or(0, |root| u64::from(root.count))
                + sets
                    .removed
                    .as_ref()
                    .map_or(0, |root| u64::from(root.count));
            if count > crate::git_visibility::MAX_GIT_VISIBILITY_OBJECTS
                || (row.replaces && (sets.removed.is_some() || sets.added.is_none()))
            {
                return Err(corrupt("shared visibility edit counts are invalid"));
            }
            for root in [&sets.added, &sets.removed].into_iter().flatten() {
                root.validate(shared_descriptor, descriptor.body_bytes)?;
            }
            return Ok(row);
        }
        if row.shared.is_some() {
            return Err(corrupt("unshared visibility header contains shared roots"));
        }
        let count = row.added.as_ref().map_or(0, |root| u64::from(root.count))
            + row.removed.as_ref().map_or(0, |root| u64::from(root.count));
        if count > crate::git_visibility::MAX_GIT_VISIBILITY_OBJECTS
            || (row.replaces && (row.removed.is_some() || row.added.is_none()))
        {
            return Err(corrupt("visibility edit counts are invalid"));
        }
        for root in [&row.added, &row.removed].into_iter().flatten() {
            root.validate(Kind::VisibilityChanges, descriptor.body_bytes)?;
        }
        for (root, inline) in [
            (&row.added, &row.inline_added_root),
            (&row.removed, &row.inline_removed_root),
        ] {
            if let Some(bytes) = inline {
                let root = root
                    .as_ref()
                    .ok_or_else(|| corrupt("inline visibility root has no reference"))?;
                if root.height == 0
                    || bytes.len() > INLINE_ROOT_BYTES
                    || bytes.len() != root.bytes as usize
                    || *blake3::hash(bytes).as_bytes() != root.hash
                {
                    return Err(corrupt("inline visibility root differs from its reference"));
                }
            }
        }
        Ok(row)
    }
}

#[cfg(test)]
mod tests;
