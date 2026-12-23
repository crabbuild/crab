//! Incoming commit ranges, checked against plain graph reachability.

use super::*;
use gix_hash::ObjectId;
use gix_object::Write as _;
use proptest::prelude::*;

/// Commits written straight to loose storage. Parents name earlier commits.
struct History {
    directory: tempfile::TempDir,
    database: gix_odb::Handle,
    commits: Vec<ObjectId>,
    parents: Vec<Vec<usize>>,
}

impl History {
    fn new(rows: impl IntoIterator<Item = (Vec<usize>, i64)>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("objects")).unwrap();
        let database = local_objects(directory.path()).unwrap();
        let mut history = Self {
            directory,
            database,
            commits: Vec::new(),
            parents: Vec::new(),
        };
        for (parents, date) in rows {
            history.commit(parents, date);
        }
        history
    }

    fn write(&self, kind: gix_object::Kind, body: &str) -> ObjectId {
        let objects = self.directory.path().join("objects");
        gix_odb::loose::Store::at(objects, gix_hash::Kind::Sha1, None)
            .write_buf(kind, body.as_bytes())
            .unwrap()
    }

    fn commit(&mut self, parents: Vec<usize>, date: i64) -> usize {
        let number = self.commits.len();
        let tree = ObjectId::empty_tree(gix_hash::Kind::Sha1);
        let edges = parents
            .iter()
            .map(|parent| format!("parent {}\n", self.commits[*parent]))
            .collect::<String>();
        let person = format!("Writer <writer@example.invalid> {date} +0000");
        let body = format!("tree {tree}\n{edges}author {person}\ncommitter {person}\n\n{number}\n");
        self.commits
            .push(self.write(gix_object::Kind::Commit, &body));
        self.parents.push(parents);
        number
    }

    fn ancestors(&self, tip: usize) -> BTreeSet<usize> {
        let mut seen = BTreeSet::new();
        let mut pending = vec![tip];
        while let Some(commit) = pending.pop() {
            if seen.insert(commit) {
                pending.extend(&self.parents[commit]);
            }
        }
        seen
    }

    /// Every commit `tip` reaches and `base` does not.
    fn incoming(&self, tip: usize, base: usize) -> BTreeSet<usize> {
        &self.ancestors(tip) - &self.ancestors(base)
    }

    fn range(&self, tip: usize, base: usize) -> Option<BTreeSet<usize>> {
        let range = commit_range(
            &self.database,
            &self.commits[tip].to_string(),
            &self.commits[base].to_string(),
        )?;
        let found =
            |(number, oid): (usize, &ObjectId)| range.contains(&oid.to_string()).then_some(number);
        Some(
            self.commits
                .iter()
                .enumerate()
                .filter_map(found)
                .collect::<BTreeSet<_>>(),
        )
    }
}

/// Up to three parents per commit, mostly recent ones, plus unrelated roots.
/// Each row also carries a number the tests turn into its date.
fn histories() -> impl Strategy<Value = Vec<(Vec<usize>, i64)>> {
    let distance = prop_oneof![3 => 1..4_usize, 1 => 1..24_usize];
    prop::collection::vec((prop::collection::vec(distance, 0..4), 0..3_i64), 2..24).prop_map(
        |rows| {
            rows.into_iter()
                .enumerate()
                .map(|(number, (distances, value))| {
                    let mut parents = distances
                        .into_iter()
                        .filter_map(|distance| number.checked_sub(distance))
                        .collect::<Vec<_>>();
                    parents.dedup();
                    (parents, value)
                })
                .collect()
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn commit_range_is_exact_when_no_parent_is_newer_than_its_child(rows in histories()) {
        // Zero steps give long runs of commits that share one second.
        let mut date = 0;
        let history = History::new(rows.into_iter().map(|(parents, step)| {
            date += step;
            (parents, date)
        }));
        let tip = history.commits.len() - 1;
        for base in 0..tip {
            prop_assert_eq!(history.range(tip, base), Some(history.incoming(tip, base)));
            prop_assert_eq!(history.range(base, tip), Some(history.incoming(base, tip)));
        }
    }

    #[test]
    fn skewed_dates_never_drop_an_incoming_commit(rows in histories()) {
        let history = History::new(rows);
        let tip = history.commits.len() - 1;
        for base in 0..tip {
            let range = history.range(tip, base).unwrap();
            prop_assert!(range.is_superset(&history.incoming(tip, base)));
            prop_assert!(range.is_subset(&history.ancestors(tip)));
        }
    }
}

#[test]
fn a_straight_line_needs_no_dates() {
    // Each child is a day older than its parent, as after a clock correction.
    let line = (0..12_i64).map(|number| {
        let parents = usize::try_from(number - 1).into_iter().collect();
        (parents, 1_700_000_000 - number * 86_400)
    });
    let history = History::new(line);
    assert_eq!(history.range(11, 0), Some((1..=11).collect()));
}

#[test]
fn a_range_past_its_read_limit_is_left_to_git() {
    let line = |length: usize| {
        (0..length).map(|number| (number.checked_sub(1).into_iter().collect::<Vec<_>>(), 1))
    };
    for (length, exact) in [(600, true), (MAX_RANGE_COMMITS + 1, false)] {
        // The side branch forks at the root, so the proof needs the whole line.
        let mut history = History::new(line(length));
        let side = history.commit(vec![0], 1);
        let tip = history.commit(vec![length - 1, side], 1);
        let expected = exact.then(|| BTreeSet::from([side, tip]));
        assert_eq!(history.range(tip, length - 1), expected, "{length}");
    }
}

#[test]
fn an_unproven_commit_leaves_the_range_to_git() {
    let mut history = History::new([(vec![], 1), (vec![0], 2), (vec![0], 2)]);
    let tip = history.commit(vec![1, 2], 3);
    let [_, base, side, merge] = history.commits[..] else {
        unreachable!()
    };
    let range = |database: &gix_odb::Handle, tip: ObjectId| {
        commit_range(database, &tip.to_string(), &base.to_string())
    };
    assert_eq!(history.range(tip, 1), Some(BTreeSet::from([2, 3])));

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let (from, to) = (base.to_string(), merge.to_string());
    let stopped = direct_commit_range(&history.database, &to, &from, &mut Vec::new(), &cancelled);
    assert_eq!(stopped, None, "cancelled");

    let tag = format!("object {merge}\ntype commit\ntag v1\n\nrelease\n");
    let tag = history.write(gix_object::Kind::Tag, &tag);
    assert_eq!(range(&history.database, tag), None, "annotated tag");

    let hex = side.to_string();
    let loose = history.directory.path().join("objects").join(&hex[..2]);
    let loose = loose.join(&hex[2..]);
    policy::remove_fixture_loose_object(&loose);
    let reopened = || local_objects(history.directory.path()).unwrap();
    assert_eq!(range(&reopened(), merge), None, "missing commit");

    let other = history.directory.path().join("objects").join(&from[..2]);
    std::fs::copy(other.join(&from[2..]), &loose).unwrap();
    assert_eq!(range(&reopened(), merge), None, "corrupt commit");
}
