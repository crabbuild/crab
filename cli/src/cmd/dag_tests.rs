use super::*;
use crate::workflow::stage::{Cmd, Dep, EnvSpec, Out, OutKind, Resources, Stage};
use crab_workflow::{Defaults, Workflow};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn make_stage(name: &str, deps: Vec<Dep>, outs: Vec<Out>) -> (StageName, Stage) {
    let stage_name = StageName::parse(name).expect("valid name");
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

fn make_workflow(stages: Vec<(StageName, Stage)>) -> Workflow {
    let mut map = BTreeMap::new();
    for (name, stage) in stages {
        map.insert(name, stage);
    }
    Workflow {
        params: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        plot_configs: Vec::new(),
        artifacts: crab_workflow::ArtifactMetadata::default(),
        defaults: Defaults::default(),
        stages: map,
        workflow_membership: BTreeMap::new(),
    }
}

fn file_out(path: &str) -> Out {
    Out::new(PathBuf::from(path), OutKind::File)
}

fn path_dep(path: &str) -> Dep {
    Dep::Path(PathBuf::from(path))
}

fn all_selected(graph: &Graph) -> BTreeSet<StageName> {
    graph.stages().cloned().collect()
}

fn stage_view(graph: &Graph, workflow: &Workflow) -> DagView {
    build_stage_view(graph, workflow, &all_selected(graph), false)
}

fn stage_names(set: &BTreeSet<StageName>) -> Vec<&str> {
    set.iter().map(StageName::as_str).collect()
}

/// Three-stage linear DAG renders each stage on its own line
/// with a single `└─` incoming-dep row for the two non-source
/// stages and `(no deps)` for the root.
#[test]
fn ascii_renders_linear_three_stage_dag() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
        make_stage("c", vec![path_dep("b.out")], vec![file_out("c.out")]),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    let ascii = render_ascii(&view);
    let expected = "a\n└─ (no deps)\nb\n└─ a\nc\n└─ b\n";
    assert_eq!(ascii, expected);
}

/// Source stages without any upstream deps render the
/// placeholder line so the reader can tell the difference
/// between an empty rendering and a declared-but-root stage.
#[test]
fn ascii_marks_source_stages_with_no_deps_placeholder() {
    let wf = make_workflow(vec![make_stage("alone", Vec::new(), Vec::new())]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    let ascii = render_ascii(&view);
    assert_eq!(ascii, "alone\n└─ (no deps)\n");
}

/// Diamond DAG (`a → b`, `a → c`, `b → d`, `c → d`) renders in
/// Mermaid as four nodes and four edges, with deterministic
/// edge ordering (alphabetical on the producer side).
#[test]
fn mermaid_renders_diamond_dag_with_all_edges() {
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
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    let mermaid = render_mermaid(&view);
    // Header + four node declarations + four edges.
    let expected = "graph TD\n\
            \x20\x20\x20\x20node1[\"a\"]\n\
            \x20\x20\x20\x20node2[\"b\"]\n\
            \x20\x20\x20\x20node3[\"c\"]\n\
            \x20\x20\x20\x20node4[\"d\"]\n\
            \x20\x20\x20\x20node1 --> node2\n\
            \x20\x20\x20\x20node1 --> node3\n\
            \x20\x20\x20\x20node2 --> node4\n\
            \x20\x20\x20\x20node3 --> node4\n";
    assert_eq!(mermaid, expected);
}

/// A stage with two producers renders both incoming edges in
/// ASCII mode with `├─` for all but the last.
#[test]
fn ascii_uses_branch_glyph_for_multiple_producers() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", Vec::new(), vec![file_out("b.out")]),
        make_stage("c", vec![path_dep("a.out"), path_dep("b.out")], Vec::new()),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    let ascii = render_ascii(&view);
    // `c` has two producers; `a` comes before `b` alphabetically.
    assert!(
        ascii.contains("c\n├─ a\n└─ b\n"),
        "ascii missing branch layout: {ascii}"
    );
}

/// The JSON payload mirrors the graph: stages in topo order,
/// edges sorted by (from, to), both deterministic across runs.
#[test]
fn payload_stage_and_edge_ordering_is_deterministic() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
        make_stage("c", vec![path_dep("a.out")], vec![file_out("c.out")]),
        make_stage("d", vec![path_dep("b.out"), path_dep("c.out")], Vec::new()),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    let payload = build_payload(&view);
    let stage_names: Vec<&str> = payload.stages.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(stage_names, vec!["a", "b", "c", "d"]);
    let edges: Vec<(&str, &str)> = payload
        .edges
        .iter()
        .map(|e| (e.from.as_str(), e.to.as_str()))
        .collect();
    assert_eq!(edges, vec![("a", "b"), ("a", "c"), ("b", "d"), ("c", "d")]);
    // All stages default to cpu=1, gpu=0, memory=0.
    for stage in &payload.stages {
        assert_eq!(stage.resources.cpu, 1);
        assert_eq!(stage.resources.gpu, 0);
        assert_eq!(stage.resources.memory_bytes, 0);
        assert!(!stage.expanded, "non-expanded stage marked expanded");
    }
}

/// The JSON payload marks expanded stages with `expanded: true`.
#[test]
fn payload_marks_expanded_stages() {
    let wf = make_workflow(vec![
        make_stage("ingest", Vec::new(), vec![file_out("raw.csv")]),
        make_stage(
            "preprocess@raw_a",
            vec![path_dep("raw.csv")],
            vec![file_out("clean_a.csv")],
        ),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    let payload = build_payload(&view);
    let ingest = payload.stages.iter().find(|s| s.name == "ingest").unwrap();
    assert!(!ingest.expanded);
    let expanded = payload
        .stages
        .iter()
        .find(|s| s.name == "preprocess@raw_a")
        .unwrap();
    assert!(expanded.expanded);
}

/// Mermaid node IDs are internal and deterministic, so labels
/// that would collide after punctuation escaping still render as
/// distinct nodes.
#[test]
fn mermaid_ids_do_not_collide_after_label_sanitization() {
    let view = DagView {
        nodes: vec![
            DagNode {
                name: "a-b".to_owned(),
                expanded: false,
                resources: default_dag_resources(),
                desc: None,
            },
            DagNode {
                name: "a_b".to_owned(),
                expanded: false,
                resources: default_dag_resources(),
                desc: None,
            },
        ],
        edges: Vec::new(),
    };
    let ids = mermaid_node_ids(&view);
    assert_ne!(ids.get("a-b"), ids.get("a_b"));
}

/// An empty workflow renders `(empty workflow)` in ASCII and a
/// bare `graph TD` header in Mermaid. Both avoid emitting an
/// unterminated tree.
#[test]
fn empty_workflow_renders_cleanly_in_both_formats() {
    let wf = make_workflow(Vec::new());
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    assert_eq!(render_ascii(&view), "(empty workflow)\n");
    assert_eq!(render_mermaid(&view), "graph TD\n");
}

/// Expanded stages (from foreach/matrix) appear as individual
/// nodes in the DAG with an `[expanded]` annotation in ASCII
/// output and proper Mermaid node IDs with `@` escaped.
#[test]
fn expanded_stages_appear_as_individual_nodes() {
    let wf = make_workflow(vec![
        make_stage(
            "ingest",
            Vec::new(),
            vec![file_out("raw_a.csv"), file_out("raw_b.csv")],
        ),
        make_stage(
            "preprocess@raw_a",
            vec![path_dep("raw_a.csv")],
            vec![file_out("clean_a.csv")],
        ),
        make_stage(
            "preprocess@raw_b",
            vec![path_dep("raw_b.csv")],
            vec![file_out("clean_b.csv")],
        ),
        make_stage(
            "train",
            vec![path_dep("clean_a.csv"), path_dep("clean_b.csv")],
            Vec::new(),
        ),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);

    // ASCII: expanded stages carry the [expanded] annotation.
    let ascii = render_ascii(&view);
    assert!(
        ascii.contains("preprocess@raw_a [expanded]\n"),
        "expanded annotation missing for preprocess@raw_a:\n{ascii}"
    );
    assert!(
        ascii.contains("preprocess@raw_b [expanded]\n"),
        "expanded annotation missing for preprocess@raw_b:\n{ascii}"
    );
    // Non-expanded stages do NOT carry the annotation.
    assert!(
        ascii.contains("ingest\n"),
        "ingest should not have [expanded]:\n{ascii}"
    );
    assert!(
        ascii.contains("train\n"),
        "train should not have [expanded]:\n{ascii}"
    );

    // Mermaid: internal node IDs stay simple while labels preserve `@`.
    let mermaid = render_mermaid(&view);
    assert!(
        mermaid.contains("[\"preprocess@raw_a\"]"),
        "expanded stage label missing:\n{mermaid}"
    );
    assert!(
        mermaid.contains("[\"preprocess@raw_b\"]"),
        "expanded stage label missing:\n{mermaid}"
    );
    // Edges use the generated node IDs in topological node order.
    assert!(
        mermaid.contains("node1 --> node2"),
        "edge to expanded stage missing:\n{mermaid}"
    );
    assert!(
        mermaid.contains("node1 --> node3"),
        "edge to expanded stage missing:\n{mermaid}"
    );
    assert!(
        mermaid.contains("node2 --> node4"),
        "edge from expanded stage missing:\n{mermaid}"
    );
    assert!(
        mermaid.contains("node3 --> node4"),
        "edge from expanded stage missing:\n{mermaid}"
    );
}

/// A target without `--full` selects the target stage and its
/// ancestors, matching DVC's focused DAG behavior.
#[test]
fn target_defaults_to_ancestors() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
        make_stage("c", vec![path_dep("b.out")], vec![file_out("c.out")]),
        make_stage("d", vec![path_dep("b.out")], vec![file_out("d.out")]),
        make_stage("e", Vec::new(), vec![file_out("e.out")]),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let args = DagArgs {
        target: Some("c".to_owned()),
        ..DagArgs::default()
    };
    let selected = selected_stages(&args, &graph, &wf).unwrap();
    assert_eq!(stage_names(&selected), vec!["a", "b", "c"]);
}

/// `--full` expands a target to the whole connected pipeline,
/// including downstream stages but not disconnected workflows.
#[test]
fn full_target_selects_connected_component() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
        make_stage("c", vec![path_dep("b.out")], vec![file_out("c.out")]),
        make_stage("d", vec![path_dep("b.out")], vec![file_out("d.out")]),
        make_stage("e", Vec::new(), vec![file_out("e.out")]),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let args = DagArgs {
        full: true,
        target: Some("b".to_owned()),
        ..DagArgs::default()
    };
    let selected = selected_stages(&args, &graph, &wf).unwrap();
    assert_eq!(stage_names(&selected), vec!["a", "b", "c", "d"]);
}

/// Collapsing foreach/matrix expansions merges expanded nodes
/// to their base stage name and deduplicates repeated edges.
#[test]
fn stage_view_collapses_expanded_names() {
    let wf = make_workflow(vec![
        make_stage(
            "ingest",
            Vec::new(),
            vec![file_out("raw_a.csv"), file_out("raw_b.csv")],
        ),
        make_stage(
            "preprocess@raw_a",
            vec![path_dep("raw_a.csv")],
            vec![file_out("clean_a.csv")],
        ),
        make_stage(
            "preprocess@raw_b",
            vec![path_dep("raw_b.csv")],
            vec![file_out("clean_b.csv")],
        ),
        make_stage(
            "train",
            vec![path_dep("clean_a.csv"), path_dep("clean_b.csv")],
            Vec::new(),
        ),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = build_stage_view(&graph, &wf, &all_selected(&graph), true);
    let names: Vec<&str> = view.nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(names, vec!["ingest", "preprocess", "train"]);
    let edges: Vec<(&str, &str)> = view
        .edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    assert_eq!(
        edges,
        vec![("ingest", "preprocess"), ("preprocess", "train")]
    );
}

/// DOT rendering quotes node labels and edges so punctuation in
/// stage names or artifact paths stays Graphviz-safe.
#[test]
fn dot_renders_quoted_edges() {
    let wf = make_workflow(vec![
        make_stage("a", Vec::new(), vec![file_out("a.out")]),
        make_stage("b", vec![path_dep("a.out")], vec![file_out("b.out")]),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = stage_view(&graph, &wf);
    let dot = render_dot(&view);
    assert_eq!(
        dot,
        "digraph workflow {\n    \"a\";\n    \"b\";\n    \"a\" -> \"b\";\n}\n"
    );
}

/// Output view replaces stage nodes with dependency, output,
/// metric, and plot artifacts linked through each producing
/// stage's declared dependencies.
#[test]
fn outs_view_links_deps_to_outputs() {
    let (train_name, mut train) = make_stage(
        "train",
        vec![path_dep("clean.csv")],
        vec![file_out("model.pkl")],
    );
    train.metrics.push(PathBuf::from("scores.json"));
    let wf = make_workflow(vec![
        make_stage(
            "clean",
            vec![path_dep("raw.csv")],
            vec![file_out("clean.csv")],
        ),
        (train_name, train),
    ]);
    let graph = Graph::build(&wf.stages).unwrap();
    let view = build_outs_view(&graph, &wf, &all_selected(&graph));
    let names: Vec<&str> = view.nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["clean.csv", "model.pkl", "raw.csv", "scores.json"]
    );
    let edges: Vec<(&str, &str)> = view
        .edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    assert_eq!(
        edges,
        vec![
            ("clean.csv", "model.pkl"),
            ("clean.csv", "scores.json"),
            ("raw.csv", "clean.csv")
        ]
    );
}
