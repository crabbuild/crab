use super::*;
use std::fs;
use tempfile::TempDir;

fn write_yaml(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

const MINI_YAML: &str = "stages:\n  clean:\n    cmd: \"true\"\n";

#[test]
fn root_mode_returns_only_root_yaml_when_no_nested() {
    let tmp = TempDir::new().unwrap();
    write_yaml(tmp.path(), "crab.yaml", MINI_YAML);

    let found = discover(tmp.path(), DiscoverMode::Root).unwrap();
    assert_eq!(found, vec![tmp.path().join("crab.yaml")]);
}

#[test]
fn root_mode_returns_empty_when_no_yaml_anywhere() {
    let tmp = TempDir::new().unwrap();
    let found = discover(tmp.path(), DiscoverMode::Root).unwrap();
    assert!(found.is_empty());
}

#[test]
fn root_mode_rejects_nested_yaml() {
    let tmp = TempDir::new().unwrap();
    write_yaml(tmp.path(), "crab.yaml", MINI_YAML);
    write_yaml(tmp.path(), "data/crab.yaml", MINI_YAML);

    let err = discover(tmp.path(), DiscoverMode::Root).unwrap_err();
    match err {
        CrabError::WorkflowDiscoveryAmbiguous { candidates } => {
            // Root yaml must appear in the candidate list so the
            // user sees both halves of the ambiguity.
            assert!(
                candidates
                    .iter()
                    .any(|p| p == &tmp.path().join("crab.yaml")),
                "root yaml missing from candidates: {candidates:?}"
            );
            assert!(
                candidates
                    .iter()
                    .any(|p| p == &tmp.path().join("data/crab.yaml")),
                "nested yaml missing from candidates: {candidates:?}"
            );
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn root_mode_rejects_nested_yaml_even_without_root_yaml() {
    let tmp = TempDir::new().unwrap();
    write_yaml(tmp.path(), "data/crab.yaml", MINI_YAML);

    let err = discover(tmp.path(), DiscoverMode::Root).unwrap_err();
    assert!(matches!(err, CrabError::WorkflowDiscoveryAmbiguous { .. }));
}

#[test]
fn recursive_mode_returns_root_first_then_sorted() {
    let tmp = TempDir::new().unwrap();
    write_yaml(tmp.path(), "crab.yaml", MINI_YAML);
    write_yaml(tmp.path(), "b/crab.yaml", MINI_YAML);
    write_yaml(tmp.path(), "a/crab.yaml", MINI_YAML);

    let found = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    assert_eq!(found[0], tmp.path().join("crab.yaml"));
    // Tail is sorted lexicographically — `a/` before `b/`.
    assert_eq!(found[1], tmp.path().join("a/crab.yaml"));
    assert_eq!(found[2], tmp.path().join("b/crab.yaml"));
}

#[test]
fn recursive_skips_ignored_directories() {
    let tmp = TempDir::new().unwrap();
    write_yaml(tmp.path(), "crab.yaml", MINI_YAML);
    // These should all be skipped.
    write_yaml(tmp.path(), ".git/crab.yaml", MINI_YAML);
    write_yaml(tmp.path(), ".crab/crab.yaml", MINI_YAML);
    write_yaml(tmp.path(), "node_modules/crab.yaml", MINI_YAML);
    write_yaml(tmp.path(), "target/crab.yaml", MINI_YAML);

    let found = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    assert_eq!(found, vec![tmp.path().join("crab.yaml")]);
}

#[test]
fn root_mode_ignores_yamls_inside_dot_git_and_dot_crab() {
    // Nested yaml inside an ignored directory must not trip the
    // ambiguity check — otherwise a fresh `.crab/` scratch dir
    // would block every Root-mode run.
    let tmp = TempDir::new().unwrap();
    write_yaml(tmp.path(), "crab.yaml", MINI_YAML);
    write_yaml(tmp.path(), ".git/modules/foo/crab.yaml", MINI_YAML);

    let found = discover(tmp.path(), DiscoverMode::Root).unwrap();
    assert_eq!(found, vec![tmp.path().join("crab.yaml")]);
}

#[test]
fn merge_prefixes_nested_stage_names_with_dotted_directory() {
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "crab.yaml",
        "stages:\n  root_stage:\n    cmd: \"true\"\n",
    );
    write_yaml(
        tmp.path(),
        "data/crab.yaml",
        "stages:\n  clean:\n    cmd: \"true\"\n    deps:\n      - raw.csv\n    outs:\n      - path: clean.parquet\n        remote: cold-storage\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let merged = parse_all(tmp.path(), &paths).unwrap();

    // Root stage keeps its name.
    assert!(
        merged
            .stages
            .contains_key(&StageName::parse("root_stage").unwrap())
    );
    // Nested stage gets the `data.` prefix and its dep/out paths
    // are rewritten to be repo-relative.
    let nested = merged
        .stages
        .get(&StageName::parse_effective("data.clean").unwrap())
        .expect("nested stage prefixed with directory");
    match &nested.deps[0] {
        Dep::Path(p) => assert_eq!(p, &PathBuf::from("data/raw.csv")),
        other => panic!("wrong variant: {other:?}"),
    }
    assert_eq!(nested.outs[0].path, PathBuf::from("data/clean.parquet"));
    assert_eq!(nested.outs[0].remote.as_deref(), Some("cold-storage"));
}

#[test]
fn merge_preserves_root_and_nested_artifact_metadata() {
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "crab.yaml",
        "artifacts:\n  root-model:\n    path: models/root.pt\nstages: {}\n",
    );
    write_yaml(
        tmp.path(),
        "eval/crab.yaml",
        "artifacts:\n  eval-report:\n    path: reports/eval.json\nstages: {}\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let merged = parse_all(tmp.path(), &paths).unwrap();

    assert_eq!(
        merged.artifacts.schema_version,
        ArtifactMetadata::SCHEMA_VERSION
    );
    assert_eq!(merged.artifacts.declarations.len(), 2);
    assert!(merged.artifacts.declarations.contains_key("root-model"));
    assert!(merged.artifacts.declarations.contains_key("eval-report"));
}

#[test]
fn merge_rejects_conflicting_artifact_metadata() {
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "crab.yaml",
        "artifacts:\n  model:\n    path: models/root.pt\nstages: {}\n",
    );
    write_yaml(
        tmp.path(),
        "eval/crab.yaml",
        "artifacts:\n  model:\n    path: reports/eval.pt\nstages: {}\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let error = parse_all(tmp.path(), &paths).unwrap_err();

    assert!(matches!(
        error,
        CrabError::YamlInvalid { key, .. } if key == "artifact 'model'"
    ));
}

#[test]
fn merge_rewrites_stage_out_deps_within_same_nested_file() {
    let tmp = TempDir::new().unwrap();
    write_yaml(tmp.path(), "crab.yaml", "stages: {}\n");
    // Two nested stages where `b` depends on `a`'s out.
    write_yaml(
        tmp.path(),
        "data/crab.yaml",
        "stages:\n  a:\n    cmd: \"true\"\n    outs:\n      - a.bin\n  b:\n    cmd: \"true\"\n    deps:\n      - stage_out:\n          stage: a\n          out: a.bin\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let merged = parse_all(tmp.path(), &paths).unwrap();
    let b = merged
        .stages
        .get(&StageName::parse_effective("data.b").unwrap())
        .expect("data.b exists");
    match &b.deps[0] {
        Dep::StageOut { stage, out } => {
            assert_eq!(stage.as_str(), "data.a");
            assert_eq!(out, &PathBuf::from("data/a.bin"));
        }
        other => panic!("wrong variant: {other:?}"),
    }
}

#[test]
fn merge_keeps_explicit_working_directory_paths_repository_relative() {
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "pipelines/crab.yaml",
        r#"
stages:
  a:
    wdir: work
    cmd: 'true'
    outs: [a.bin]
    metrics: [metrics.json]
  b:
    cmd: 'true'
    deps: [{stage_out: {stage: a, out: work/a.bin}}]
"#,
    );
    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let merged = parse_all(tmp.path(), &paths).unwrap();
    let a = &merged.stages[&StageName::parse_effective("pipelines.a").unwrap()];
    assert_eq!(a.outs[0].path, PathBuf::from("a.bin"));
    assert_eq!(a.metrics, vec![PathBuf::from("metrics.json")]);
    let b = &merged.stages[&StageName::parse_effective("pipelines.b").unwrap()];
    assert_eq!(
        b.deps[0],
        Dep::StageOut {
            stage: a.name.clone(),
            out: "work/a.bin".into()
        }
    );
    assert!(crate::Graph::build(&merged.stages).is_ok());
}

#[test]
fn merge_rewrites_nested_stage_metrics_and_plots() {
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "pipelines/eval/crab.yaml",
        "stages:\n  score:\n    cmd: python score.py\n    metrics: [scores.json]\n    plots: [plots/roc.csv]\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let merged = parse_all(tmp.path(), &paths).unwrap();
    let stage = merged
        .stages
        .get(&StageName::parse_effective("pipelines.eval.score").unwrap())
        .expect("nested score stage exists");

    assert_eq!(
        stage.metrics,
        vec![PathBuf::from("pipelines/eval/scores.json")]
    );
    assert_eq!(
        stage.plots,
        vec![PathBuf::from("pipelines/eval/plots/roc.csv")]
    );
}

#[test]
fn merge_rejects_duplicate_effective_names() {
    // Two nested files under `data/` shouldn't collide, but a
    // user who writes the same effective name across files
    // (here: root `data.clean` and nested `data/` stage `clean`)
    // gets a clean ambiguity error.
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "crab.yaml",
        // Root-level stage that happens to be named with a dot
        // is impossible via the base-name parser, so we
        // construct the collision by pointing two nested files
        // at the same prefix.
        "stages: {}\n",
    );
    write_yaml(
        tmp.path(),
        "data/crab.yaml",
        "stages:\n  clean:\n    cmd: \"true\"\n",
    );
    // Same directory, same stage name — in practice only one
    // crab.yaml can live in a dir, but we synthesize the
    // collision in memory to exercise the check.
    let nested_path = tmp.path().join("data/crab.yaml");
    let wf = yaml::parse(&std::fs::read_to_string(&nested_path).unwrap()).unwrap();

    let yamls = vec![
        (
            tmp.path().join("crab.yaml"),
            Workflow {
                params: Vec::new(),
                metrics: Vec::new(),
                plots: Vec::new(),
                plot_configs: Vec::new(),
                artifacts: crate::ArtifactMetadata::default(),
                defaults: Defaults::default(),
                stages: BTreeMap::new(),
                workflow_membership: BTreeMap::new(),
            },
        ),
        (nested_path.clone(), wf.clone()),
        (nested_path, wf),
    ];
    let err = merge(tmp.path(), &yamls).unwrap_err();
    assert!(matches!(err, CrabError::WorkflowDiscoveryAmbiguous { .. }));
}

#[test]
fn path_to_dot_prefix_joins_segments_with_dot() {
    assert_eq!(path_to_dot_prefix("data").unwrap(), "data");
    assert_eq!(
        path_to_dot_prefix("pipelines/clean").unwrap(),
        "pipelines.clean"
    );
    assert_eq!(path_to_dot_prefix("").unwrap(), "");
}

#[test]
fn path_to_dot_prefix_rejects_invalid_segments() {
    // Directory names that don't satisfy the stage-name grammar
    // surface as WorkflowStageNameInvalid — better than silently
    // producing a name the rest of the system will choke on.
    let err = path_to_dot_prefix("123bad").unwrap_err();
    assert!(matches!(err, CrabError::WorkflowStageNameInvalid { .. }));
}

#[test]
fn recursive_mode_discovers_named_workflow_yaml_files() {
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "train.workflow.yaml",
        "stages:\n  preprocess:\n    cmd: \"true\"\n",
    );
    write_yaml(
        tmp.path(),
        "eval.workflow.yaml",
        "stages:\n  evaluate:\n    cmd: \"true\"\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let names: Vec<String> = paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&"train.workflow.yaml".to_owned()));
    assert!(names.contains(&"eval.workflow.yaml".to_owned()));
}

#[test]
fn merge_prefixes_named_workflow_yaml_stages_by_filename_stem() {
    // `train.workflow.yaml` at the repo root should have its
    // stages prefixed with `train.` so they don't collide with
    // other files.
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "train.workflow.yaml",
        "stages:\n  preprocess:\n    cmd: \"true\"\n",
    );
    write_yaml(
        tmp.path(),
        "eval.workflow.yaml",
        "stages:\n  evaluate:\n    cmd: \"true\"\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let merged = parse_all(tmp.path(), &paths).unwrap();

    assert!(
        merged
            .stages
            .contains_key(&StageName::parse_effective("train.preprocess").unwrap())
    );
    assert!(
        merged
            .stages
            .contains_key(&StageName::parse_effective("eval.evaluate").unwrap())
    );
}

#[test]
fn merge_mixes_root_crab_yaml_with_named_workflow_yaml() {
    // A root `crab.yaml` carries shared defaults + root stages;
    // per-workflow files carry their own stages under a prefix.
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "crab.yaml",
        "stages:\n  setup:\n    cmd: \"true\"\n",
    );
    write_yaml(
        tmp.path(),
        "train.workflow.yaml",
        "stages:\n  preprocess:\n    cmd: \"true\"\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let merged = parse_all(tmp.path(), &paths).unwrap();

    assert!(
        merged
            .stages
            .contains_key(&StageName::parse("setup").unwrap())
    );
    assert!(
        merged
            .stages
            .contains_key(&StageName::parse_effective("train.preprocess").unwrap())
    );
}

#[test]
fn merge_detects_prefix_collision_between_dir_and_filename() {
    // `train/crab.yaml` and `train.workflow.yaml` both want the
    // `train.` prefix. We refuse rather than silently merging.
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "train/crab.yaml",
        "stages:\n  preprocess:\n    cmd: \"true\"\n",
    );
    write_yaml(
        tmp.path(),
        "train.workflow.yaml",
        "stages:\n  augment:\n    cmd: \"true\"\n",
    );

    let paths = discover(tmp.path(), DiscoverMode::Recursive).unwrap();
    let err = parse_all(tmp.path(), &paths).unwrap_err();
    assert!(matches!(err, CrabError::WorkflowDiscoveryAmbiguous { .. }));
}

#[test]
fn root_mode_rejects_named_workflow_yaml_files() {
    // In Root mode, any `*.workflow.yaml` is treated as "nested"
    // and refused — the user must opt into `discover = "recursive"`.
    let tmp = TempDir::new().unwrap();
    write_yaml(
        tmp.path(),
        "train.workflow.yaml",
        "stages:\n  preprocess:\n    cmd: \"true\"\n",
    );
    let err = discover(tmp.path(), DiscoverMode::Root).unwrap_err();
    assert!(matches!(err, CrabError::WorkflowDiscoveryAmbiguous { .. }));
}
