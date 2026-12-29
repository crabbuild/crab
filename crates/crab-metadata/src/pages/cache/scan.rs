//! Reads of whole trees, many neighbouring pages at a time.
use super::lookup::Group;
use super::*;
use futures_util::{StreamExt, TryStreamExt};

/// Most bytes that one read of neighbouring pages brings.
const READ_BYTES: u64 = 1024 * 1024;

/// Most bytes between two pages that still share a read. To fetch and drop them takes
/// less time than another request.
const GAP_BYTES: u64 = 64 * 1024;

/// Pages of the trees with these numbers.
enum Part {
    Warm(Arc<Page>, usize),
    Cold(Group<usize>),
}

impl PageCache {
    /// Show each row of some trees to `visit`, with the number of its tree.
    ///
    /// The rows of one tree come in the order of their keys, and they count only if the
    /// whole visit succeeds. Trees that lie side by side share reads. A level of many
    /// pages stays in no cache, because it would drive out the pages that point lookups
    /// share.
    #[expect(
        clippy::too_many_arguments,
        reason = "a visit binds routing, origin and caller-owned aggregate admission"
    )]
    pub(crate) async fn visit(
        &self,
        store: &Store,
        path: &object_store::path::Path,
        layer: usize,
        source: std::ops::Range<u64>,
        roots: &[&PageRef],
        kind: Kind,
        work: &mut PageWork,
        mut visit: impl FnMut(usize, &[u8], &[u8]) -> Result<()>,
    ) -> Result<()> {
        let source_bytes = source
            .end
            .checked_sub(source.start)
            .ok_or_else(|| corruption("invalid page source range"))?;
        let mut counts = vec![0; roots.len()];
        let level = roots.iter().map(|root| PageRef::clone(root)).enumerate();
        let mut level = level.collect::<Vec<_>>();
        while !level.is_empty() {
            for (_, reference) in &level {
                reference.validate(kind, source_bytes)?;
                self.admit(work, layer, source.start + reference.offset, reference)?;
            }
            let is_ordered = |pair: &[(usize, PageRef)]| {
                pair[0].0 != pair[1].0 || pair[0].1.last < pair[1].1.first
            };
            if !level.windows(2).all(is_ordered) {
                return Err(corruption("scanned tree coverage is invalid"));
            }
            // The cache of a single scan ends with it. The store has to keep those pages
            // for the next one.
            let is_kept = self.scan.is_some() || level.len() <= CACHE_PAGES / 4;
            let mut parts = Vec::new();
            for (tree, reference) in level.drain(..) {
                if is_kept {
                    let key = (layer, source.start + reference.offset);
                    let warm = self.warm_page(store, path, key, source_bytes, &reference, kind);
                    if let Some(page) = warm.await? {
                        parts.push(Part::Warm(page, tree));
                        continue;
                    }
                }
                match parts.last_mut() {
                    Some(Part::Cold(group))
                        if group.leads_to(&reference, GAP_BYTES, READ_BYTES) =>
                    {
                        group.push(reference, tree);
                    }
                    _ => parts.push(Part::Cold(Group::new(reference, tree))),
                }
            }
            let reads = parts.into_iter().map(|part| {
                let source = source.clone();
                async move {
                    match part {
                        Part::Warm(page, tree) => Ok(vec![(page, tree)]),
                        Part::Cold(group) => {
                            self.fetch_pages(store, path, layer, source, kind, group, is_kept)
                                .await
                        }
                    }
                }
            });
            let mut reads = futures_util::stream::iter(reads.collect::<Vec<_>>()).buffered(4);
            while let Some(pages) = reads.try_next().await? {
                for (page, tree) in pages {
                    match page.as_ref() {
                        Page::Leaf(leaf) => {
                            for (key, value) in leaf.iter() {
                                visit(tree, key, value)?;
                                counts[tree] += 1;
                            }
                        }
                        Page::Branch(children) => {
                            level.extend(children.iter().map(|child| (tree, child.clone())));
                        }
                    }
                }
                if !is_kept {
                    // Pages that a local disk has come without a wait, and others need
                    // this thread too.
                    tokio::task::yield_now().await;
                }
            }
        }
        let mut trees = roots.iter().zip(counts);
        if trees.any(|(root, count)| root.count as usize != count) {
            return Err(corruption("scanned tree coverage is invalid"));
        }
        Ok(())
    }

    /// Return all rows of a tree. A [`Self::visit`] needs no copy of each.
    pub(crate) async fn scan(
        &self,
        store: &Store,
        path: &object_store::path::Path,
        layer: usize,
        source: std::ops::Range<u64>,
        root: &PageRef,
        kind: Kind,
        work: &mut PageWork,
    ) -> Result<Rows> {
        let mut rows = Vec::new();
        let add = |_, key: &[u8], value: &[u8]| {
            rows.push((key.into(), value.into()));
            Ok(())
        };
        self.visit(store, path, layer, source, &[root], kind, work, add)
            .await?;
        Ok(rows)
    }
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
