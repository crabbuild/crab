use proptest::prelude::*;

use super::*;

fn oid(number: usize) -> ObjectId {
    let mut oid = [0; 20];
    oid[..8].copy_from_slice(&number.to_be_bytes());
    ObjectId::from(oid)
}

/// A stored entry whose object has `bytes` bytes.
fn entry(number: usize, base: Option<usize>, bytes: u64) -> RemoteGitPackedEntry {
    RemoteGitPackedEntry {
        pack_id: Default::default(),
        base_locator: None,
        oid: oid(number),
        pack_offset: 0,
        header: Header::Blob,
        decompressed_size: bytes,
        header_size: 1,
        base_oid: base.map(oid),
        has_outside_base: false,
        bytes: Bytes::new(),
    }
}

/// Choose bases among `count` versions, of which the first is the newest. `stored` names
/// the deltas among them with their bases.
fn chosen(count: usize, stored: &[(usize, usize)], unfit: &[usize]) -> Vec<(usize, usize)> {
    let stored = stored.iter().copied().collect::<HashMap<_, _>>();
    let entries = (0..count).map(|number| entry(number, stored.get(&number).copied(), 1));
    let entries = entries.collect::<Vec<_>>();
    let unfit = (0..count).map(|number| unfit.contains(&number));
    let versions = (1..count).map(|older| VersionPair {
        newer: oid(older - 1),
        older: oid(older),
    });
    let links = choose(
        &entries,
        &unfit.collect::<Vec<_>>(),
        &versions.collect::<Vec<_>>(),
    );
    links.iter().map(|link| (link.entry, link.base)).collect()
}

#[test]
fn versions_build_on_the_nearest_newer_one_that_does_not_need_them() {
    const OUTSIDE: usize = 9;
    for (stored, unfit, expected) in [
        (&[][..], &[][..], &[(1, 0), (2, 1), (3, 2)][..]),
        // Its base goes out too, so this delta stays.
        (&[(1, 2)], &[], &[(2, 0), (3, 2)]),
        // It would close a circle with copies from other packs.
        (&[(1, 2)], &[1], &[(1, 0), (2, 1), (3, 2)]),
        (&[(2, OUTSIDE)], &[], &[(1, 0), (2, 1), (3, 2)]),
        // All newer versions build on the oldest one, which only the client can help.
        (&[(0, 1), (1, 2), (2, 3), (3, OUTSIDE)], &[], &[]),
    ] {
        assert_eq!(chosen(4, stored, unfit), expected, "{stored:?} {unfit:?}");
    }
}

#[test]
fn the_newest_commit_that_changed_a_version_tells_its_successor() {
    let entries = [0, 1, 2].map(|number| entry(number, None, 1));
    let pair = |newer, older| VersionPair {
        newer: oid(newer),
        older: oid(older),
    };
    // Objects that the response leaves out can't be bases.
    let versions = [pair(7, 2), pair(0, 2), pair(1, 2), pair(1, 7)];
    let links = choose(&entries, &[false; 3], &versions);
    assert_eq!(links, [Link { entry: 2, base: 0 }]);
}

#[test]
fn chains_end_before_they_are_too_long_for_a_client() {
    let links = chosen(120, &[], &[]).into_iter().collect::<HashMap<_, _>>();
    let longest = (0..120).map(|version| successors(Some(version), |at| links.get(at).copied()));
    let longest = longest.map(Iterator::count).max();
    // The base's chain and the version itself.
    assert_eq!(longest, Some(LONGEST_CHAIN + 1));
    // The first of them stays whole, and so does one that finds only too long chains.
    let whole = (0..120).filter(|version| !links.contains_key(version));
    assert_eq!(whole.collect::<Vec<_>>(), [0, LONGEST_CHAIN + CANDIDATES]);
}

proptest! {
    #[test]
    fn links_and_stored_deltas_form_no_circle(
        stored in prop::collection::vec(prop::option::of(0..24_usize), 20),
        versions in prop::collection::vec((0..24_usize, 0..24_usize), 0..60),
    ) {
        // Stored deltas that stay lead to later entries, so they form no circle themselves.
        let unfit = stored.iter().enumerate();
        let unfit = unfit.map(|(at, base)| base.is_some_and(|base| base <= at));
        let unfit = unfit.collect::<Vec<_>>();
        let entries = stored.iter().enumerate();
        let entries = entries.map(|(at, base)| entry(at, *base, 1)).collect::<Vec<_>>();
        let versions = versions.into_iter().map(|(newer, older)| VersionPair {
            newer: oid(newer),
            older: oid(older),
        });
        let links = choose(&entries, &unfit, &versions.collect::<Vec<_>>());

        let bases = stored.iter().zip(&unfit);
        let bases = bases.map(|(base, is_unfit)| base.filter(|base| !is_unfit && *base < 20));
        let mut bases = bases.collect::<Vec<_>>();
        for link in links {
            prop_assert_eq!(bases[link.entry].replace(link.base), None);
        }
        for start in 0..bases.len() {
            prop_assert!(successors(Some(start), |at| bases[*at]).take(21).count() <= 20);
        }
    }
}

#[test]
fn a_batch_counts_shared_objects_once_and_a_response_expands_only_so_much() {
    const HALF: u64 = EXPANDED_BYTES / 2;
    let sizes = [30, 20, 10, 70, 5, HALF, HALF];
    let entries = sizes.iter().enumerate();
    let entries = entries.map(|(at, bytes)| entry(at, None, *bytes));
    let entries = entries.collect::<Vec<_>>();
    let link = |(entry, base)| Link { entry, base };
    let links = [(1, 0), (2, 1), (3, 2), (6, 5), (4, 3)].map(link).to_vec();
    let batches = batches(&entries, links, 60).unwrap();
    let batches = batches.iter().map(|batch| {
        let links = batch.links.iter().map(|link| (link.entry, link.base));
        (links.collect::<Vec<_>>(), batch.bytes)
    });
    assert_eq!(
        batches.collect::<Vec<_>>(),
        [
            (vec![(1, 0), (2, 1)], 60),
            // Two objects can take more than a batch, but then they are alone in it.
            (vec![(3, 2)], 80),
            // The next two large ones would exceed the limit of the response.
            (vec![(4, 3)], 75),
        ]
    );
}

#[test]
fn a_new_entry_gives_the_older_object_and_needs_the_same_kind() {
    let object = |number, kind, data: String| RemoteGitObject {
        oid: oid(number),
        kind,
        data: data.into(),
        chain: None,
    };
    let lines = |last: &str| (0..99).map(|line| format!("{line}\n")).collect::<String>() + last;
    let newer = object(1, gix_object::Kind::Blob, lines("new"));
    let older = object(2, gix_object::Kind::Blob, lines("old"));
    let tree = object(3, gix_object::Kind::Tree, lines("old"));

    let written = delta_entry(&newer, &older).unwrap();
    let parsed = gix_pack::data::Entry::from_bytes(&written, 0, 20).unwrap();
    let base_id = newer.oid;
    assert_eq!(parsed.header, Header::RefDelta { base_id });
    let mut decoder = flate2::read::ZlibDecoder::new(&written[parsed.header_size()..]);
    let mut delta = Vec::new();
    io::Read::read_to_end(&mut decoder, &mut delta).unwrap();
    assert_eq!(delta.len() as u64, parsed.decompressed_size);
    let parsed = delta::parse(&delta, usize::MAX).unwrap();
    let applied = delta::apply(&newer.data, parsed, || false).unwrap();
    assert_eq!(applied, older.data);

    assert!(delta_entry(&newer, &tree).unwrap().is_empty());
}
