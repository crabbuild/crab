use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, LazyLock},
};

use bytes::Bytes;
use crab_git::incoming_pack::GeneratedObject;
use futures_util::future::join_all;
use gix_hash::ObjectId;
use gix_object::{Kind, bstr::BString, tree};
use tokio::sync::Semaphore;

use super::{
    Change, DirectoryState, Error, MutableTree, Mutation, Result, TreeEncoding, TreeEntryEdit,
    append_only_entries, append_tree_entry, encoded_tree_entry_bytes,
};

static HASH_WORKERS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| {
    Arc::new(Semaphore::new(
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
    ))
});

#[derive(Default)]
pub(super) struct PreparedAppends {
    blobs: HashMap<usize, GeneratedObject>,
    trees: HashMap<(ObjectId, Bytes), (TreeEncoding, GeneratedObject)>,
}

impl PreparedAppends {
    pub(super) fn blob(&self, bytes: &Bytes) -> Option<GeneratedObject> {
        // The cached object retains these immutable bytes, preventing address
        // reuse. Matching the start and length preserves the checked blob ID.
        self.blobs
            .get(&(bytes.as_ptr() as usize))
            .filter(|object| object.data().len() == bytes.len())
            .cloned()
    }

    pub(super) fn tree(
        &self,
        base: ObjectId,
        suffix: &Bytes,
    ) -> Option<(TreeEncoding, GeneratedObject)> {
        // Exact bytes and a verified base bind the full resulting tree, even
        // when earlier FIFO edits invalidate the speculative directory state.
        self.trees.get(&(base, suffix.clone())).cloned()
    }
}

struct AppendWork {
    base: GeneratedObject,
    inherited: Bytes,
    entry: tree::Entry,
    contents: Bytes,
    encoding: TreeEncoding,
}

impl AppendWork {
    fn new(state: &DirectoryState, name: &[u8], mutation: &Mutation) -> Option<Self> {
        let Change::Put {
            bytes,
            track_lfs: false,
            ..
        } = &mutation.change
        else {
            return None;
        };
        if !state.append_only_since_anchor || state.generated_in_batch {
            return None;
        }
        let base = &state.delta_anchor.as_ref()?.object;
        let entry = tree::Entry {
            mode: tree::EntryKind::Blob.into(),
            filename: BString::from(name),
            oid: ObjectId::empty_blob(gix_hash::Kind::Sha1),
        };
        let edit = TreeEntryEdit {
            name: name.to_vec(),
            replacement: Some(entry.clone()),
        };
        append_only_entries(&state.entries, &[edit])?;
        state.encoding.bytes.get(base.data().len()..)?;
        Some(Self {
            base: base.clone(),
            inherited: state.encoding.bytes.slice(base.data().len()..),
            entry,
            contents: bytes.clone(),
            encoding: state.encoding.clone(),
        })
    }

    fn run(mut self) -> Result<PreparedAppend> {
        let blob = GeneratedObject::new(Kind::Blob, self.contents)?;
        self.entry.oid = blob.oid();
        let mut suffix =
            Vec::with_capacity(self.inherited.len() + encoded_tree_entry_bytes(&self.entry));
        suffix.extend_from_slice(&self.inherited);
        append_tree_entry(&mut suffix, &self.entry);
        let suffix = Bytes::from(suffix);
        let tree = GeneratedObject::append(&self.base, &suffix)?;
        // Copy the growing offset index beside the parallel tree hash. The
        // serial builder reuses both only for this exact verified byte sequence.
        let mut offsets = Vec::with_capacity(self.encoding.offsets.len() + 1);
        offsets.extend_from_slice(&self.encoding.offsets);
        offsets.push(tree.data().len());
        let encoding = TreeEncoding {
            bytes: tree.shared_data(),
            offsets: Arc::new(offsets),
            allocated_bytes: tree.data().len(),
        };
        Ok(PreparedAppend {
            base: self.base.oid(),
            suffix,
            blob,
            tree,
            encoding,
        })
    }
}

struct PreparedAppend {
    base: ObjectId,
    suffix: Bytes,
    blob: GeneratedObject,
    tree: GeneratedObject,
    encoding: TreeEncoding,
}

pub(super) async fn prepare(tree: &MutableTree, mutations: &[Mutation]) -> Result<PreparedAppends> {
    let mut directories = HashMap::new();
    for mutation in mutations {
        let mut components = mutation.path.as_bytes().rsplitn(2, |byte| *byte == b'/');
        let name = components.next().unwrap_or_default();
        let directory = components.next().unwrap_or_default();
        match directories.entry(directory.to_vec()) {
            Entry::Occupied(mut entry) => {
                // Any same-directory mutation can change the prefix first.
                // Overlapping edits stay on the sequential builder.
                entry.insert(None);
            }
            Entry::Vacant(entry) => {
                let work = tree
                    .directories
                    .get(directory)
                    .and_then(|state| AppendWork::new(state, name, mutation));
                entry.insert(work);
            }
        }
    }
    let work = directories.into_values().flatten().collect::<Vec<_>>();
    if work.len() < 2 {
        return Ok(PreparedAppends::default());
    }
    // Only CPU preparation overlaps. Join every worker before handling errors;
    // the admitted batch still owns FIFO checks, commits and publication.
    let results = join_all(work.into_iter().map(|work| async move {
        let permit = Arc::clone(&HASH_WORKERS)
            .acquire_owned()
            .await
            .map_err(|_| Error::AdmissionState)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work.run()
        })
        .await
        .map_err(Error::from)
    }))
    .await;
    let mut prepared = PreparedAppends::default();
    for result in results {
        // Speculative hashes cannot reject unused work after a FIFO condition
        // fails or state changes. Canonical construction reports any relevant error.
        let Ok(append) = result? else {
            continue;
        };
        prepared
            .blobs
            .insert(append.blob.data().as_ptr() as usize, append.blob);
        prepared
            .trees
            .insert((append.base, append.suffix), (append.encoding, append.tree));
    }
    Ok(prepared)
}

#[cfg(test)]
#[path = "tree_appends_tests.rs"]
mod tests;
