//! Packs whose directories are deltas of each other, as Git sends them.

use super::{visibility::Visibility, *};

/// Objects of a history in which a few entries of a large directory change each time.
fn history() -> (Vec<(Kind, Vec<u8>)>, ObjectId) {
    let mut objects = Vec::new();
    let mut known = HashSet::new();
    let mut add = |kind, data: Vec<u8>| {
        let oid = object_id(kind, &data);
        if known.insert(oid) {
            objects.push((kind, data));
        }
        oid
    };
    // Random enough, and the same each time.
    let mut state = 1_u64;
    let mut random = |below: u64| {
        state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        (state >> 33) % below
    };
    // Only a pack with this many bytes stays as it came.
    let large = [b'x', b'y'].map(|byte| add(Kind::Blob, vec![byte; 600 * 1024]));
    let start = add(Kind::Blob, b"start".to_vec());
    let name = |n: u64| format!("file{n:03}");
    // Git compares a directory as if its name ended in a slash.
    let mut files = (0..300)
        .map(|n| (name(n), ("100644", start)))
        .collect::<BTreeMap<_, _>>();
    let mut commits = Vec::new();
    for version in 0..120 {
        for edit in 0..1 + random(3) {
            let name = name(random(300));
            files.remove(&name);
            files.remove(&format!("{name}/"));
            let blob = format!("{version} {edit}").into_bytes();
            let (name, mode, oid) = match random(8) {
                0 => continue,
                1 => {
                    let blob = add(Kind::Blob, blob);
                    let directory = add(Kind::Tree, tree(&[("100644", b"inner", blob)]));
                    (format!("{name}/"), "40000", directory)
                }
                2 => (name, "160000", ObjectId::from([version + 1; 20])),
                3 => (name, "120000", add(Kind::Blob, blob)),
                4 => (name, "100755", start),
                _ => (name, "100644", add(Kind::Blob, blob)),
            };
            files.insert(name, (mode, oid));
        }
        let entries = files
            .iter()
            .map(|(name, (mode, oid))| (*mode, name.trim_end_matches('/').as_bytes(), *oid))
            .collect::<Vec<_>>();
        let directory = add(Kind::Tree, tree(&entries));
        let root = tree(&[
            ("100644", b"LICENSE", large[0]),
            ("100644", b"README", large[1]),
            ("40000", b"src", directory),
        ]);
        let root = add(Kind::Tree, root);
        let mut parents = commits.last().copied().into_iter().collect::<Vec<_>>();
        if version % 10 == 9 {
            parents.push(commits[commits.len() - 5]);
        }
        commits.push(add(Kind::Commit, commit(root, &parents, "version")));
    }
    let tip = commits[commits.len() - 1];
    (objects, tip)
}

/// Lets most versions of a directory build on one of the three packed before them.
fn bases(objects: &[(Kind, Vec<u8>)]) -> Vec<Option<usize>> {
    let mut versions: [Vec<usize>; 2] = Default::default();
    let bases = objects.iter().enumerate().map(|(position, (kind, data))| {
        let versions = match (kind, data.len()) {
            (Kind::Tree, 5000..) => &mut versions[0],
            (Kind::Tree, 80..) => &mut versions[1],
            _ => return None,
        };
        let count = versions.len();
        versions.push(position);
        (count % 25 != 0).then(|| versions[count - 1 - (count % 25 - 1).min(count % 3)])
    });
    bases.collect()
}

fn outcome(incoming: &IncomingPack, tip: ObjectId) -> String {
    let limits = GraphLimits {
        max_graph_steps: 1 << 30,
        max_read_bytes: 1 << 30,
        ..graph_limits()
    };
    let mut source = Visibility::default();
    let mut graph = ReceivedGraph::new(incoming);
    let plan = super::super::validate(
        &mut graph,
        &BTreeMap::new(),
        &[update("refs/heads/main", None, Some(tip))],
        policy,
        &mut source,
        limits,
        || false,
    );
    let closure = plan
        .is_ok()
        .then(|| super::super::plan_visibility(&mut graph, tip, &mut source, limits, || false));
    format!("{plan:?} {closure:?}")
}

#[test]
fn versions_of_directories_validate_like_full_ones() {
    let (mut objects, tip) = history();
    for _ in 0..2 {
        let bases = bases(&objects);
        let deltas = incoming_deltas(&objects, |position| bases[position]);
        let compared = bases.iter().zip(&objects).filter(|(base, (_, data))| {
            base.is_some_and(|base| {
                let [old, new] = [&objects[base].1, data].map(|tree| object_id(Kind::Tree, tree));
                deltas.difference(&old, &new).is_some()
            })
        });
        assert_eq!(compared.count(), bases.iter().flatten().count());
        let expected = outcome(&incoming(&objects), tip);
        assert!(expected.starts_with("Ok("));
        assert!(outcome(&deltas, tip) == expected);
        // Git packs the newest objects first. The large ones still have to lead.
        objects[2..].reverse();
    }
}

#[test]
fn a_missing_file_is_found_through_the_version_that_names_it() {
    let (objects, tip) = history();
    let is_file =
        |(_, (kind, data)): &(usize, &(Kind, Vec<u8>))| *kind == Kind::Blob && data.len() < 1000;
    let files = objects.iter().enumerate().filter(is_file);
    for (position, (kind, data)) in files.step_by(20) {
        let mut objects = objects.clone();
        objects.remove(position);
        let bases = bases(&objects);
        let deltas = incoming_deltas(&objects, |position| bases[position]);
        let missing = ReceivePlanError::Missing {
            oid: object_id(*kind, data),
        };
        assert!(outcome(&deltas, tip).starts_with(&format!("Err({missing:?})")));
    }
}
