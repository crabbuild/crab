//! Structural Git object rules shared by receive validation and streamed imports.

use std::cmp::Ordering;

use bstr::ByteSlice;
use gix_hash::ObjectId;
use gix_object::Kind;

use crate::pointer_detect::PointerKind;

/// One rule violation in an otherwise identity-verified object.
#[derive(Debug)]
pub(crate) enum Violation {
    Parse(gix_object::decode::Error),
    Invalid(&'static str),
    Path(gix_validate::path::component::Error),
    TagName(gix_validate::tag::name::Error),
}

/// One entry of a valid tree.
#[derive(Clone, Copy)]
pub(crate) struct TreeEntryRef<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) oid: ObjectId,
    pub(crate) mode: u16,
}

impl TreeEntryRef<'_> {
    pub(crate) fn is_tree(&self) -> bool {
        self.mode == 0o040000
    }

    /// The object this entry adds to a closure. A gitlink adds none.
    pub(crate) fn link(&self) -> Option<(ObjectId, Kind)> {
        match self.mode {
            0o160000 => None,
            0o040000 => Some((self.oid, Kind::Tree)),
            _ => Some((self.oid, Kind::Blob)),
        }
    }

    /// Git's tree order, which compares a directory as if its name ended in `/`.
    pub(crate) fn order(&self, other: &Self) -> Ordering {
        let common = self.name.len().min(other.name.len());
        let next = |entry: &Self| {
            let end = entry.is_tree().then_some(b'/');
            entry.name.get(common).copied().or(end)
        };
        self.name[..common]
            .cmp(&other.name[..common])
            .then_with(|| next(self).cmp(&next(other)))
    }
}

/// Entries of one valid tree in Git order.
///
/// Histories hold millions of entries, so the names of a tree share one buffer.
#[derive(Default)]
pub(crate) struct TreeEntries {
    names: Vec<u8>,
    entries: Vec<PackedEntry>,
}

struct PackedEntry {
    name_end: usize,
    oid: ObjectId,
    mode: u16,
}

impl TreeEntries {
    fn push(&mut self, entry: TreeEntryRef<'_>) {
        self.names.extend_from_slice(entry.name);
        self.entries.push(PackedEntry {
            name_end: self.names.len(),
            oid: entry.oid,
            mode: entry.mode,
        });
    }

    fn iter(&self) -> impl Iterator<Item = TreeEntryRef<'_>> {
        let mut start = 0;
        self.entries.iter().map(move |entry| {
            let name = &self.names[start..entry.name_end];
            start = entry.name_end;
            TreeEntryRef {
                name,
                oid: entry.oid,
                mode: entry.mode,
            }
        })
    }
}

/// What graph checks need from one valid object once its bytes are gone.
pub(crate) struct Node {
    pub(crate) kind: Kind,
    pub(crate) pointer: PointerKind,
    /// When a commit says that it was written, in seconds. Zero for other kinds.
    pub(crate) written: i64,
    links: Vec<(ObjectId, Kind)>,
    entries: TreeEntries,
}

impl Node {
    pub(crate) fn parse(kind: Kind, data: &[u8]) -> Result<Self, Violation> {
        let structure = inspect(kind, data, true)?;
        Ok(Self {
            kind,
            pointer: structure.pointer,
            written: structure.written,
            links: structure.links,
            entries: structure.entries,
        })
    }

    /// Outgoing closure links with the kind each target must have.
    pub(crate) fn links(&self) -> impl Iterator<Item = (ObjectId, Kind)> + '_ {
        let entries = self.entries.iter().filter_map(|entry| entry.link());
        self.links.iter().copied().chain(entries)
    }

    /// Entries of a tree in Git order. Other kinds have none.
    pub(crate) fn entries(&self) -> impl Iterator<Item = TreeEntryRef<'_>> {
        self.entries.iter()
    }

    /// Number of [`Self::links`] and gitlinks, which bounds the work on this object.
    pub(crate) fn link_count(&self) -> usize {
        self.links.len() + self.entries.entries.len()
    }

    /// Approximate memory that retaining this object takes.
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.links.capacity() * size_of::<(ObjectId, Kind)>()
            + self.entries.names.capacity()
            + self.entries.entries.capacity() * size_of::<PackedEntry>()
    }
}

/// Graph-relevant content of one valid object.
pub(crate) struct Structure<'a> {
    /// Outgoing closure links with the kind each target must have. A tree whose
    /// entries were collected links through those instead.
    pub(crate) links: Vec<(ObjectId, Kind)>,
    /// Tree entries, collected only when requested.
    pub(crate) entries: TreeEntries,
    /// Commit message bytes for commit observers.
    pub(crate) message: Option<&'a [u8]>,
    pub(crate) pointer: PointerKind,
    /// When a commit says that it was written, in seconds. Zero for other kinds.
    pub(crate) written: i64,
}

/// Parse one object whose identity was already verified and apply Crab's rules.
///
/// Gitlinks are validated but not linked: they name another repository's commit.
pub(crate) fn inspect(
    kind: Kind,
    data: &[u8],
    collect_entries: bool,
) -> Result<Structure<'_>, Violation> {
    let mut structure = Structure {
        links: Vec::new(),
        entries: TreeEntries::default(),
        message: None,
        pointer: PointerKind::NotAPointer,
        written: 0,
    };
    match kind {
        Kind::Commit => {
            if data.contains(&0) {
                return Err(Violation::Invalid("NUL in commit"));
            }
            let commit = gix_object::CommitRef::from_bytes(data, gix_hash::Kind::Sha1)
                .map_err(Violation::Parse)?;
            commit.author().map_err(Violation::Parse)?;
            structure.written = commit.committer().map_err(Violation::Parse)?.seconds();
            if commit.extra_headers.iter().any(|(name, _)| {
                matches!(
                    name.as_bytes(),
                    b"tree" | b"parent" | b"author" | b"committer"
                )
            }) {
                return Err(Violation::Invalid("misplaced core commit header"));
            }
            structure.links.push((commit.tree(), Kind::Tree));
            structure
                .links
                .extend(commit.parents().map(|parent| (parent, Kind::Commit)));
            structure.message = Some(commit.message.as_bytes());
        }
        Kind::Tree => {
            let mut previous = None;
            let mut file_prefixes: Vec<&[u8]> = Vec::new();
            if collect_entries {
                structure.entries.entries.reserve(data.len() / 40);
                structure.entries.names.reserve(data.len() / 4);
            } else {
                structure.links.reserve((data.len() / 32).min(256));
            }
            for entry in gix_object::TreeRefIter::from_bytes(data, gix_hash::Kind::Sha1) {
                let entry = entry.map_err(Violation::Parse)?;
                let name = entry.filename.as_bytes();
                // Git inserts a '/' after tree names for sorting. A file and
                // a directory with the same name can have intervening entries,
                // but all those entries still start with that raw name.
                while file_prefixes
                    .last()
                    .is_some_and(|prefix| !name.starts_with(prefix))
                {
                    file_prefixes.pop();
                }
                if previous.as_ref().is_some_and(|previous| previous >= &entry)
                    || file_prefixes.last() == Some(&name)
                {
                    return Err(Violation::Invalid("unsorted or duplicate tree entries"));
                }
                if !entry.mode.is_tree() {
                    file_prefixes.push(name);
                }
                let linked = entry_kind(entry.mode.value())?;
                let mode = entry
                    .mode
                    .is_link()
                    .then_some(gix_validate::path::component::Mode::Symlink);
                gix_validate::path::component(
                    entry.filename,
                    mode,
                    gix_validate::path::component::Options {
                        protect_windows: false,
                        protect_hfs: true,
                        protect_ntfs: true,
                    },
                )
                .map_err(Violation::Path)?;
                let target = entry.oid.to_owned();
                if target.is_null() {
                    return Err(Violation::Invalid("null tree entry"));
                }
                if collect_entries {
                    structure.entries.push(TreeEntryRef {
                        name,
                        oid: target,
                        mode: entry.mode.value(),
                    });
                } else if let Some(kind) = linked {
                    structure.links.push((target, kind));
                }
                previous = Some(entry);
            }
        }
        Kind::Tag => {
            let tag = gix_object::TagRef::from_bytes(data, gix_hash::Kind::Sha1)
                .map_err(Violation::Parse)?;
            tag.tagger().map_err(Violation::Parse)?;
            gix_validate::tag::name(tag.name).map_err(Violation::TagName)?;
            structure.links.push((tag.target(), tag.target_kind));
        }
        Kind::Blob => structure.pointer = crate::classify(data),
    }
    if kind != Kind::Tree && structure.links.iter().any(|(oid, _)| oid.is_null()) {
        return Err(Violation::Invalid("null object link"));
    }
    Ok(structure)
}

/// Return the kind a tree entry links to, or `None` for a gitlink.
fn entry_kind(mode: u16) -> Result<Option<Kind>, Violation> {
    match mode {
        0o040000 => Ok(Some(Kind::Tree)),
        // Git accepts group-writable 100664 entries outside `fsck --strict`;
        // early public histories, including Git's own, still contain them.
        0o100644 | 0o100664 | 0o100755 | 0o120000 => Ok(Some(Kind::Blob)),
        0o160000 => Ok(None),
        _ => Err(Violation::Invalid("unsupported tree mode")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_sorting_does_not_hide_a_duplicate_file_name() {
        let mut tree = Vec::new();
        for name in [
            b"100644 dir\0".as_slice(),
            b"100644 dir-extra\0",
            b"100644 dir.nested\0",
        ] {
            tree.extend_from_slice(name);
            tree.extend_from_slice(&[1; 20]);
        }
        assert!(inspect(Kind::Tree, &tree, true).is_ok());
        tree.extend_from_slice(b"40000 dir\0");
        tree.extend_from_slice(&[2; 20]);
        assert!(matches!(
            inspect(Kind::Tree, &tree, true),
            Err(Violation::Invalid("unsorted or duplicate tree entries"))
        ));
    }

    #[test]
    fn zero_padded_tree_modes_are_trees() {
        // Early Git wrote `040000`; `git fsck --strict` rejects it, but such
        // trees remain in long-lived public histories. `lib.c` sorts before
        // `lib` only when `lib` is a tree.
        let mut tree = Vec::new();
        for (entry, oid) in [
            (b"100644 lib.c\0".as_slice(), 1),
            (b"040000 lib\0", 2),
            (b"40000 src\0", 3),
        ] {
            tree.extend_from_slice(entry);
            tree.extend_from_slice(&[oid; 20]);
        }
        let links = inspect(Kind::Tree, &tree, false)
            .map(|structure| structure.links)
            .ok();

        assert_eq!(
            links,
            Some(vec![
                (ObjectId::from_bytes_or_panic(&[1; 20]), Kind::Blob),
                (ObjectId::from_bytes_or_panic(&[2; 20]), Kind::Tree),
                (ObjectId::from_bytes_or_panic(&[3; 20]), Kind::Tree),
            ])
        );
    }
}
