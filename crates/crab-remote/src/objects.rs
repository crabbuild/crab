//! Git object preparation shared by remote mutation callers.

use std::future::Future;

use gix_hash::ObjectId;
use gix_object::{Kind, WriteTo, tree};

/// Failures reading, encoding or hashing Git objects during remote preparation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("repository read failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("Git object decoding failed")]
    Decode(#[from] gix_object::decode::Error),
    #[error("Git object encoding failed")]
    Io(#[from] std::io::Error),
    #[error("Git object hashing failed")]
    Hash(#[from] gix_hash::hasher::Error),
    #[error("invalid Git commit identity: {0}")]
    Identity(&'static str),
    #[error("invalid tree edit: {0}")]
    Edit(&'static str),
}

/// Exact identity and minute-resolution timestamp for a commit header.
#[derive(Clone, Copy, Debug)]
pub struct Signature<'a> {
    pub name: &'a str,
    pub email: &'a str,
    pub seconds: i64,
    pub offset_minutes: i16,
}

impl Signature<'_> {
    fn validate(&self) -> Result<(), Error> {
        if [self.name, self.email].iter().any(|value| {
            value
                .bytes()
                .any(|byte| matches!(byte, b'<' | b'>' | b'\n' | b'\r' | 0))
        }) {
            return Err(Error::Identity("name or email contains a header delimiter"));
        }
        // Git's raw timestamp uses two hour digits and two minute digits.
        if self.offset_minutes.unsigned_abs() > 99 * 60 + 59 {
            return Err(Error::Identity("timezone offset exceeds four digits"));
        }
        Ok(())
    }

    fn write(&self, output: &mut impl std::io::Write) -> Result<(), Error> {
        let offset = self.offset_minutes.unsigned_abs();
        let sign = if self.offset_minutes < 0 { '-' } else { '+' };
        writeln!(
            output,
            "{} <{}> {} {sign}{:02}{:02}",
            self.name,
            self.email,
            self.seconds,
            offset / 60,
            offset % 60
        )?;
        Ok(())
    }
}

/// Encode a commit with exact parent order, independent identities and message bytes.
///
/// Names and emails cannot contain header delimiters. Offsets must fit Git's
/// signed four-digit format. Callers bound the parent list and message before
/// encoding and validate graph connectivity before publication. No newline is
/// appended to the message, and no identity normalization is performed.
pub fn encode_commit(
    tree: ObjectId,
    parents: &[ObjectId],
    author: Signature<'_>,
    committer: Signature<'_>,
    message: &[u8],
) -> Result<Vec<u8>, Error> {
    use std::io::Write;
    author.validate()?;
    committer.validate()?;
    let mut output = Vec::new();
    writeln!(output, "tree {tree}")?;
    for parent in parents {
        writeln!(output, "parent {parent}")?;
    }
    output.write_all(b"author ")?;
    author.write(&mut output)?;
    output.write_all(b"committer ")?;
    committer.write(&mut output)?;
    output.write_all(b"\n")?;
    output.write_all(message)?;
    Ok(output)
}

/// Read and decode a tree through the caller's budgeted remote operation.
///
/// The caller owns operation completion and cancellation; non-tree objects fail.
pub async fn read_tree(
    operation: &crab_remote_git::OperationContext,
    oid: ObjectId,
) -> Result<Vec<tree::Entry>, Error> {
    let object = operation.read_object(oid).await?;
    if object.kind != Kind::Tree {
        return Err(crab_remote_git::Error::InternalInvariant {
            invariant: "commit tree path resolved to a non-tree object",
        }
        .into());
    }
    gix_object::TreeRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
        .map(gix_object::TreeRef::into_owned)
        .map(|tree| tree.entries)
        .map_err(Error::from)
}

/// Non-overlapping edits applied together against one immutable base tree.
///
/// Callers bound edit count, path depth and output bytes, and validate names and
/// publication policy. File bodies remain outside this structure.
#[derive(Default)]
pub struct TreeEdits {
    children: std::collections::BTreeMap<Vec<u8>, TreeChange>,
}

trait TreeSource {
    fn read(
        &mut self,
        oid: ObjectId,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Vec<tree::Entry>, Error>> + Send + '_>>;
}

struct OperationTreeSource<'a>(&'a crab_remote_git::OperationContext);

impl TreeSource for OperationTreeSource<'_> {
    fn read(
        &mut self,
        oid: ObjectId,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Vec<tree::Entry>, Error>> + Send + '_>> {
        Box::pin(read_tree(self.0, oid))
    }
}

enum TreeChange {
    Directory(TreeEdits),
    Entry(Option<(tree::EntryMode, ObjectId)>),
}

impl TreeEdits {
    /// Insert a replacement or deletion, rejecting root, duplicate and overlapping paths.
    pub fn insert(
        &mut self,
        path: &crab_remote_git::GitPath,
        replacement: Option<(tree::EntryMode, ObjectId)>,
    ) -> Result<(), Error> {
        use std::collections::btree_map::Entry;
        let components = path.components().collect::<Vec<_>>();
        let (leaf, directories) = components
            .split_last()
            .ok_or(Error::Edit("root cannot be replaced"))?;
        let mut current = self;
        for component in directories {
            let child = current
                .children
                .entry(component.to_vec())
                .or_insert_with(|| TreeChange::Directory(Self::default()));
            let TreeChange::Directory(directory) = child else {
                return Err(Error::Edit("edit paths overlap"));
            };
            current = directory;
        }
        match current.children.entry(leaf.to_vec()) {
            Entry::Vacant(entry) => {
                entry.insert(TreeChange::Entry(replacement));
            }
            Entry::Occupied(_) => return Err(Error::Edit("edit paths overlap")),
        }
        Ok(())
    }

    /// Rebuild changed ancestors once, retaining private output and pruning empty directories.
    ///
    /// Reads use the operation budget. Callers own completion and must discard
    /// output on failure. An unchanged empty edit set returns the original root.
    pub async fn apply(
        &self,
        operation: &crab_remote_git::OperationContext,
        root: ObjectId,
        objects: &mut Vec<(Kind, Vec<u8>)>,
    ) -> Result<ObjectId, Error> {
        if self.children.is_empty() {
            return Ok(root);
        }
        let mut source = OperationTreeSource(operation);
        self.apply_from(&mut source, root, objects).await
    }

    /// Build a root tree for an initial commit without reading remote objects.
    pub async fn apply_to_empty(
        &self,
        objects: &mut Vec<(Kind, Vec<u8>)>,
    ) -> Result<ObjectId, Error> {
        struct Empty;
        impl TreeSource for Empty {
            fn read(
                &mut self,
                _oid: ObjectId,
            ) -> std::pin::Pin<Box<dyn Future<Output = Result<Vec<tree::Entry>, Error>> + Send + '_>>
            {
                Box::pin(async { Err(Error::Edit("initial tree attempted a remote read")) })
            }
        }
        self.build(&mut Empty, None, objects)
            .await?
            .map_or_else(|| encode_tree(Vec::new(), objects), Ok)
    }

    async fn apply_from(
        &self,
        source: &mut (impl TreeSource + Send),
        root: ObjectId,
        objects: &mut Vec<(Kind, Vec<u8>)>,
    ) -> Result<ObjectId, Error> {
        self.build(source, Some(root), objects)
            .await?
            .map_or_else(|| encode_tree(Vec::new(), objects), Ok)
    }

    async fn build(
        &self,
        source: &mut (impl TreeSource + Send),
        current: Option<ObjectId>,
        objects: &mut Vec<(Kind, Vec<u8>)>,
    ) -> Result<Option<ObjectId>, Error> {
        let entries = match current {
            Some(oid) => source.read(oid).await?,
            None => Vec::new(),
        };
        let mut by_name = std::collections::BTreeMap::new();
        for entry in entries {
            if by_name
                .insert(entry.filename.as_slice().to_vec(), entry)
                .is_some()
            {
                return Err(Error::Edit("base tree contains duplicate names"));
            }
        }
        let mut entries = by_name;
        for (name, change) in &self.children {
            let replacement = match change {
                TreeChange::Entry(replacement) => {
                    if replacement.is_none() && !entries.contains_key(name) {
                        return Err(Error::Edit("deleted path does not exist"));
                    }
                    *replacement
                }
                TreeChange::Directory(children) => {
                    let existing = match entries.get(name) {
                        Some(entry) if entry.mode.is_tree() => Some(entry.oid),
                        Some(_) => return Err(Error::Edit("parent component is not a tree")),
                        None => None,
                    };
                    // One descent per changed directory avoids rereading shared
                    // ancestors or looking up newly encoded trees in remote storage.
                    Box::pin(children.build(source, existing, objects))
                        .await?
                        .map(|oid| (tree::EntryKind::Tree.into(), oid))
                }
            };
            match replacement {
                Some((mode, oid)) => {
                    entries.insert(
                        name.clone(),
                        tree::Entry {
                            mode,
                            oid,
                            filename: name.clone().into(),
                        },
                    );
                }
                None => {
                    entries.remove(name);
                }
            }
        }
        if entries.is_empty() {
            return Ok(None);
        }
        encode_tree(entries.into_values().collect(), objects).map(Some)
    }
}

/// Sort and encode tree entries, retaining the encoded object for publication.
///
/// Callers validate entry names, uniqueness and object identities and bound the
/// entry collection before calling; this function neither reads nor publishes.
pub fn encode_tree(
    mut entries: Vec<tree::Entry>,
    objects: &mut Vec<(Kind, Vec<u8>)>,
) -> Result<ObjectId, Error> {
    entries.sort();
    let tree = gix_object::Tree { entries };
    let mut bytes = Vec::new();
    tree.write_to(&mut bytes)?;
    let oid = object_id(Kind::Tree, &bytes)?;
    objects.push((Kind::Tree, bytes));
    Ok(oid)
}

/// Compute the canonical SHA-1 identity of a Git object body.
pub fn object_id(kind: Kind, bytes: &[u8]) -> Result<ObjectId, gix_hash::hasher::Error> {
    gix_object::compute_hash(gix_hash::Kind::Sha1, kind, bytes)
}

#[cfg(test)]
#[path = "objects_tests.rs"]
mod tests;
