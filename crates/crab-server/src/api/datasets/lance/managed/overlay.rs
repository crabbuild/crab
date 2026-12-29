//! Serve ranges from the sealed append only. The reader never sees storage keys.
use std::{collections::HashMap, ops::Range};

use super::*;
use crate::cells::repository::lance::Part;

pub(in crate::api::datasets::lance) struct Overlay<'a> {
    entry: &'a Entry,
    cache: HashMap<usize, Bytes>,
}

impl<'a> Overlay<'a> {
    pub(in crate::api::datasets::lance) fn new(entry: &'a Entry) -> Self {
        Self {
            entry,
            cache: HashMap::new(),
        }
    }

    fn file(&self, key: &str) -> Option<(usize, &[Part])> {
        let path = key.strip_prefix("table/")?;
        let mut index = 0;
        for (name, parts) in &self.entry.plan.files {
            if name == path {
                return Some((index, parts));
            }
            index += parts.len();
        }
        None
    }

    pub(in crate::api::datasets::lance) fn size(&self, key: &str) -> Option<u64> {
        Some(self.file(key)?.1.iter().map(|p| p.bytes as u64).sum())
    }

    pub(in crate::api::datasets::lance) async fn range(
        &mut self,
        repo: &Repository,
        key: &str,
        range: Range<u64>,
        remaining: &mut u64,
    ) -> Result<Vec<u8>, Problem> {
        let first = self.file(key).ok_or(Error::Invalid)?.0;
        let mut bytes = Vec::new();
        let mut start = range.start as usize;
        let end = range.end as usize;
        while start < end {
            let index = first + start / PART_BYTES;
            let part = self.entry.plan.parts().nth(index).ok_or(Error::Invalid)?;
            if let std::collections::hash_map::Entry::Vacant(slot) = self.cache.entry(index) {
                // Charge the full verified part on a miss, even for one byte.
                *remaining = remaining
                    .checked_sub(part.bytes as u64)
                    .ok_or(Problem::Budget)?;
                let path = repo.layout.repo_path(&self.entry.object(index));
                let (body, _) = repo
                    .store
                    .get_with_etag_bounded(&path, part.bytes as u64)
                    .await
                    .map_err(Error::from)?;
                slot.insert(verify(body, part).await?);
            }
            let body = self.cache.get(&index).ok_or(Error::Invalid)?;
            let offset = start % PART_BYTES;
            let length = (end - start).min(body.len().checked_sub(offset).ok_or(Error::Invalid)?);
            if length == 0 {
                return Err(Error::Invalid.into());
            }
            bytes.extend_from_slice(&body[offset..offset + length]);
            start += length;
        }
        Ok(bytes)
    }
}

pub(super) async fn verify(bytes: Bytes, part: &Part) -> Result<Bytes, Problem> {
    if bytes.len() != part.bytes {
        return Err(input("Wrong Lance part length"));
    }
    let (bytes, hash) = tokio::task::spawn_blocking(move || {
        let hash = format!("{:x}", Sha256::digest(&bytes));
        (bytes, hash)
    })
    .await
    .map_err(Error::from)?;
    if hash != part.sha256 {
        return Err(input("Wrong Lance part checksum"));
    }
    Ok(bytes)
}
