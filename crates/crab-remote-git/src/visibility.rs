use std::collections::{BTreeMap, HashMap, HashSet};

use gix_hash::ObjectId;
use gix_object::Kind;
use tokio_util::sync::CancellationToken;

use crate::objects::{parse_commit, parse_tag, parse_tree_raw};
use crate::state::ManifestBinding;
use crate::{
    CorruptionStage, EntryKind, Error, GitVisibilityIndex, OperationContext, OperationKind,
    RemoteGitRepository, Result, RevisionError,
};

// A whole traversal frontier gives the reader enough locator entries to
// coalesce nearby pack ranges without making visibility memory unbounded.
const OBJECT_BATCH_SIZE: usize = 10_000;

#[derive(Clone, Copy)]
struct PendingObject {
    oid: ObjectId,
    expected: Option<Kind>,
    corruption_stage: CorruptionStage,
    tag_depth: usize,
}

struct ObjectLinks {
    kind: Kind,
    children: Vec<PendingObject>,
    // A verified tree entry proves blob reachability. Reading blob bodies here
    // would add one storage request per file without strengthening the proof.
    terminals: Vec<ObjectId>,
}

pub(crate) async fn rebuild(
    repository: &RemoteGitRepository,
    cancellation: &CancellationToken,
) -> Result<GitVisibilityIndex> {
    let manifest = repository.state.manifest()?;
    if repository.refs().is_empty() {
        return GitVisibilityIndex::new(
            repository.generation(),
            manifest.pack_index_hash.as_ref(),
            manifest.git_validation_digest.as_ref(),
            BTreeMap::new(),
        )
        .map_err(Error::Metadata);
    }

    let operation = repository
        .operation(OperationKind::Visibility, cancellation)
        .await?;
    let result = rebuild_with_operation(repository, manifest, &operation).await;
    operation.finish(result).await
}

async fn rebuild_with_operation(
    repository: &RemoteGitRepository,
    manifest: &ManifestBinding,
    operation: &OperationContext,
) -> Result<GitVisibilityIndex> {
    let maximum = operation.max_logical_objects();
    let mut cache = HashMap::<ObjectId, ObjectLinks>::new();
    let mut seen_objects = HashSet::new();
    let mut refs = BTreeMap::new();

    for reference in &repository.refs().entries {
        let mut objects = HashSet::new();
        let mut pending = vec![PendingObject {
            oid: reference.target,
            expected: None,
            corruption_stage: CorruptionStage::Tag,
            tag_depth: 0,
        }];

        while !pending.is_empty() {
            let mut reads = Vec::with_capacity(OBJECT_BATCH_SIZE.min(pending.len()));
            while reads.len() < OBJECT_BATCH_SIZE {
                let Some(next) = pending.pop() else {
                    break;
                };
                operation.ensure_active()?;
                if !objects.insert(next.oid) {
                    if next.expected == Some(Kind::Tag) {
                        return Err(Error::Revision {
                            reason: RevisionError::TagCycle,
                        });
                    }
                    continue;
                }
                charge_unique_object(&mut seen_objects, next.oid, maximum)?;

                if let Some(cached) = cache.get(&next.oid) {
                    ensure_kind(cached.kind, next)?;
                    insert_terminals(&mut objects, &mut seen_objects, &cached.terminals, maximum)?;
                    pending.extend(cached.children.iter().copied());
                    continue;
                }

                reads.push(next);
            }

            if reads.is_empty() {
                continue;
            }
            let oids = reads.iter().map(|next| next.oid).collect::<Vec<_>>();
            let objects_read = operation.read_objects(&oids).await?;
            if objects_read.len() != reads.len() {
                return Err(Error::InternalInvariant {
                    invariant: "batched visibility read changed cardinality",
                });
            }
            for (next, object) in reads.into_iter().zip(objects_read) {
                ensure_kind(object.kind, next)?;
                let links = object_links(&object, next.tag_depth, operation)?;
                insert_terminals(&mut objects, &mut seen_objects, &links.terminals, maximum)?;
                pending.extend(links.children.iter().copied());
                cache.insert(next.oid, links);
            }
        }

        if reference
            .peeled
            .is_some_and(|peeled| !objects.contains(&peeled))
        {
            return Err(Error::RepositoryState {
                reason: crate::RepositoryStateError::VisibilityProofMismatch,
            });
        }
        let mut objects = objects
            .into_iter()
            .map(|oid| oid.to_hex().to_string())
            .collect::<Vec<_>>();
        objects.sort_unstable();
        refs.insert(reference.name.clone(), objects);
    }

    GitVisibilityIndex::new(
        repository.generation(),
        manifest.pack_index_hash.as_ref(),
        manifest.git_validation_digest.as_ref(),
        refs,
    )
    .map_err(Error::Metadata)
}

fn insert_terminals(
    objects: &mut HashSet<ObjectId>,
    seen_objects: &mut HashSet<ObjectId>,
    terminals: &[ObjectId],
    maximum: u64,
) -> Result<()> {
    for oid in terminals {
        if !objects.insert(*oid) {
            continue;
        }
        charge_unique_object(seen_objects, *oid, maximum)?;
    }
    Ok(())
}

fn charge_unique_object(
    seen_objects: &mut HashSet<ObjectId>,
    oid: ObjectId,
    maximum: u64,
) -> Result<()> {
    if !seen_objects.insert(oid) {
        return Ok(());
    }
    let actual = u64::try_from(seen_objects.len()).map_err(|_| Error::InternalInvariant {
        invariant: "visibility proof object count cannot be represented",
    })?;
    if actual > maximum {
        return Err(Error::LimitExceeded {
            limit: "visibility proof objects",
            actual,
            maximum,
        });
    }
    Ok(())
}

fn ensure_kind(actual: Kind, pending: PendingObject) -> Result<()> {
    if pending.expected.is_none_or(|expected| expected == actual) {
        Ok(())
    } else {
        Err(Error::Corrupt {
            stage: pending.corruption_stage,
        })
    }
}

fn object_links(
    object: &crate::RemoteGitObject,
    tag_depth: usize,
    operation: &OperationContext,
) -> Result<ObjectLinks> {
    let (children, terminals) = match object.kind {
        Kind::Commit => {
            let commit = parse_commit(object)?;
            let mut children = Vec::with_capacity(commit.parents.len().saturating_add(1));
            children.push(PendingObject {
                oid: commit.tree,
                expected: Some(Kind::Tree),
                corruption_stage: CorruptionStage::Commit,
                tag_depth: 0,
            });
            children.extend(commit.parents.into_iter().map(|oid| PendingObject {
                oid,
                expected: Some(Kind::Commit),
                corruption_stage: CorruptionStage::Commit,
                tag_depth: 0,
            }));
            (children, Vec::new())
        }
        Kind::Tree => {
            let mut children = Vec::new();
            let mut terminals = Vec::new();
            for entry in parse_tree_raw(object)? {
                match entry.kind {
                    EntryKind::Submodule => {}
                    EntryKind::Tree => children.push(PendingObject {
                        oid: entry.oid,
                        expected: Some(Kind::Tree),
                        corruption_stage: CorruptionStage::Tree,
                        tag_depth: 0,
                    }),
                    EntryKind::Blob | EntryKind::Symlink => terminals.push(entry.oid),
                }
            }
            (children, terminals)
        }
        Kind::Blob => (Vec::new(), Vec::new()),
        Kind::Tag => {
            if tag_depth >= operation.object_limits().max_tag_depth {
                return Err(Error::Revision {
                    reason: RevisionError::TagDepth,
                });
            }
            let tag = parse_tag(object)?;
            (
                vec![PendingObject {
                    oid: tag.target,
                    expected: Some(tag.target_kind),
                    corruption_stage: CorruptionStage::Tag,
                    tag_depth: tag_depth.saturating_add(1),
                }],
                Vec::new(),
            )
        }
    };
    Ok(ObjectLinks {
        kind: object.kind,
        children,
        terminals,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_budget_counts_shared_objects_once() {
        let oid = ObjectId::from_hex(b"0000000000000000000000000000000000000000")
            .expect("valid object id");
        let mut seen = HashSet::new();

        charge_unique_object(&mut seen, oid, 1).expect("first object fits");
        charge_unique_object(&mut seen, oid, 1).expect("shared object fits once");

        let other = ObjectId::from_hex(b"1111111111111111111111111111111111111111")
            .expect("valid object id");
        assert!(matches!(
            charge_unique_object(&mut seen, other, 1),
            Err(Error::LimitExceeded {
                actual: 2,
                maximum: 1,
                ..
            })
        ));
    }
}
