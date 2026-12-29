use std::collections::{BTreeSet, HashMap};

use gix_hash::ObjectId;

use super::OperationContext;
use crate::budget::OperationBudget;
use crate::objects::SharedTree;
use crate::runtime::ObjectCacheKey;
use crate::{BudgetDimension, EntryKind, Error, Result};

const PREFETCH_PAIRS: usize = 1024;
const PREFETCH_DEPTH: usize = 8;

impl OperationContext {
    /// Batch verified tree reads across nearby first-parent comparisons.
    ///
    /// The caller selects tree IDs from the captured graph. Prefetch warms
    /// changed directory pairs. The comparison still verifies all required trees.
    pub async fn prefetch_comparison_trees(&self, roots: &[[ObjectId; 2]]) -> Result<()> {
        let mut pairs = roots
            .iter()
            .copied()
            .take(PREFETCH_PAIRS)
            .collect::<BTreeSet<_>>();
        for _ in 0..PREFETCH_DEPTH {
            if pairs.is_empty() {
                break;
            }
            let oids = pairs.iter().flatten().copied().collect::<BTreeSet<_>>();
            let trees = self.read_trees(oids).await?;
            let mut children = BTreeSet::new();
            'pairs: for [old, new] in pairs {
                self.ensure_active()?;
                let old = trees.get(&old).ok_or(Error::InternalInvariant {
                    invariant: "comparison tree batch omitted a base",
                })?;
                let new = trees.get(&new).ok_or(Error::InternalInvariant {
                    invariant: "comparison tree batch omitted a head",
                })?;
                let old_dirs = old
                    .iter()
                    .filter(|entry| entry.kind == EntryKind::Tree)
                    .map(|entry| (entry.name.as_ref(), entry.oid))
                    .collect::<HashMap<_, _>>();
                for entry in new.iter().filter(|entry| entry.kind == EntryKind::Tree) {
                    if let Some(&oid) = old_dirs.get(entry.name.as_ref())
                        && oid != entry.oid
                    {
                        children.insert([oid, entry.oid]);
                        if children.len() >= PREFETCH_PAIRS {
                            break 'pairs;
                        }
                    }
                }
            }
            pairs = children;
        }
        Ok(())
    }

    pub(crate) async fn read_trees(
        &self,
        oids: BTreeSet<ObjectId>,
    ) -> Result<HashMap<ObjectId, SharedTree>> {
        self.check_read_authority().await?;
        self.budget
            .charge(BudgetDimension::LogicalObjects, oids.len() as u64)
            .await?;
        let mut trees = HashMap::with_capacity(oids.len());
        let collect = |oid, tree| {
            trees.insert(oid, tree);
        };
        self.visit_trees_within(oids, &self.budget, collect).await?;
        Ok(trees)
    }

    /// Hand the trees to `visit`, one after the other and in no certain order.
    ///
    /// A decoded tree takes several times the memory of its object. What `visit` does not
    /// keep stays in the cache only, where it gives way to other reads.
    pub(super) async fn visit_trees_within(
        &self,
        oids: BTreeSet<ObjectId>,
        budget: &OperationBudget,
        mut visit: impl FnMut(ObjectId, SharedTree),
    ) -> Result<()> {
        let maximum = self.state.options.object_limits().max_object_bytes;
        let mut missing = Vec::new();
        for oid in oids {
            let key = ObjectCacheKey::new(&self.state.identity, self.state.generation, oid);
            if let Some(tree) = self.state.runtime.cached_tree(&key, maximum).await {
                visit(oid, tree);
            } else {
                missing.push(oid);
            }
        }
        if !missing.is_empty() {
            for object in Box::pin(self.read_objects_within(&missing, budget)).await? {
                let tree = self.parse_shared_tree(&object).await?;
                let key =
                    ObjectCacheKey::new(&self.state.identity, self.state.generation, object.oid);
                self.state
                    .runtime
                    .insert_tree(key, tree.clone(), object.data.len() as u64)
                    .await;
                visit(object.oid, tree);
            }
        }
        Ok(())
    }
}
