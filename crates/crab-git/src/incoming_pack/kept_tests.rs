use std::io::Cursor;

use super::*;
use crate::incoming_pack::tests::{append, checksum, large, limits, no_base, pack, rewrite};

fn receive(wire: Vec<u8>, space: &ScratchSpace) -> IncomingPack {
    quarantine(Cursor::new(wire), space, limits(), || false, no_base).unwrap()
}

/// The first object is full, and each other one is a delta of the one before it.
fn chain(objects: u8, size: usize) -> Vec<Vec<u8>> {
    let longer = |n| [vec![b'a'; size], vec![b'b'; n]].concat();
    (0..usize::from(objects)).map(longer).collect()
}

fn delta(base: &[u8], byte: u8) -> (Header, Vec<u8>) {
    let base_id = object_id(Kind::Blob, base);
    (Header::RefDelta { base_id }, append(base, byte))
}

fn read(accepted: &IncomingPack, object: &[u8]) -> Result<Vec<u8>> {
    let oid = object_id(Kind::Blob, object);
    Ok(accepted.read_object(&oid)?.unwrap().data)
}

#[test]
fn bases_beyond_the_memory_for_waiting_objects_are_read_back() {
    // Each object of the chain gets a second delta, which is decoded only after all
    // that builds on the first one.
    let chain = chain(16, 20 * 1024);
    let mut entries = large();
    entries.push((Header::Blob, chain[0].clone()));
    let mut objects = chain.clone();
    for base in &chain[..15] {
        entries.extend([delta(base, b'c'), delta(base, b'b')]);
        objects.push([&base[..], b"c"].concat());
    }
    let wire = pack(&entries);
    let mut version_3 = wire[..wire.len() - 20].to_vec();
    version_3[7] = 3;
    for (wire, is_kept) in [(wire, true), (checksum(version_3), false)] {
        let temp = tempfile::tempdir().unwrap();
        let accepted = receive(wire, &ScratchSpace::new(temp.path(), limits()));
        assert_eq!(matches!(accepted.decoded, Decoded::Kept(_)), is_kept);
        for object in &objects {
            assert!(read(&accepted, object).unwrap() == *object);
        }
    }
}

#[test]
fn no_order_of_reads_stores_an_object_twice_or_builds_it_over_and_over() {
    let chain = chain(32, 40 * 1024);
    let mut entries = vec![(Header::Blob, chain[0].clone())];
    entries.extend(chain[..31].iter().map(|base| delta(base, b'b')));
    let temp = tempfile::tempdir().unwrap();
    let accepted = receive(pack(&entries), &ScratchSpace::new(temp.path(), limits()));
    let Decoded::Kept(pack) = &accepted.decoded else {
        panic!("a large pack is kept")
    };
    // Memory holds one of the objects. Each round asks for a base after its deltas.
    let stored = || pack.reader.lock().unwrap().decoded.size().unwrap();
    let before = stored();
    let rounds = [(); 4].map(|()| {
        for object in chain.iter().rev() {
            assert!(read(&accepted, object).unwrap() == *object);
        }
        stored()
    });
    let all = chain.iter().map(|object| object.len() as u64).sum::<u64>();
    assert!(before < rounds[3] && rounds[3] <= all + before);
    assert_eq!(rounds[2], rounds[3]);
}

#[test]
fn a_damaged_spool_fails_a_read_instead_of_changing_its_bytes() {
    let chain = chain(3, 600 * 1024);
    let entries = [
        (Header::Blob, chain[0].clone()),
        delta(&chain[0], b'b'),
        delta(&chain[1], b'b'),
    ];
    let temp = tempfile::tempdir().unwrap();
    let space = ScratchSpace::new(temp.path(), limits()).on_disk();
    let accepted = receive(pack(&entries), &space);
    let spool = accepted.directory.path().unwrap().join("inflated");
    let mut bytes = std::fs::read(&spool).unwrap();
    // The last byte is what the last delta adds.
    *bytes.last_mut().unwrap() = b'x';
    std::fs::write(&spool, bytes).unwrap();
    assert!(read(&accepted, &chain[1]).unwrap() == chain[1]);
    assert!(matches!(
        read(&accepted, &chain[2]),
        Err(IncomingPackError::Invalid("object identity mismatch"))
    ));
}

#[test]
fn trees_differ_as_the_deltas_between_them_tell() {
    // Versions of a directory: a chain of six, and one more that builds on the second.
    let version = |edits: &[u8]| {
        let entries = (0..40_u8).map(|name| {
            let oid = [if edits.contains(&name) { 2 } else { 1 }; 20];
            [format!("100644 {name:02}\0").as_bytes(), &oid].concat()
        });
        entries.collect::<Vec<_>>()
    };
    let versions = [
        version(&[]),
        version(&[3]),
        version(&[3, 7]),
        version(&[7]),
        version(&[7, 30]),
        version(&[0, 7, 30]),
        version(&[3, 39]),
    ];
    let bases = [None, Some(0), Some(1), Some(2), Some(3), Some(4), Some(1)];
    let trees = versions.each_ref().map(|entries| entries.concat());
    let mut entries = large();
    for (tree, base) in trees.iter().zip(bases) {
        entries.push(match base {
            None => (Header::Tree, tree.clone()),
            Some(base) => {
                let base_id = object_id(Kind::Tree, &trees[base]);
                (Header::RefDelta { base_id }, rewrite(&trees[base], tree))
            }
        });
    }
    let temp = tempfile::tempdir().unwrap();
    let accepted = receive(pack(&entries), &ScratchSpace::new(temp.path(), limits()));
    let oids = trees.each_ref().map(|tree| object_id(Kind::Tree, tree));
    let bytes = |node: &Node| {
        let entries = node.entries().map(|entry| (entry.name.to_vec(), entry.oid));
        entries.collect::<Vec<_>>()
    };
    let lacking = |entries: &[Vec<u8>], other: &[Vec<u8>]| {
        let entries = entries.iter().filter(|entry| !other.contains(entry));
        bytes(&Node::valid_tree(entries.flatten().copied().collect()))
    };
    for (old, before) in versions.iter().enumerate() {
        for (new, after) in versions.iter().enumerate() {
            let (removed, added) = accepted.difference(&oids[old], &oids[new]).unwrap();
            let expected = (lacking(before, after), lacking(after, before));
            assert_eq!((bytes(&removed), bytes(&added)), expected, "{old} {new}");
        }
    }
    let file = object_id(Kind::Blob, &large()[0].1);
    assert!(accepted.difference(&oids[0], &file).is_none());
}
