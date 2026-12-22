//! Optional, non-recursive copies of authenticated predecessor runs.
//! History, visibility, GC and checkpoint membership still use the original pointers.
use super::*;

#[cfg(feature = "storage")]
const MAX_PLAIN: usize = 6 * 1024 * 1024;
const MAX_PACKED: usize = 4 * 1024 * 1024;
#[cfg(feature = "storage")]
const MAX_MEMBERS: usize = 64;

/// Compressed read-ahead for one linked leaf, outside its Git and authorization sections.
pub struct RunBundle(Vec<u8>);

impl RunBundle {
    /// Follow only full, authenticated predecessor pages. The callback is a local
    /// hint, never a reason to fetch missing bytes or trust an unrelated checkout.
    #[cfg(feature = "storage")]
    pub fn collect(
        history: &super::super::RefHistory,
        count: usize,
        mut lookup: impl FnMut(usize, u64) -> Option<Bytes>,
    ) -> Option<Self> {
        let (name, page) = history.0.first_key_value()?;
        if history.0.len() != 1 || count > MAX_MEMBERS || page.is_empty() {
            return None;
        }
        let mut page = page.clone();
        let mut members = Vec::new();
        let mut offset = 0;
        while offset < count && !page.is_empty() {
            let mut previous = None;
            for (index, pointer) in page.iter().enumerate().rev() {
                if offset == count {
                    break;
                }
                offset += 1;
                let Some(bytes) = lookup(offset, pointer.size()) else {
                    continue;
                };
                // For a large run the slot can hold only the authenticated footer.
                // It can locate the previous page but can never supply payload bytes.
                let complete = bytes.len() as u64 == pointer.size();
                if complete && blake3::hash(&bytes).to_hex().as_str() != pointer.hash() {
                    continue;
                }
                if index == 0 && offset < count {
                    let trailer = bytes.len().checked_sub(RUN_TRAILER_BYTES)?;
                    let range = CapsuleRunControl::footer_range(&bytes[trailer..], pointer).ok()?;
                    let mut control = CapsuleRunControl::decode_footer(
                        bytes.slice(
                            bytes
                                .len()
                                .checked_sub((range.end - range.start) as usize)?..,
                        ),
                        pointer,
                    )
                    .ok()?;
                    if control.bundle.is_some() {
                        break;
                    }
                    previous = control.history.0.remove(name);
                }
                if complete {
                    members.push(bytes);
                }
            }
            let Some(next) = previous else { break };
            page = next;
        }
        // Drop the biggest copies first if either the plain or wire budget binds.
        members.sort_unstable_by_key(Bytes::len);
        let mut raw = Vec::new();
        let mut ends = Vec::new();
        for bytes in members {
            if raw.len() + 4 + bytes.len() > MAX_PLAIN {
                break;
            }
            raw.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            raw.extend_from_slice(&bytes);
            ends.push(raw.len());
        }
        while ends.len() >= 3 {
            let packed = zstd::bulk::compress(&raw[..*ends.last()?], 1).ok()?;
            if packed.len() <= MAX_PACKED {
                return Some(Self(packed));
            }
            let target = raw.len().saturating_mul(MAX_PACKED) / packed.len();
            ends.truncate(
                ends.partition_point(|end| *end <= target)
                    .min(ends.len() - 1),
            );
            raw.truncate(ends.last().copied().unwrap_or_default());
        }
        None
    }

    pub(super) fn append(self, metadata: &mut Vec<u8>, origin: u64) -> Result<RunSectionLocation> {
        let offset = checked_run_body_offset(origin, metadata.len())?;
        metadata.extend_from_slice(&self.0);
        Ok(RunSectionLocation {
            offset,
            length: self.0.len() as u64,
            hash: blake3::hash(&self.0).to_hex().to_string(),
        })
    }
}

pub(super) fn validate(footer: &CapsuleRunFooter, offset: u64, limit: u64) -> Result<u64> {
    let Some(range) = &footer.bundle else {
        return Ok(offset);
    };
    if footer.level != 0
        || footer.history.0.len() != 1
        || footer.catalog.is_some()
        || range.length > MAX_PACKED as u64
    {
        return Err(corrupt("invalid capsule bundle descriptor"));
    }
    let end = footer.admission.as_ref().map_or(limit, |a| a.offset);
    validate_body_range(range, offset, end)?;
    Ok(end)
}

pub(super) fn section<'a>(bytes: &'a [u8], range: &RunSectionLocation) -> Result<&'a [u8]> {
    let data = bytes
        .get(range.offset as usize..)
        .and_then(|b| b.get(..range.length as usize))
        .ok_or_else(|| corrupt("truncated capsule bundle"))?;
    if blake3::hash(data).to_hex().as_str() != range.hash {
        return Err(corrupt("capsule bundle hash mismatch"));
    }
    Ok(data)
}

#[cfg(feature = "storage")]
impl CapsuleRunControl {
    pub(in crate::capsule_protocol) async fn retain_bundle(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
    ) -> Result<()> {
        let Some(range) = self.bundle.clone() else {
            return Ok(());
        };
        let store = layout.store();
        if !store.accepts_capsule_bundles() {
            return Ok(());
        }
        let Some(bytes) = store
            .retained_capsule(&layout.capsule_path(&self.hash))
            .await?
        else {
            return Ok(());
        };
        let members = super::super::decode::run(move || {
            let raw = zstd::bulk::decompress(section(&bytes, &range)?, MAX_PLAIN)
                .map_err(|source| MetadataError::Io { source })?;
            let mut members = Vec::new();
            let mut next = Bytes::from(raw);
            while !next.is_empty() {
                let Some((len, body)) = next.split_first_chunk::<4>() else {
                    return Err(corrupt("truncated capsule bundle member"));
                };
                let len = u32::from_be_bytes(*len) as usize;
                if len == 0 || len > body.len() || members.len() == MAX_MEMBERS {
                    return Err(corrupt("invalid capsule bundle member"));
                }
                members.push(next.slice(4..4 + len));
                next = next.slice(4 + len..);
            }
            Ok(members)
        })
        .await?;
        for member in members {
            layout.retain_bundled_capsule(&member)?;
        }
        Ok(())
    }
}
