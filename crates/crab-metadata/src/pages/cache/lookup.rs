//! Exact adjacent-page transfers for one admitted lookup wave.
use super::*;
use futures_util::{StreamExt, TryStreamExt};

/// Neighbouring pages that share a read, each with what its caller wants from it.
pub(super) struct Group<T> {
    range: std::ops::Range<u64>,
    pages: Vec<(PageRef, T)>,
}

impl<T> Group<T> {
    pub(super) fn new(reference: PageRef, wanted: T) -> Self {
        Self {
            range: reference.offset..reference.offset + u64::from(reference.bytes),
            pages: vec![(reference, wanted)],
        }
    }

    /// Whether `reference` comes at most `gap` bytes behind these pages and a read of
    /// `maximum` bytes has room for it too.
    pub(super) fn leads_to(&self, reference: &PageRef, gap: u64, maximum: u64) -> bool {
        let starts = self.range.end..=self.range.end + gap;
        let end = reference.offset + u64::from(reference.bytes);
        starts.contains(&reference.offset) && end - self.range.start <= maximum
    }

    pub(super) fn push(&mut self, reference: PageRef, wanted: T) {
        self.range.end = reference.offset + u64::from(reference.bytes);
        self.pages.push((reference, wanted));
    }
}

impl PageCache {
    #[expect(
        clippy::too_many_arguments,
        reason = "page lookup binds routing, origin and caller-owned aggregate admission"
    )]
    pub(crate) async fn lookup(
        &self,
        store: &Store,
        path: &object_store::path::Path,
        layer: usize,
        source: std::ops::Range<u64>,
        root: &PageRef,
        kind: Kind,
        keys: &[Vec<u8>],
        work: &mut PageWork,
    ) -> Result<Vec<Option<Vec<u8>>>> {
        let source_bytes = source
            .end
            .checked_sub(source.start)
            .ok_or_else(|| corruption("invalid page source range"))?;
        if keys.iter().any(|key| key.len() != kind.key_bytes()) {
            return Err(corruption("invalid lookup key"));
        }
        let mut results = vec![None; keys.len()];
        if keys.is_empty() {
            return Ok(results);
        }
        let mut pending = vec![(root.clone(), (0..keys.len()).collect::<Vec<_>>())];
        while !pending.is_empty() {
            for (reference, _) in &pending {
                reference.validate(kind, source_bytes)?;
                self.admit(work, layer, source.start + reference.offset, reference)?;
            }
            // Charge the entire wave before starting I/O, including warm pages.
            let mut pages = Vec::new();
            let mut cold = Vec::new();
            for (reference, positions) in std::mem::take(&mut pending) {
                let key = (layer, source.start + reference.offset);
                match self
                    .warm_page(store, path, key, source_bytes, &reference, kind)
                    .await?
                {
                    Some(page) => pages.push((page, positions)),
                    None => cold.push((reference, positions)),
                }
            }
            cold.sort_unstable_by_key(|(reference, _)| reference.offset);
            let mut groups: Vec<Group<Vec<usize>>> = Vec::new();
            for (reference, positions) in cold {
                match groups.last_mut() {
                    Some(group) if group.leads_to(&reference, 0, READ_AHEAD_BYTES) => {
                        group.push(reference, positions);
                    }
                    _ => groups.push(Group::new(reference, positions)),
                }
            }
            if !groups.is_empty() {
                let fetched = futures_util::stream::iter(groups)
                    .map(|group| {
                        self.fetch_pages(store, path, layer, source.clone(), kind, group, true)
                    })
                    .buffer_unordered(4)
                    .try_collect::<Vec<_>>()
                    .await?;
                pages.extend(fetched.into_iter().flatten());
            }
            for (page, positions) in pages {
                match page.as_ref() {
                    Page::Leaf(leaf) => {
                        for position in positions {
                            results[position] = leaf.find(&keys[position]).map(<[u8]>::to_vec);
                        }
                    }
                    Page::Branch(children) => {
                        let mut batches = BTreeMap::<usize, Vec<usize>>::new();
                        for position in positions {
                            let index =
                                children.partition_point(|child| child.last < keys[position]);
                            if children
                                .get(index)
                                .is_some_and(|child| child.first <= keys[position])
                            {
                                batches.entry(index).or_default().push(position);
                            }
                        }
                        pending.extend(
                            batches
                                .into_iter()
                                .map(|(index, positions)| (children[index].clone(), positions)),
                        );
                    }
                }
            }
        }
        Ok(results)
    }

    // Pages an earlier capture verified through the same service store never
    // join a cold transfer.
    pub(super) async fn warm_page(
        &self,
        store: &Store,
        path: &object_store::path::Path,
        key: (usize, u64),
        source_bytes: u64,
        reference: &PageRef,
        kind: Kind,
    ) -> Result<Option<Arc<Page>>> {
        if let Some(page) = self.cached_page(key, reference, kind)? {
            return Ok(Some(page));
        }
        let verify = |bytes: bytes::Bytes| async move {
            decode(&bytes, reference, kind, source_bytes, path.as_ref()).map(Arc::new)
        };
        let range = key.1..key.1 + u64::from(reference.bytes);
        match self.reuse_verified(store, path, range, &verify).await? {
            Some(page) => self.remember_page(key, reference, kind, page).map(Some),
            None => Ok(None),
        }
    }

    /// Read the pages of one group. Only a caller that wants them again soon keeps them.
    pub(super) async fn fetch_pages<T>(
        &self,
        store: &Store,
        path: &object_store::path::Path,
        layer: usize,
        source: std::ops::Range<u64>,
        kind: Kind,
        group: Group<T>,
        is_kept: bool,
    ) -> Result<Vec<(Arc<Page>, T)>> {
        // Every page retains its own authenticated reference, admission and cache
        // ownership. Nobody looks at the bytes between two pages.
        let start = source
            .start
            .checked_add(group.range.start)
            .ok_or_else(|| corruption("page group start overflows"))?;
        let end = source
            .start
            .checked_add(group.range.end)
            .ok_or_else(|| corruption("page group end overflows"))?;
        let bytes = self.read_range(store, path, start..end, u64::MAX).await?;
        if bytes.len() as u64 != end - start {
            return Err(corruption("metadata page group length mismatch"));
        }
        let source_bytes = source.end - source.start;
        let mut pages = Vec::with_capacity(group.pages.len());
        for (reference, wanted) in group.pages {
            let offset = reference.offset - group.range.start;
            let start = usize::try_from(offset)
                .map_err(|_| corruption("page group offset cannot be represented"))?;
            let end = start
                .checked_add(reference.bytes as usize)
                .ok_or_else(|| corruption("page group length overflows"))?;
            let body = bytes
                .get(start..end)
                .map(|body| bytes.slice_ref(body))
                .ok_or_else(|| corruption("page group does not cover its member"))?;
            let reference = &reference;
            let verify = |bytes: bytes::Bytes| async move {
                decode(&bytes, reference, kind, source_bytes, path.as_ref()).map(Arc::new)
            };
            let key = (layer, source.start + reference.offset);
            let range = key.1..key.1 + u64::from(reference.bytes);
            let page = if is_kept {
                let page = self.verify_and_retain(store, path, range, body, &verify);
                self.remember_page(key, reference, kind, page.await?)?
            } else {
                let page = verify(body).await;
                page.inspect_err(|_| store.drop_local_blocks(path, &range))?
            };
            pages.push((page, wanted));
        }
        Ok(pages)
    }
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;
