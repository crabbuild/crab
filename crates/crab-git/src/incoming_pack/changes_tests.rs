use std::collections::BTreeMap;

use gix_hash::ObjectId;
use proptest::prelude::*;

use super::*;

/// Names whose order depends on whether one of them is a directory.
const NAMES: [&str; 8] = [
    "a",
    "a-b",
    "a.b",
    "a0",
    "a0b",
    "b",
    "b.c",
    "long name of a file",
];
const MODES: [u16; 5] = [0o040000, 0o100644, 0o100755, 0o120000, 0o160000];

type Version = BTreeMap<usize, (usize, u8)>;

/// The entries of a version as Git writes them, in order.
fn written(version: &Version) -> Vec<Vec<u8>> {
    let mut entries = version
        .iter()
        .map(|(name, (mode, oid))| TreeEntryRef {
            name: NAMES[*name].as_bytes(),
            // An ID can hold zeros and even what looks like the next entry.
            oid: ObjectId::from_bytes_or_panic(&[&b"100644 a\0"[..], &[*oid; 11]].concat()),
            mode: MODES[*mode],
        })
        .collect::<Vec<_>>();
    entries.sort_by(TreeEntryRef::order);
    entries
        .iter()
        .map(|entry| {
            let start = format!("{:o} ", entry.mode).into_bytes();
            [&start, entry.name, b"\0", entry.oid.as_slice()].concat()
        })
        .collect()
}

/// The entries of one version that another one lacks.
fn lacking(entries: &[Vec<u8>], other: &[Vec<u8>]) -> Vec<u8> {
    let entries = entries.iter().filter(|entry| !other.contains(entry));
    entries.flatten().copied().collect()
}

proptest! {
    #[test]
    fn changes_are_the_entries_that_only_one_version_has(
        versions in prop::collection::vec(
            prop::collection::btree_map(0..NAMES.len(), (0..MODES.len(), 0..3_u8), 0..NAMES.len()),
            2..6,
        ),
    ) {
        let versions = versions.iter().map(written).collect::<Vec<_>>();
        let steps = versions
            .windows(2)
            .map(|pair| {
                let [old, new] = [&pair[0], &pair[1]].map(|entries| entries.concat());
                Changes::between(&old, &new, usize::MAX).unwrap()
            })
            .collect::<Vec<_>>();
        for (first, old) in versions.iter().enumerate() {
            for (last, new) in versions.iter().enumerate().skip(first) {
                let path = steps[first..last].iter();
                let changes = Changes::along(path.map(|step| (&*step.removed, &*step.added)));
                prop_assert_eq!(&*changes.removed, lacking(old, new));
                prop_assert_eq!(&*changes.added, lacking(new, old));
            }
        }
    }
}

#[test]
fn trees_with_little_in_common_have_no_changes() {
    let version = |oid| written(&(0..NAMES.len()).map(|name| (name, (1, oid))).collect()).concat();
    let (old, new) = (version(1), version(2));
    assert!(Changes::between(&old, &new, 2 * new.len()).is_some());
    assert!(Changes::between(&old, &new, 2 * new.len() - 1).is_none());
}
