//! The entries in which the versions of a directory differ.
//!
//! Git stores most versions as deltas of each other. Comparing two while the bytes of
//! both are at hand spares validation from building every version of a large directory
//! again.

use std::cmp::Ordering;

use bstr::ByteSlice;
use gix_object::TreeRefIter;

use crate::object_check::TreeEntryRef;

/// What turns one tree into another. Each part is a tree that lacks all other entries.
pub(super) struct Changes {
    pub(super) removed: Box<[u8]>,
    pub(super) added: Box<[u8]>,
}

impl Changes {
    /// Compares two valid trees, unless their changes take more than `limit` bytes.
    pub(super) fn between(mut old: &[u8], mut new: &[u8], limit: usize) -> Option<Self> {
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        loop {
            let same = shared_entries(old, new);
            (old, new) = (&old[same..], &new[same..]);
            let (left, right) = (entries(old).next(), entries(new).next());
            let order = match (&left, &right) {
                (None, None) => break,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some((left, _)), Some((right, _))) => left.order(right),
            };
            if let Some((_, entry)) = left.filter(|_| order.is_le()) {
                removed.extend_from_slice(entry);
                old = &old[entry.len()..];
            }
            if let Some((_, entry)) = right.filter(|_| order.is_ge()) {
                added.extend_from_slice(entry);
                new = &new[entry.len()..];
            }
            if removed.len() + added.len() > limit {
                return None;
            }
        }
        Some(Self {
            removed: removed.into(),
            added: added.into(),
        })
    }

    /// Joins the changes along a path of trees. Takes what each step removes and adds.
    pub(super) fn along<'a>(steps: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> Self {
        let mut changes = Vec::new();
        for (removed, added) in steps {
            changes.extend(entries(removed).map(|(entry, bytes)| (entry, bytes, false)));
            changes.extend(entries(added).map(|(entry, bytes)| (entry, bytes, true)));
        }
        // A stable sort keeps the changes of each entry in the order of the steps.
        changes.sort_by(|(left, ..), (right, ..)| left.order(right));
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        for entry in changes.chunk_by(|(left, ..), (right, ..)| left.order(right).is_eq()) {
            // The first change tells what the entry was, and the last one what it became.
            let old = entry.first().filter(|(.., is_added)| !is_added);
            let new = entry.last().filter(|(.., is_added)| *is_added);
            let [old, new] = [old, new].map(|change| change.map_or(&[][..], |(_, bytes, _)| bytes));
            if old != new {
                removed.extend_from_slice(old);
                added.extend_from_slice(new);
            }
        }
        Self {
            removed: removed.into(),
            added: added.into(),
        }
    }

    /// Memory that the changes take.
    pub(super) fn size(&self) -> usize {
        size_of::<Self>() + self.removed.len() + self.added.len()
    }
}

/// The entries of a tree, each also as Git wrote it.
fn entries(mut tree: &[u8]) -> impl Iterator<Item = (TreeEntryRef<'_>, &[u8])> {
    std::iter::from_fn(move || {
        let mut rest = TreeRefIter::from_bytes(tree, gix_hash::Kind::Sha1);
        let entry = rest.next()?.ok()?;
        let (bytes, left) = tree.split_at(rest.offset_to_next_entry(tree));
        tree = left;
        Some((entry.into(), bytes))
    })
}

/// Size of the entries with which two trees start alike.
fn shared_entries(old: &[u8], new: &[u8]) -> usize {
    let same = &new[..shared_bytes(old, new)];
    let mut size = 0;
    // The first zero byte of an entry ends its name, and 20 bytes of object ID follow.
    // Only a search from the start finds it, since an ID can hold any bytes.
    while let Some(name) = same[size..].find_byte(0)
        && size + name + 21 <= same.len()
    {
        size += name + 21;
    }
    size
}

fn shared_bytes(old: &[u8], new: &[u8]) -> usize {
    // Whole blocks compare many times as fast as single bytes.
    let blocks = old.as_chunks::<64>().0.iter().zip(new.as_chunks().0);
    let size = 64 * blocks.take_while(|(old, new)| old == new).count();
    let rest = old[size..].iter().zip(&new[size..]);
    size + rest.take_while(|(old, new)| old == new).count()
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
