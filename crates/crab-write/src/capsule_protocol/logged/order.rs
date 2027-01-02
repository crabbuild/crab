//! What the origin has to show before each publication of one batch.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;

use crab_metadata::capsule_protocol::{AcceptedPublication, CapsuleRefState};

use super::{CapsuleRun, LogEntry, Result, WriteError};

/// Publications that share a run. Each ref head lists all of them.
pub(super) const RUN_PUBLICATIONS: usize = 64;
/// Leaf bytes that share a run. With its directory and ref pages the run stays below
/// the 1 MiB that maintenance and clones read with one request.
const RUN_BYTES: usize = 896 * 1024;

/// One accepted publication with its leaf, and the refs whose tips it needs.
///
/// A publication can need an earlier one of its batch in four ways:
///
/// - the evidence of a ref builds on the closure of another ref's tip,
/// - a commit reaches objects that only the leaf of another push packs, for example
///   when a merge brings in a branch,
/// - its pack holds a delta of an object that only the leaf of another push packs,
/// - a ref takes a name that another push had to delete first, such as `a/b` after `a`.
pub(super) struct Entry<'a> {
    pub(super) accepted: &'a AcceptedPublication,
    /// Nothing if the origin already holds the leaf.
    pub(super) leaf: Option<CapsuleRun>,
    /// Refs that have to show their latest earlier tip before this entry is visible, and
    /// that move on only afterwards.
    pub(super) lenders: BTreeSet<&'a str>,
}

impl<'a> Entry<'a> {
    /// Find what each of successive entries needs.
    pub(super) async fn read(entries: &[LogEntry<'a>]) -> Result<Vec<Self>> {
        let leaves = entries.iter().map(|entry| entry.leaf.cloned());
        let leaves = leaves.collect::<Vec<_>>();
        // Live installs have one entry. Keep the evidence checks, but do not
        // queue a blocking task for each small push in a burst.
        let small = match leaves.as_slice() {
            [Some(run)] => run.bytes().len() < super::INLINE_BYTES as usize,
            [None] => true,
            _ => false,
        };
        let find = move || {
            let sources = suppliers(&leaves)?;
            Ok::<_, WriteError>(leaves.into_iter().zip(sources))
        };
        let ordered = if small {
            find()?
        } else {
            tokio::task::spawn_blocking(find).await??
        };
        let mut moved = BTreeSet::new();
        let mut read = Vec::with_capacity(entries.len());
        for (entry, (leaf, suppliers)) in entries.iter().zip(ordered) {
            let accepted = entry.accepted;
            if leaf
                .as_ref()
                .is_some_and(|leaf| leaf.hash() != accepted.leaf.hash())
            {
                return Err(WriteError::CorruptObject {
                    path: "publication log".to_owned(),
                    reason: "a leaf differs from the one that its entry names".to_owned(),
                });
            }
            let mut lenders = BTreeSet::new();
            for update in &accepted.refs {
                lenders.extend(update.lender.as_deref());
                lenders.extend(conflicts(&update.name, &moved));
            }
            // The refs of one publication become visible together, so any of them will do.
            let suppliers = suppliers.into_iter();
            lenders
                .extend(suppliers.filter_map(|supplier| names(entries[supplier].accepted).next()));
            moved.extend(names(accepted));
            read.push(Self {
                accepted,
                leaf,
                lenders,
            });
        }
        Ok(read)
    }

    fn refs(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        names(self.accepted)
    }

    fn lenders(&self) -> impl Iterator<Item = &'a str> {
        self.lenders.iter().copied()
    }
}

fn names(accepted: &AcceptedPublication) -> impl Iterator<Item = &str> {
    accepted.refs.iter().map(|update| update.name.as_str())
}

/// Refs of `moved` that cannot exist beside `name`, so an earlier push deleted them.
fn conflicts<'a>(name: &str, moved: &BTreeSet<&'a str>) -> Vec<&'a str> {
    let parents = name.match_indices('/');
    let parents = parents.filter_map(|(end, _)| moved.get(&name[..end]));
    let folder = format!("{name}/");
    let children = moved.range::<str, _>((Bound::Excluded(folder.as_str()), Bound::Unbounded));
    let children = children.take_while(|child| child.starts_with(&folder));
    parents.chain(children).copied().collect()
}

/// For each leaf, the earlier ones that hold objects which it does not pack, but shows
/// or needs to decode its own.
fn suppliers(leaves: &[Option<CapsuleRun>]) -> Result<Vec<BTreeSet<usize>>> {
    let mut holders = HashMap::new();
    // Leaves that can hold any object, because nothing here lists theirs.
    let mut unlisted = BTreeSet::new();
    let mut suppliers = Vec::with_capacity(leaves.len());
    for (index, leaf) in leaves.iter().enumerate() {
        let Some(leaf) = leaf else {
            // Only the origin has this large leaf. It can need any earlier one.
            suppliers.push((0..index).collect());
            unlisted.insert(index);
            continue;
        };
        let packed = leaf.admission();
        let mut needed = BTreeSet::new();
        let mut is_unknown = false;
        let mut need = |oid: &str| -> Result<()> {
            let oid = object_id(oid)?;
            if packed.is_some_and(|packed| packed.object_members(&oid).is_some()) {
                return Ok(());
            }
            match holders.get(&oid) {
                Some(holder) => _ = needed.insert(*holder),
                None => is_unknown = true,
            }
            Ok(())
        };
        for capsule in leaf.capsules() {
            let Some(evidence) = capsule.visibility_delta()? else {
                continue;
            };
            for oid in evidence.edits().values().flat_map(|edit| &edit.added) {
                need(oid)?;
            }
        }
        // A delta can build on an older version, which no evidence has to add.
        for pack in leaf.git_packs() {
            for base in pack.external_delta_bases() {
                need(base)?;
            }
        }
        if is_unknown {
            needed.extend(&unlisted);
        }
        suppliers.push(needed);
        // Only later publications consult this index. A single push never
        // needs a map of the objects it packed.
        if index + 1 == leaves.len() {
            break;
        }
        match packed {
            Some(packed) => {
                for (oid, _) in packed.entries() {
                    holders.entry(*oid).or_insert(index);
                }
            }
            None if leaf.git_packs().is_empty() => {}
            None => _ = unlisted.insert(index),
        }
    }
    Ok(suppliers)
}

fn object_id(hex: &str) -> Result<[u8; 20]> {
    let oid = gix_hash::ObjectId::from_hex(hex.as_bytes()).ok();
    let oid = oid.and_then(|oid| oid.as_bytes().try_into().ok());
    oid.ok_or_else(|| WriteError::Internal("evidence names an invalid object".to_owned()))
}

/// Separate entries that have no order between them, directly or through others.
pub(super) fn parts(entries: Vec<Entry<'_>>) -> Vec<Vec<Entry<'_>>> {
    if entries.len() == 1 {
        return vec![entries];
    }
    fn first(links: &mut [usize], mut entry: usize) -> usize {
        while links[entry] != entry {
            links[entry] = links[links[entry]];
            entry = links[entry];
        }
        entry
    }
    // Every entry links to an earlier one of its part, up to the first.
    let mut links = (0..entries.len()).collect::<Vec<_>>();
    let mut latest = HashMap::new();
    let moved = entries.iter().flat_map(Entry::refs);
    let moved = moved.collect::<HashSet<_>>();
    for (index, entry) in entries.iter().enumerate() {
        // Many new refs can build on one that stays where it is.
        let lenders = entry.lenders().filter(|name| moved.contains(name));
        for name in entry.refs().chain(lenders) {
            if let Some(earlier) = latest.insert(name, index) {
                let (one, other) = (first(&mut links, earlier), first(&mut links, index));
                links[one.max(other)] = one.min(other);
            }
        }
    }
    let mut parts = BTreeMap::<_, Vec<_>>::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let part = first(&mut links, index);
        parts.entry(part).or_default().push(entry);
    }
    parts.into_values().collect()
}

/// Split the entries of a part into runs, in the order in which refs show them.
///
/// `shown` counts the leading entries of each ref that the origin already has.
pub(super) fn groups<'a>(
    entries: Vec<Entry<'a>>,
    mut shown: BTreeMap<&'a str, usize>,
) -> Result<Vec<Vec<Entry<'a>>>> {
    let mut groups = Vec::<Vec<Entry<'_>>>::new();
    let mut order = Order::default();
    for entry in entries {
        let refs = &entry.accepted.refs;
        let mut installed = 0;
        for moved in refs {
            if let Some(count) = shown.get_mut(moved.name.as_str())
                && *count > 0
            {
                *count -= 1;
                installed += 1;
            }
        }
        if installed == refs.len() {
            continue;
        }
        if installed > 0 {
            return Err(WriteError::Internal(
                "the origin shows only some refs of a logged publication".to_owned(),
            ));
        }
        let latest = order.latest(entry.refs(), entry.lenders());
        let group = match latest.filter(|last| shares_run(&groups[*last], &entry)) {
            Some(last) => last,
            None => {
                groups.push(Vec::new());
                groups.len() - 1
            }
        };
        order.insert(entry.refs(), entry.lenders(), group);
        groups[group].push(entry);
    }
    Ok(groups)
}

/// Whether one run can hold `next` behind the publications of `group`.
fn shares_run(group: &[Entry<'_>], next: &Entry<'_>) -> bool {
    let mut bytes = 0;
    for entry in group.iter().chain([next]) {
        match &entry.leaf {
            Some(leaf) => bytes += leaf.bytes().len(),
            None => return false,
        }
    }
    group.len() < RUN_PUBLICATIONS
        && bytes <= RUN_BYTES
        && group
            .first()
            .is_some_and(|first| first.refs().eq(next.refs()))
}

/// Heads that become visible together.
pub(super) struct Step<'a> {
    pub(super) heads: BTreeMap<&'a str, CapsuleRefState>,
    /// Refs whose tips these heads need, as in [`Entry::lenders`].
    pub(super) lenders: BTreeSet<&'a str>,
}

impl<'a> Step<'a> {
    /// Take the place of earlier steps that moved only refs of this one.
    ///
    /// An earlier step stays if it also moved another ref, or if a step between them
    /// has to follow it.
    pub(super) fn replace_earlier(&mut self, steps: &mut Vec<Step<'a>>) {
        let mut moved = BTreeSet::<&str>::new();
        let mut lent = BTreeSet::<&str>::new();
        for index in (0..steps.len()).rev() {
            let earlier = &steps[index];
            let mut refs = earlier
                .heads
                .keys()
                .map(|name| self.heads.contains_key(name));
            let is_free = moved.is_disjoint(&earlier.lenders)
                && !earlier.heads.keys().any(|name| lent.contains(name));
            if is_free && refs.clone().all(|shared| shared) {
                self.lenders.extend(steps.remove(index).lenders);
            } else if refs.any(|shared| shared) {
                break;
            } else {
                moved.extend(earlier.heads.keys().copied());
                lent.extend(&earlier.lenders);
            }
        }
    }
}

/// Where successive publications last moved each ref, or needed its tip.
#[derive(Default)]
struct Order<'a> {
    moved: HashMap<&'a str, usize>,
    lent: HashMap<&'a str, usize>,
}

impl<'a> Order<'a> {
    /// The latest place that a publication of `refs` must not come before.
    ///
    /// Each ref shows its publications in order. What needs the tip of a lender becomes
    /// visible after that tip, and before the lender moves on.
    fn latest(
        &self,
        refs: impl Iterator<Item = &'a str>,
        lenders: impl Iterator<Item = &'a str>,
    ) -> Option<usize> {
        let refs = refs.flat_map(|name| [self.moved.get(name), self.lent.get(name)]);
        let lenders = lenders.map(|name| self.moved.get(name));
        refs.chain(lenders).flatten().max().copied()
    }

    fn insert(
        &mut self,
        refs: impl Iterator<Item = &'a str>,
        lenders: impl Iterator<Item = &'a str>,
        place: usize,
    ) {
        for (places, names) in [
            (&mut self.moved, refs.collect::<Vec<_>>()),
            (&mut self.lent, lenders.collect()),
        ] {
            for name in names {
                let latest = places.entry(name).or_insert(place);
                *latest = place.max(*latest);
            }
        }
    }
}

/// Collect the steps that can become visible at the same time, first ones first.
pub(super) fn rounds(steps: Vec<Step<'_>>) -> Vec<Vec<Step<'_>>> {
    let mut rounds = Vec::<Vec<_>>::new();
    let mut order = Order::default();
    for step in steps {
        let refs = || step.heads.keys().copied();
        let lenders = || step.lenders.iter().copied();
        let round = order.latest(refs(), lenders()).map_or(0, |last| last + 1);
        order.insert(refs(), lenders(), round);
        if round == rounds.len() {
            rounds.push(Vec::new());
        }
        rounds[round].push(step);
    }
    rounds
}
