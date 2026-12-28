use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(any(feature = "storage", test))]
use std::sync::Arc;

use super::PathStateLayerPages;
use super::{
    MAX_AUTHOR_BYTES, MAX_MESSAGE_BYTES, MAX_PATH_BYTES, PathStateLayer, Result, corruption,
};
#[cfg(any(feature = "storage", test))]
use super::{PathStateLayerRef, PathStateNode, PathStateNodeRef, PathStateRecord, corrupt_at};
#[cfg(any(feature = "storage", test))]
use crate::pages::Input;
use crate::pages::{self as paged, Kind, Writer};

pub(super) struct EncodedLayer {
    pub(super) bytes: Vec<u8>,
    pub(super) pages: PathStateLayerPages,
    pub(super) decoded_bytes: u64,
}

pub(super) fn encode_layer(layer: &PathStateLayer) -> Result<EncodedLayer> {
    let mut ordered_names = layer
        .nodes
        .iter()
        .flat_map(|node| node.children.keys().map(AsRef::as_ref))
        .collect::<HashSet<&[u8]>>()
        .into_iter()
        .collect::<Vec<_>>();
    ordered_names.sort_unstable();
    let mut names = HashMap::with_capacity(ordered_names.len());
    let mut name_rows = BTreeMap::new();
    for (index, name) in ordered_names.into_iter().enumerate() {
        validate_name(name)?;
        let ordinal =
            u32::try_from(index).map_err(|_| corruption("component ordinal overflows"))?;
        names.insert(name, ordinal);
        let mut value = ordinal.to_le_bytes().to_vec();
        value.extend_from_slice(name);
        if name_rows
            .insert(blake3::hash(name).as_bytes().to_vec(), value)
            .is_some()
        {
            return Err(corruption("component identities collide"));
        }
    }
    let mut writer = Writer::for_browse()?;
    let names_root = if name_rows.is_empty() {
        None
    } else {
        Some(writer.tree(Kind::Names, name_rows.into_iter().collect())?)
    };
    let mut nodes = Vec::new();
    for (index, node) in layer.nodes.iter().enumerate() {
        let mut value = node.value.unwrap_or(u32::MAX).to_le_bytes().to_vec();
        value.extend_from_slice(&node.reset.unwrap_or(u32::MAX).to_le_bytes());
        if node.children.is_empty() {
            value.push(0);
        } else {
            value.push(1);
            // Each change below a wide directory copies its whole child map,
            // so stream fixed-width rows instead of allocating two per child.
            let rows = node.children.iter().map(|(name, child)| {
                let ordinal = names
                    .get(name.as_ref())
                    .ok_or_else(|| corruption("missing component ordinal"))?;
                let mut reference = [0; 8];
                reference[..4].copy_from_slice(&child.layer.to_le_bytes());
                reference[4..].copy_from_slice(&child.index.to_le_bytes());
                Ok((ordinal.to_be_bytes(), reference))
            });
            let root = writer.tree_from_iter(Kind::Children, rows)?;
            paged::encode_ref(&mut value, &root);
        }
        let key = u32::try_from(index)
            .map_err(|_| corruption("node ordinal overflows"))?
            .to_be_bytes()
            .to_vec();
        nodes.push((key, value));
    }
    let nodes_root = writer.tree(Kind::Nodes, nodes)?;
    let records = layer
        .records
        .iter()
        .enumerate()
        .map(|(index, record)| {
            if record.author.len() > MAX_AUTHOR_BYTES || record.message.len() > MAX_MESSAGE_BYTES {
                return Err(corruption("commit summary exceeds its limits"));
            }
            let mut value = record.oid.to_vec();
            value.extend_from_slice(&record.first_parent.unwrap_or(u32::MAX).to_le_bytes());
            value.extend_from_slice(&record.author_seconds.to_le_bytes());
            paged::put_u32(&mut value, record.author.len())?;
            paged::put_u32(&mut value, record.message.len())?;
            value.extend_from_slice(&record.root.layer.to_le_bytes());
            value.extend_from_slice(&record.root.index.to_le_bytes());
            value.extend_from_slice(&record.author);
            value.extend_from_slice(&record.message);
            let key = u32::try_from(index)
                .map_err(|_| corruption("record ordinal overflows"))?
                .to_be_bytes()
                .to_vec();
            Ok((key, value))
        })
        .collect::<Result<Vec<_>>>()?;
    let records_root = writer.tree(Kind::Records, records)?;
    Ok(EncodedLayer {
        decoded_bytes: writer.decoded_bytes(),
        bytes: writer.bytes,
        pages: PathStateLayerPages {
            records: records_root,
            nodes: nodes_root,
            names: names_root,
        },
    })
}

fn validate_name(name: &[u8]) -> Result<()> {
    if name.is_empty() || name.len() > MAX_PATH_BYTES || name.contains(&0) || name.contains(&b'/') {
        return Err(corruption("invalid path-state component"));
    }
    Ok(())
}

#[cfg(any(feature = "storage", test))]
pub(super) fn decode_layer(
    bytes: &[u8],
    reference: &PathStateLayerRef,
    path: &str,
    audit: &mut paged::PageAudit,
) -> Result<PathStateLayer> {
    if bytes.len() as u64 != reference.bytes
        || blake3::hash(bytes).to_hex().as_str() != reference.hash
    {
        return corrupt_at(path, "layer content identity mismatch");
    }
    let names = match &reference.pages.names {
        Some(root) => decode_names(audit.scan(bytes, root, Kind::Names, path)?, path)?,
        None => Vec::new(),
    };
    let records = audit
        .scan(bytes, &reference.pages.records, Kind::Records, path)?
        .into_iter()
        .map(|(_, value)| decode_record(&value, path))
        .collect::<Result<Vec<_>>>()?;
    let mut used = vec![false; names.len()];
    let mut nodes = Vec::new();
    for (_, value) in audit.scan(bytes, &reference.pages.nodes, Kind::Nodes, path)? {
        let (value, reset, root) = decode_node(&value, reference.bytes, path)?;
        let rows = match root {
            Some(root) => audit.scan(bytes, &root, Kind::Children, path)?,
            None => Vec::new(),
        };
        // See `freeze_node` on why this collects.
        let children = rows
            .iter()
            .map(|(key, value)| {
                let (ordinal, name, child) = decode_named_child(key, value, &names, path)?;
                used[ordinal] = true;
                Ok((name, child))
            })
            .collect::<Result<_>>()?;
        nodes.push(PathStateNode {
            value,
            reset,
            children,
        });
    }
    if used.contains(&false) {
        return corrupt_at(path, "unused path-state component");
    }
    if records.len() != reference.commit_count as usize
        || nodes.len() != reference.node_count as usize
    {
        return corrupt_at(path, "layer count does not match its descriptor");
    }
    audit.finish_layer(reference.bytes, path)?;
    Ok(PathStateLayer {
        base_ordinal: reference.base_ordinal,
        records,
        nodes,
    })
}

#[cfg(any(feature = "storage", test))]
pub(super) fn decode_record(bytes: &[u8], path: &str) -> Result<PathStateRecord> {
    let mut input = Input::new(bytes, path);
    let oid = input.array()?;
    let first_parent = optional(input.u32()?);
    let author_seconds = i64::from_le_bytes(input.array()?);
    let author_len = input.u32()? as usize;
    let message_len = input.u32()? as usize;
    let root = PathStateNodeRef {
        layer: input.u32()?,
        index: input.u32()?,
    };
    if author_len > MAX_AUTHOR_BYTES || message_len > MAX_MESSAGE_BYTES {
        return corrupt_at(path, "summary exceeds its byte limit");
    }
    let author = input.take(author_len)?.to_vec();
    let message = input.take(message_len)?.to_vec();
    input.finish()?;
    Ok(PathStateRecord {
        oid,
        first_parent,
        author_seconds,
        author,
        message,
        root,
    })
}

#[cfg(any(feature = "storage", test))]
pub(super) fn decode_node(
    bytes: &[u8],
    source_bytes: u64,
    path: &str,
) -> Result<(Option<u32>, Option<u32>, Option<paged::PageRef>)> {
    let mut input = Input::new(bytes, path);
    let value = optional(input.u32()?);
    let reset = optional(input.u32()?);
    let children = match input.array::<1>()?[0] {
        0 => None,
        1 => {
            let root = paged::decode_ref(&mut input, Kind::Children)?;
            root.validate(Kind::Children, source_bytes)?;
            if root.count as usize > super::MAX_CHILDREN_PER_NODE {
                return corrupt_at(path, "node has too many children");
            }
            Some(root)
        }
        _ => return corrupt_at(path, "invalid child-root tag"),
    };
    input.finish()?;
    Ok((value, reset, children))
}

#[cfg(any(feature = "storage", test))]
pub(super) fn decode_name<'a>(key: &[u8], bytes: &'a [u8], path: &str) -> Result<(u32, &'a [u8])> {
    let mut input = Input::new(bytes, path);
    let ordinal = input.u32()?;
    let name = input.take(input.remaining())?;
    validate_name(name)?;
    if blake3::hash(name).as_bytes().as_slice() != key {
        return corrupt_at(path, "component identity mismatch");
    }
    Ok((ordinal, name))
}

/// Order the rows of a component directory by the ordinals that child maps use.
#[cfg(any(feature = "storage", test))]
pub(super) fn decode_names(rows: paged::Rows, path: &str) -> Result<Vec<Arc<[u8]>>> {
    let mut ordered = BTreeMap::new();
    for (key, value) in rows {
        let (ordinal, name) = decode_name(&key, &value, path)?;
        if ordered.insert(ordinal, Arc::<[u8]>::from(name)).is_some() {
            return corrupt_at(path, "duplicate component ordinal");
        }
    }
    let mut names = Vec::<Arc<[u8]>>::with_capacity(ordered.len());
    for (index, (ordinal, name)) in ordered.into_iter().enumerate() {
        if ordinal as usize != index || names.last().is_some_and(|previous| *previous >= name) {
            return corrupt_at(path, "component ordinals are incomplete or unordered");
        }
        names.push(name);
    }
    Ok(names)
}

/// Decode one row of a child map with the component that its key names.
#[cfg(any(feature = "storage", test))]
pub(super) fn decode_named_child(
    key: &[u8],
    bytes: &[u8],
    names: &[Arc<[u8]>],
    path: &str,
) -> Result<(usize, Arc<[u8]>, PathStateNodeRef)> {
    let ordinal = u32::from_be_bytes(
        key.try_into()
            .map_err(|_| corruption("invalid component key"))?,
    ) as usize;
    let name = names
        .get(ordinal)
        .ok_or_else(|| corruption("component ordinal is out of bounds"))?;
    Ok((ordinal, Arc::clone(name), decode_child(bytes, path)?))
}

#[cfg(any(feature = "storage", test))]
pub(super) fn decode_child(bytes: &[u8], path: &str) -> Result<PathStateNodeRef> {
    let mut input = Input::new(bytes, path);
    let child = PathStateNodeRef {
        layer: input.u32()?,
        index: input.u32()?,
    };
    input.finish()?;
    Ok(child)
}

#[cfg(any(feature = "storage", test))]
fn optional(value: u32) -> Option<u32> {
    (value != u32::MAX).then_some(value)
}

#[cfg(test)]
#[path = "codec_tests.rs"]
mod tests;
