use super::*;
use crate::{
    path_state::{
        DEFAULT_MAX_PATH_STATE_BYTES, PathStateMutation, append_path_state, load_path_state,
        open_path_state, upload_path_state, verify_path_state,
    },
    split_commit_graph::{CommitGraphInput, append_paged_commit_graph},
};
use object_store::memory::InMemory;
use proptest::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};

const MAX_BYTES: u64 = DEFAULT_MAX_PATH_STATE_BYTES;

/// One commit of a test history by the positions of its parents.
#[derive(Debug, Clone)]
struct Change {
    parents: Vec<usize>,
    mutations: Vec<PathStateMutation>,
}

fn mutation(path: &str) -> PathStateMutation {
    PathStateMutation {
        path: path.as_bytes().to_vec(),
        present: true,
        reset: false,
    }
}

/// Commits that each follow the previous one and change the paths that `paths` returns.
fn line(commits: usize, paths: impl Fn(usize) -> Vec<String>) -> Vec<Change> {
    (0..commits)
        .map(|position| Change {
            parents: position.checked_sub(1).into_iter().collect(),
            mutations: paths(position).iter().map(|path| mutation(path)).collect(),
        })
        .collect()
}

/// Object IDs that sort like the positions, so ordinals equal positions.
fn oid(position: usize) -> [u8; 20] {
    let mut oid = [1; 20];
    oid[..4].copy_from_slice(&(position as u32).to_be_bytes());
    oid
}

fn inputs(changes: &[Change], positions: std::ops::Range<usize>) -> Vec<PathStateInput> {
    positions
        .map(|position| PathStateInput {
            oid: oid(position),
            first_parent: changes[position].parents.first().map(|parent| oid(*parent)),
            author: format!("author {}", position % 3).into_bytes(),
            author_seconds: position as i64,
            message: format!("change {position}").into_bytes(),
            mutations: changes[position].mutations.clone(),
        })
        .collect()
}

/// Continue a graph by the commits up to `end`, as the next Git state would.
fn graph(base: Option<&SplitCommitGraph>, changes: &[Change], end: usize) -> SplitCommitGraph {
    let first = base.map_or(0, |graph| graph.descriptor.commit_count as usize);
    let additions = (first..end)
        .map(|position| CommitGraphInput {
            oid: oid(position),
            tree_oid: [2; 20],
            commit_time: position as i64,
            parents: changes[position]
                .parents
                .iter()
                .map(|parent| oid(*parent))
                .collect(),
        })
        .collect();
    append_paged_commit_graph(
        base.cloned(),
        end as u64,
        "a".repeat(64),
        format!("{end:064x}"),
        &[oid(end - 1)],
        additions,
    )
    .unwrap()
    .unwrap()
    .into_graph(u64::MAX)
    .unwrap()
}

fn fixture() -> (Store, StoreLayout<Store>) {
    let store = Store::new(Arc::new(InMemory::new()));
    (store.clone(), StoreLayout::new(store, "resume".to_owned()))
}

/// Store the attribution of the first `end` commits and return its graph and descriptor.
async fn store_prefix(
    store: &Store,
    layout: &StoreLayout<Store>,
    changes: &[Change],
    end: usize,
) -> (SplitCommitGraph, String) {
    let graph = graph(None, changes, end);
    let write = append_path_state(None, &graph, inputs(changes, 0..end)).unwrap();
    upload_path_state(store, layout, &write, MAX_BYTES)
        .await
        .unwrap();
    (graph, write.descriptor_hash)
}

/// Append a history in parts to loaded, opened and continued indexes. The latter also
/// after they forgot all layers but the newest one, as in a build of a long history.
async fn compare_appends(changes: &[Change], lengths: &[usize]) {
    let (store, layout) = fixture();
    let mut stored = None::<(SplitCommitGraph, String)>;
    let mut continued = None::<PathStateIndex>;
    let mut first = 0;
    for length in lengths.iter().cycle() {
        let end = (first + length).min(changes.len());
        if first == end {
            break;
        }
        let new = inputs(changes, first..end);
        let graph = graph(stored.as_ref().map(|(graph, _)| graph), changes, end);
        let build = PathStateBuild::new(&graph);
        let continued_base = continued.take();
        let released = continued_base.clone().map(|base| base.released(0));
        let mut bases = vec![None, None, continued_base, released];
        if let Some((graph, hash)) = &stored {
            let loaded = load_path_state(&store, &layout, hash, graph, MAX_BYTES).await;
            let opened = open_path_state(&store, &layout, hash, graph, MAX_BYTES).await;
            (bases[0], bases[1]) = (Some(loaded.unwrap()), Some(opened.unwrap()));
        }
        let mut writes = Vec::new();
        for mut base in bases {
            if let Some(base) = &mut base {
                // No layer is so small that it is read whole.
                build
                    .read_parts(&store, &layout, base, &new, MAX_BYTES, 0)
                    .await
                    .unwrap();
            }
            writes.push(build.append(base, new.clone()).unwrap());
        }
        let hashes = writes.iter().map(|write| write.descriptor_hash.clone());
        assert_eq!(
            hashes.collect::<BTreeSet<_>>().len(),
            1,
            "commits {first}..{end}"
        );
        upload_path_state(&store, &layout, &writes[0], MAX_BYTES)
            .await
            .unwrap();
        stored = Some((graph, writes[0].descriptor_hash.clone()));
        continued = Some(writes.swap_remove(1).into_index());
        first = end;
    }
}

fn changes() -> impl Strategy<Value = Vec<Change>> {
    const PATHS: [&str; 9] = [
        "", "a", "a/b", "a/b/c", "a/b/d", "a/e", "f", "f/a/b", "f/g/h/i",
    ];
    let edit = (0..PATHS.len(), any::<bool>(), any::<bool>());
    let edits = prop::collection::vec(edit, 0..5);
    // Most commits follow the previous one. Some start anew or merge others.
    let distances = prop_oneof![
        6 => Just(vec![1_usize]),
        3 => prop::collection::vec(1_usize..9, 1..3),
        1 => Just(Vec::<usize>::new()),
    ];
    prop::collection::vec((distances, edits), 1..48).prop_map(|commits| {
        type Edit = (usize, bool, bool);
        let commit = |(position, (distances, edits)): (usize, (Vec<usize>, Vec<Edit>))| {
            let mut parents = Vec::new();
            for parent in distances
                .iter()
                .filter_map(|far| position.checked_sub(*far))
            {
                if !parents.contains(&parent) {
                    parents.push(parent);
                }
            }
            let mutations = edits
                .into_iter()
                .map(|(path, present, reset)| PathStateMutation {
                    present,
                    reset,
                    ..mutation(PATHS[path])
                });
            Change {
                parents,
                mutations: mutations.collect(),
            }
        };
        commits.into_iter().enumerate().map(commit).collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]
    #[test]
    fn an_opened_index_continues_like_a_loaded_one(
        changes in changes(),
        lengths in prop::collection::vec(1_usize..9, 1..6),
    ) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(compare_appends(&changes, &lengths));
    }
}

#[tokio::test]
async fn a_small_append_to_a_long_history_reads_few_of_its_pages() {
    // Every commit stores the child map of one large directory again.
    let changes = line(251, |position| match position {
        0 => (0..1_500).map(|name| format!("tree/name-{name}")).collect(),
        _ => vec!["tree".to_owned(), format!("tree/name-{position}")],
    });
    let bytes = Arc::new(AtomicU64::new(0));
    let requests = Arc::new(AtomicU64::new(0));
    let (read, asked) = (bytes.clone(), requests.clone());
    let (store, _) = fixture();
    let store = store
        .with_read_byte_observer(Arc::new(move |count| {
            read.fetch_add(count, Relaxed);
        }))
        .with_read_request_observer(Arc::new(move |_| {
            asked.fetch_add(1, Relaxed);
        }));
    let layout = StoreLayout::new(store.clone(), "resume".to_owned());
    let (old, hash) = store_prefix(&store, &layout, &changes, 250).await;
    let mut base = open_path_state(&store, &layout, &hash, &old, MAX_BYTES)
        .await
        .unwrap();
    let new = graph(Some(&old), &changes, 251);
    let build = PathStateBuild::new(&new);
    let added = inputs(&changes, 250..251);
    let stored = base.descriptor.layers[0].bytes;
    bytes.store(0, Relaxed);
    requests.store(0, Relaxed);
    build
        .read_stored(&store, &layout, &mut base, &added, MAX_BYTES)
        .await
        .unwrap();
    let (bytes, requests) = (bytes.load(Relaxed), requests.load(Relaxed));
    assert!(
        bytes * 10 < stored && requests <= 12,
        "{requests} requests read {bytes} of {stored} bytes"
    );
    build.append(Some(base), added).unwrap();
}

#[tokio::test]
async fn an_append_without_commits_reads_nothing() {
    let changes = line(3, |_| vec!["file".to_owned()]);
    let (store, layout) = fixture();
    let (graph, hash) = store_prefix(&store, &layout, &changes, 3).await;
    let requests = Arc::new(AtomicU64::new(0));
    let asked = requests.clone();
    let mut base = open_path_state(&store, &layout, &hash, &graph, MAX_BYTES)
        .await
        .unwrap();
    let observed = store.with_read_request_observer(Arc::new(move |_| {
        asked.fetch_add(1, Relaxed);
    }));
    PathStateBuild::new(&graph)
        .read_stored(&observed, &layout, &mut base, &[], MAX_BYTES)
        .await
        .unwrap();
    assert_eq!(requests.load(Relaxed), 0);
}

#[tokio::test]
async fn an_append_fails_on_a_missing_layer_that_it_reads() {
    let changes = line(3, |_| vec!["file".to_owned()]);
    let (store, layout) = fixture();
    let (old, hash) = store_prefix(&store, &layout, &changes, 2).await;
    let mut base = open_path_state(&store, &layout, &hash, &old, MAX_BYTES)
        .await
        .unwrap();
    let layer = layout.repo_path(&base.descriptor.layers[0].path);
    store.delete(&layer).await.unwrap();
    let graph = graph(Some(&old), &changes, 3);
    let build = PathStateBuild::new(&graph);
    let added = inputs(&changes, 2..3);
    let read = build.read_stored(&store, &layout, &mut base, &added, MAX_BYTES);
    assert!(read.await.is_err());
}

#[tokio::test]
async fn only_a_complete_check_finds_a_missing_layer_that_an_append_does_not_read() {
    // The second layer holds a copy of every node that the last commit changes.
    let changes = line(18, |_| vec!["file".to_owned()]);
    let (store, layout) = fixture();
    let (older, hash) = store_prefix(&store, &layout, &changes, 16).await;
    let base = load_path_state(&store, &layout, &hash, &older, MAX_BYTES)
        .await
        .unwrap();
    let old = graph(Some(&older), &changes, 17);
    let write = append_path_state(Some(base), &old, inputs(&changes, 16..17)).unwrap();
    upload_path_state(&store, &layout, &write, MAX_BYTES)
        .await
        .unwrap();
    let mut base = open_path_state(&store, &layout, &write.descriptor_hash, &old, MAX_BYTES)
        .await
        .unwrap();
    verify_path_state(&store, &layout, &base, &old, MAX_BYTES)
        .await
        .unwrap();
    let layer = layout.repo_path(&base.descriptor.layers[0].path);
    store.delete(&layer).await.unwrap();
    let new = graph(Some(&old), &changes, 18);
    let added = inputs(&changes, 17..18);
    let read = PathStateBuild::new(&new)
        .read_stored(&store, &layout, &mut base, &added, MAX_BYTES)
        .await;
    let check = verify_path_state(&store, &layout, &base, &old, MAX_BYTES).await;
    assert_eq!((read.is_ok(), check.is_ok()), (true, false));
}

#[tokio::test]
async fn an_index_refuses_a_graph_that_does_not_continue_its_own() {
    let changes = line(3, |_| vec!["file".to_owned()]);
    let (store, layout) = fixture();
    let (old, hash) = store_prefix(&store, &layout, &changes, 2).await;
    let base = load_path_state(&store, &layout, &hash, &old, MAX_BYTES)
        .await
        .unwrap();
    // The second commit now is a root, like after a rewrite that kept its ID.
    let mut others = changes.clone();
    others[1].parents.clear();
    let other = graph(None, &others, 3);
    assert!(append_path_state(Some(base), &other, inputs(&others, 2..3)).is_err());
}
