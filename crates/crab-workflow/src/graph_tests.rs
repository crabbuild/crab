use super::*;
use crate::{Cmd, EnvSpec, Resources};

/// Build a minimal stage with the given name, deps, and outs.
fn make_stage(name: &str, deps: Vec<Dep>, outs: Vec<Out>) -> (StageName, Stage) {
    let stage_name = StageName::parse(name).expect("valid name in test fixture");
    let stage = Stage {
        name: stage_name.clone(),
        cmd: Cmd::Shell("true".into()),
        deps,
        outs,
        env: EnvSpec::Inherit,
        retry: None,
        timeout: None,
        wdir: None,
        persist: false,
        nondeterministic: false,
        hermetic: false,
        params: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        side_effects: false,
        on_cache_hit: None,
        resources: Resources::default(),
        frozen: false,
        desc: None,
        meta: None,
        condition: None,
    };
    (stage_name, stage)
}

#[test]
fn working_directory_paths_order_producers_before_consumers() {
    let mut producer = make_stage("produce", vec![], vec![file_out("out.txt")]);
    producer.1.wdir = Some("work".into());
    let consumer = make_stage("consume", vec![Dep::Path("work/out.txt".into())], vec![]);
    let stages = make_workflow(vec![producer, consumer]);
    let graph = Graph::build(&stages).unwrap();
    assert_eq!(
        graph
            .toposort()
            .iter()
            .map(StageName::as_str)
            .collect::<Vec<_>>(),
        vec!["produce", "consume"]
    );
}

#[test]
fn working_directory_output_ownership_uses_physical_paths() {
    let mut first = make_stage("first", vec![], vec![file_out("out.txt")]);
    first.1.wdir = Some("one".into());
    let mut second = make_stage("second", vec![], vec![file_out("out.txt")]);
    second.1.wdir = Some("two".into());
    assert!(Graph::build(&make_workflow(vec![first, second])).is_ok());
}

#[test]
fn working_directory_stage_out_uses_repository_relative_artifact_path() {
    let mut producer = make_stage("produce", vec![], vec![file_out("out.txt")]);
    producer.1.wdir = Some("work".into());
    let consumer = make_stage(
        "consume",
        vec![Dep::StageOut {
            stage: StageName::parse("produce").unwrap(),
            out: "work/out.txt".into(),
        }],
        vec![],
    );
    assert!(Graph::build(&make_workflow(vec![producer, consumer])).is_ok());
}

fn make_workflow(stages: Vec<(StageName, Stage)>) -> BTreeMap<StageName, Stage> {
    let mut map = BTreeMap::new();
    for (name, stage) in stages {
        map.insert(name, stage);
    }
    map
}

fn file_out(path: &str) -> Out {
    Out::new(PathBuf::from(path), OutKind::File)
}

fn dir_out(path: &str) -> Out {
    Out::new(PathBuf::from(path), OutKind::Directory)
}

fn path_dep(path: &str) -> Dep {
    Dep::Path(PathBuf::from(path))
}

#[test]
fn source_paths_follow_selected_producer_ownership_and_working_directories() {
    let mut producer = make_stage(
        "prepare",
        vec![path_dep("raw")],
        vec![dir_out("features"), file_out("ready.txt")],
    );
    producer.1.wdir = Some("work".into());
    let mut consumer = make_stage(
        "train",
        vec![
            path_dep("./features/train.csv"),
            path_dep("features_backup/data.csv"),
            Dep::StageOut {
                stage: producer.0.clone(),
                out: "work/ready.txt".into(),
            },
        ],
        Vec::new(),
    );
    consumer.1.wdir = Some("work".into());
    let selected = make_workflow(vec![producer, consumer.clone()]);
    assert_eq!(
        source_paths(&selected).unwrap(),
        BTreeSet::from([
            PathBuf::from("work/raw"),
            "work/features_backup/data.csv".into(),
        ])
    );
    assert_eq!(
        source_paths(&make_workflow(vec![consumer])).unwrap(),
        BTreeSet::from([
            PathBuf::from("work/features/train.csv"),
            "work/features_backup/data.csv".into(),
            "work/ready.txt".into(),
        ])
    );
}

#[test]
fn skipped_and_persistent_producers_do_not_remove_required_source_bytes() {
    for variant in 0..4 {
        let mut producer = make_stage("prepare", Vec::new(), vec![file_out("data.csv")]);
        match variant {
            0 => producer.1.frozen = true,
            1 => producer.1.condition = Some(crate::StageCondition::FileExists("enabled".into())),
            2 => producer.1.persist = true,
            _ => producer.1.outs[0].persist = true,
        }
        let consumer = make_stage("train", vec![path_dep("data.csv")], Vec::new());
        let selected = make_workflow(vec![producer, consumer]);
        assert_eq!(
            source_paths(&selected).unwrap(),
            BTreeSet::from([PathBuf::from("data.csv")])
        );
    }
}

#[test]
fn linear_chain_toposorts_in_order() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
        make_stage("c", vec![path_dep("b.out")], vec![file_out("c.out")]),
    ]);
    let graph = Graph::build(&wf).expect("linear DAG builds");
    let order: Vec<String> = graph
        .toposort()
        .into_iter()
        .map(|n| n.as_str().to_owned())
        .collect();
    assert_eq!(order, vec!["a".to_owned(), "b".into(), "c".into()]);
}

#[test]
fn diamond_dag_puts_root_first_and_sink_last() {
    // a to b, a to c, b to d, c to d.
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
        make_stage("c", vec![path_dep("a.out")], vec![file_out("c.out")]),
        make_stage(
            "d",
            vec![path_dep("b.out"), path_dep("c.out")],
            vec![file_out("d.out")],
        ),
    ]);
    let graph = Graph::build(&wf).expect("diamond DAG builds");
    let order = graph.toposort();
    let names: Vec<&str> = order.iter().map(|n| n.as_str()).collect();
    assert_eq!(names.first().copied(), Some("a"));
    assert_eq!(names.last().copied(), Some("d"));
    // Middle layer is alphabetical for determinism.
    assert_eq!(names[1..3], ["b", "c"]);
}

#[test]
fn simple_cycle_is_rejected() {
    // a to b, b to a.
    let wf = make_workflow(vec![
        make_stage("a", vec![path_dep("b.out")], vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
    ]);
    let err = Graph::build(&wf).expect_err("cycle should fail");
    match err {
        WorkflowError::WorkflowCycle { stages } => {
            let set: BTreeSet<String> = stages.into_iter().collect();
            assert!(set.contains("a"));
            assert!(set.contains("b"));
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn self_loop_is_rejected() {
    let wf = make_workflow(vec![make_stage(
        "a",
        vec![path_dep("a.out")],
        vec![file_out("a.out")],
    )]);
    let err = Graph::build(&wf).expect_err("self-loop should fail");
    match err {
        WorkflowError::WorkflowCycle { stages } => {
            assert!(
                stages.contains(&"a".to_owned()),
                "cycle missing 'a': {stages:?}"
            );
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn duplicate_out_path_across_stages_is_rejected() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("shared.out")]),
        make_stage("b", Vec::new(), vec![file_out("shared.out")]),
    ]);
    let err = Graph::build(&wf).expect_err("duplicate out should fail");
    match err {
        WorkflowError::WorkflowDuplicateOutput {
            first,
            second,
            path,
        } => {
            // BTreeMap iteration fixes order by stage name;
            // 'a' is inserted first, 'b' second.
            assert_eq!(first, "a");
            assert_eq!(second, "b");
            assert_eq!(path, PathBuf::from("shared.out"));
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn stage_out_dep_pointing_at_missing_stage_is_rejected() {
    let missing = StageName::parse("ghost").unwrap();
    let wf = make_workflow(vec![make_stage(
        "consumer",
        vec![Dep::StageOut {
            stage: missing,
            out: PathBuf::from("x.bin"),
        }],
        Vec::new(),
    )]);
    let err = Graph::build(&wf).expect_err("missing producer should fail");
    assert!(
        matches!(err, WorkflowError::WorkflowUndefinedOut { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn stage_out_dep_pointing_at_undeclared_out_is_rejected() {
    let producer = StageName::parse("producer").unwrap();
    let wf = make_workflow(vec![
        make_stage("producer", Vec::new(), vec![file_out("real.out")]),
        make_stage(
            "consumer",
            vec![Dep::StageOut {
                stage: producer,
                out: PathBuf::from("phantom.out"),
            }],
            Vec::new(),
        ),
    ]);
    let err = Graph::build(&wf).expect_err("undeclared out should fail");
    match err {
        WorkflowError::WorkflowUndefinedOut { consumer, out } => {
            assert_eq!(consumer, "consumer");
            assert!(
                out.contains("phantom.out"),
                "out string missing path: {out}"
            );
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn path_matching_infers_file_edge() {
    let wf = make_workflow(vec![
        make_stage("producer", Vec::new(), vec![file_out("data/clean.csv")]),
        make_stage(
            "consumer",
            vec![path_dep("data/clean.csv")],
            vec![file_out("summary.html")],
        ),
    ]);
    let graph = Graph::build(&wf).expect("file edge inference");
    let consumer = StageName::parse("consumer").unwrap();
    let producers = graph.producers_of(&consumer);
    assert_eq!(
        producers
            .into_iter()
            .map(|n| n.as_str().to_owned())
            .collect::<Vec<_>>(),
        vec!["producer".to_owned()]
    );
}

#[test]
fn directory_out_matches_descendant_path_dep() {
    let wf = make_workflow(vec![
        make_stage("producer", Vec::new(), vec![dir_out("data")]),
        make_stage(
            "consumer",
            vec![path_dep("data/clean.csv")],
            vec![file_out("summary.html")],
        ),
    ]);
    let graph = Graph::build(&wf).expect("directory edge inference");
    let consumer = StageName::parse("consumer").unwrap();
    let producers = graph.producers_of(&consumer);
    assert_eq!(
        producers
            .into_iter()
            .map(|n| n.as_str().to_owned())
            .collect::<Vec<_>>(),
        vec!["producer".to_owned()]
    );
}

#[test]
fn dep_with_leading_dot_normalizes_for_matching() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("data/x.bin")]),
        // Dep uses `./data/x.bin`; normalizer strips `./`.
        make_stage("b", vec![path_dep("./data/x.bin")], Vec::new()),
    ]);
    let graph = Graph::build(&wf).expect("normalized edge inference");
    let b = StageName::parse("b").unwrap();
    let producers = graph.producers_of(&b);
    assert_eq!(
        producers
            .into_iter()
            .map(|n| n.as_str().to_owned())
            .collect::<Vec<_>>(),
        vec!["a".to_owned()]
    );
}

#[test]
fn disconnected_stages_both_appear_in_toposort() {
    let wf = make_workflow(vec![
        make_stage("alpha", Vec::new(), vec![file_out("alpha.out")]),
        make_stage("bravo", Vec::new(), vec![file_out("bravo.out")]),
    ]);
    let graph = Graph::build(&wf).expect("disconnected DAG builds");
    let order = graph.toposort();
    let names: Vec<&str> = order.iter().map(|n| n.as_str()).collect();
    assert_eq!(names, vec!["alpha", "bravo"]);
}

#[test]
fn external_deps_do_not_create_edges() {
    let url_dep = Dep::Url {
        url: "https://example.com/blob".into(),
        digest: Some("b3:0".into()),
    };
    let wf = make_workflow(vec![make_stage("alpha", vec![url_dep], Vec::new())]);
    let graph = Graph::build(&wf).expect("external-only DAG builds");
    let alpha = StageName::parse("alpha").unwrap();
    assert!(graph.producers_of(&alpha).is_empty());
}

#[test]
fn consumers_and_producers_are_deterministic() {
    // a to b, a to c. Both calls should yield sorted names.
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], Vec::new()),
        make_stage("c", vec![path_dep("a.out")], Vec::new()),
    ]);
    let graph = Graph::build(&wf).expect("fanout DAG builds");
    let a = StageName::parse("a").unwrap();
    let c = graph.consumers_of(&a);
    let names: Vec<&str> = c.iter().map(|n| n.as_str()).collect();
    assert_eq!(names, vec!["b", "c"]);
}

// Generators build random DAGs constrained to be acyclic by
// construction: stages are emitted in a fixed left-to-right
// order, and each stage's deps may only point at earlier
// stages. Injected back-edges (for the cycle-rejection
// property) violate that invariant on purpose.

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(16))]

    /// Toposort respects every declared edge: for every
    /// `(producer, consumer)` pair in the graph, the producer
    /// must appear before the consumer in the returned order.
    #[test]
    fn prop_random_dag_toposort_respects_edges(spec in arb_dag(2..12usize)) {
        let wf = spec.to_stages();
        let graph = Graph::build(&wf).expect("acyclic DAG builds");
        let order = graph.toposort();
        let positions: BTreeMap<StageName, usize> = order
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i))
            .collect();
        for (producer_idx, consumer_idx) in &spec.edges {
            let producer = spec.name(*producer_idx);
            let consumer = spec.name(*consumer_idx);
            let p_pos = positions.get(&producer).copied().unwrap_or(usize::MAX);
            let c_pos = positions.get(&consumer).copied().unwrap_or(usize::MAX);
            proptest::prop_assert!(
                p_pos < c_pos,
                "edge {} to {} but positions were {p_pos}/{c_pos}",
                producer.as_str(),
                consumer.as_str()
            );
        }
        // Sanity: every node appears exactly once.
        proptest::prop_assert_eq!(order.len(), spec.node_count);
    }

    /// Injecting a back-edge that mirrors an existing
    /// forward edge turns an acyclic DAG into a cyclic one;
    /// the builder must reject.
    #[test]
    fn prop_injected_backedge_is_rejected(
        spec in arb_dag(3..10usize),
        pick in 0u16..1024,
    ) {
        // Need at least one forward edge to mirror into a
        // back-edge. Skip otherwise; no cycle possible.
        proptest::prop_assume!(!spec.edges.is_empty());
        let (producer, consumer) = spec.edges[(pick as usize) % spec.edges.len()];
        let mut with_cycle = spec.clone();
        // Add `consumer to producer` on top of the existing
        // `producer to consumer`, guaranteeing a 2-cycle.
        with_cycle.edges.push((consumer, producer));
        let wf = with_cycle.to_stages();
        let err = Graph::build(&wf).expect_err("cycle must be rejected");
        proptest::prop_assert!(
            matches!(err, WorkflowError::WorkflowCycle { .. }),
            "expected WorkflowCycle, got {err}"
        );
    }
}

/// Compact DAG description: stages are numbered 0..node_count,
/// and each edge is a `(producer_idx, consumer_idx)` pair with
/// `producer_idx < consumer_idx`. Stage names are synthesized
/// deterministically so proptest shrinking stays meaningful.
#[derive(Debug, Clone)]
struct DagSpec {
    node_count: usize,
    edges: Vec<(usize, usize)>,
}

impl DagSpec {
    fn name(&self, idx: usize) -> StageName {
        StageName::parse(&format!("s{idx:03}")).expect("synthesized name is valid")
    }

    fn to_stages(&self) -> BTreeMap<StageName, Stage> {
        let mut stages = Vec::with_capacity(self.node_count);
        // Collect inbound edges per consumer so each stage
        // can be built with its full dep list.
        let mut inbound: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (p, c) in &self.edges {
            inbound.entry(*c).or_default().push(*p);
        }
        for i in 0..self.node_count {
            let name = self.name(i);
            let out_path = PathBuf::from(format!("out/s{i:03}.bin"));
            let deps: Vec<Dep> = inbound
                .get(&i)
                .map(|producers| {
                    producers
                        .iter()
                        .map(|p| Dep::Path(PathBuf::from(format!("out/s{p:03}.bin"))))
                        .collect()
                })
                .unwrap_or_default();
            let stage = Stage {
                name: name.clone(),
                cmd: Cmd::Shell("true".into()),
                deps,
                outs: vec![Out::new(out_path, OutKind::File)],
                env: EnvSpec::Inherit,
                retry: None,
                timeout: None,
                wdir: None,
                persist: false,
                nondeterministic: false,
                hermetic: false,
                params: Vec::new(),
                metrics: Vec::new(),
                plots: Vec::new(),
                side_effects: false,
                on_cache_hit: None,
                resources: Resources::default(),
                frozen: false,
                desc: None,
                meta: None,
                condition: None,
            };
            stages.push((name, stage));
        }
        make_workflow(stages)
    }
}

fn arb_dag(
    node_range: std::ops::Range<usize>,
) -> impl proptest::prelude::Strategy<Value = DagSpec> {
    use proptest::prelude::*;

    (node_range)
        .prop_flat_map(|node_count| {
            // For each pair `(producer, consumer)` with
            // `producer < consumer`, flip a bit to include it
            // in the edge set. Keeps the generator
            // shrink-friendly and guarantees acyclicity.
            let total_pairs = node_count * node_count.saturating_sub(1) / 2;
            (
                Just(node_count),
                proptest::collection::vec(any::<bool>(), total_pairs),
            )
        })
        .prop_map(|(node_count, bits)| {
            let mut edges = Vec::new();
            let mut cursor = 0;
            for consumer in 1..node_count {
                for producer in 0..consumer {
                    if bits.get(cursor).copied().unwrap_or(false) {
                        edges.push((producer, consumer));
                    }
                    cursor += 1;
                }
            }
            DagSpec { node_count, edges }
        })
}
