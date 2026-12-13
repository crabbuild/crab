use super::*;

// --- Parsers ---

#[test]
fn parse_yaml_flattens_nested_maps() {
    let text = "model:\n  lr: 0.01\n  epochs: 5\n";
    let map = parse_yaml(text).unwrap();
    assert_eq!(map.get("model.lr"), Some(&Scalar::Float(0.01)));
    assert_eq!(map.get("model.epochs"), Some(&Scalar::Int(5)));
}

#[test]
fn parse_yaml_flattens_arrays_to_indexed_keys() {
    let text = "widths: [64, 128, 256]\n";
    let map = parse_yaml(text).unwrap();
    assert_eq!(map.get("widths.0"), Some(&Scalar::Int(64)));
    assert_eq!(map.get("widths.1"), Some(&Scalar::Int(128)));
    assert_eq!(map.get("widths.2"), Some(&Scalar::Int(256)));
}

#[test]
fn parse_json_flattens_nested_objects() {
    let text = r#"{"model": {"lr": 0.01, "epochs": 5}, "name": "resnet"}"#;
    let map = parse_json(text).unwrap();
    assert_eq!(map.get("model.lr"), Some(&Scalar::Float(0.01)));
    assert_eq!(map.get("model.epochs"), Some(&Scalar::Int(5)));
    assert_eq!(map.get("name"), Some(&Scalar::String("resnet".into())));
}

#[test]
fn parse_toml_flattens_tables() {
    let text = "[model]\nlr = 0.01\nepochs = 5\n";
    let map = parse_toml(text).unwrap();
    assert_eq!(map.get("model.lr"), Some(&Scalar::Float(0.01)));
    assert_eq!(map.get("model.epochs"), Some(&Scalar::Int(5)));
}

#[test]
fn parse_python_flattens_literal_assignments() {
    let text = r#"
import os

lr = 0.01
enabled = True
name = 'resnet'
missing = None
widths = [64, 128]
model = {
    "layers": (2, 3),
    "dropout": 0.2,
}
optim = dict(kind="adam", weight_decay=0.001)
dynamic = os.getenv("DYNAMIC")

class TrainConfig:
    EPOCHS = 70

    def __init__(self):
        self.layers = 5
        self.layers = 9
        self.sum = 1 + 2
        local = 3

class TestConfig:
    TEST_DIR = 'path'
    METRICS = ['metric']
"#;
    let map = parse_python(text).unwrap();
    assert_eq!(map.get("lr"), Some(&Scalar::Float(0.01)));
    assert_eq!(map.get("enabled"), Some(&Scalar::Bool(true)));
    assert_eq!(map.get("name"), Some(&Scalar::String("resnet".into())));
    assert_eq!(map.get("missing"), Some(&Scalar::Null));
    assert_eq!(map.get("widths.0"), Some(&Scalar::Int(64)));
    assert_eq!(map.get("widths.1"), Some(&Scalar::Int(128)));
    assert_eq!(map.get("model.layers.0"), Some(&Scalar::Int(2)));
    assert_eq!(map.get("model.layers.1"), Some(&Scalar::Int(3)));
    assert_eq!(map.get("model.dropout"), Some(&Scalar::Float(0.2)));
    assert_eq!(map.get("optim.kind"), Some(&Scalar::String("adam".into())));
    assert_eq!(map.get("optim.weight_decay"), Some(&Scalar::Float(0.001)));
    assert_eq!(map.get("TrainConfig.EPOCHS"), Some(&Scalar::Int(70)));
    assert_eq!(map.get("TrainConfig.layers"), Some(&Scalar::Int(9)));
    assert_eq!(
        map.get("TestConfig.TEST_DIR"),
        Some(&Scalar::String("path".into()))
    );
    assert_eq!(
        map.get("TestConfig.METRICS.0"),
        Some(&Scalar::String("metric".into()))
    );
    assert!(!map.contains_key("dynamic"));
    assert!(!map.contains_key("TrainConfig.sum"));
    assert!(!map.contains_key("TrainConfig.local"));
}

#[test]
fn parse_rejects_nan_and_infinity() {
    // JSON doesn't have NaN literals; YAML does: `.nan`, `.inf`.
    let yaml = "x: .nan\n";
    let err = parse_yaml(yaml).unwrap_err();
    assert!(
        matches!(err, CrabError::Configuration { .. }),
        "expected Configuration, got {err:?}"
    );

    let yaml = "x: .inf\n";
    let err = parse_yaml(yaml).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn parse_dispatches_by_extension() {
    let yaml_path = PathBuf::from("foo.yaml");
    let json_path = PathBuf::from("foo.json");
    let toml_path = PathBuf::from("foo.toml");
    let yml_path = PathBuf::from("foo.yml");
    let py_path = PathBuf::from("foo.py");
    let bad_path = PathBuf::from("foo.txt");

    assert!(parse(b"a: 1", &yaml_path).is_ok());
    assert!(parse(b"{\"a\":1}", &json_path).is_ok());
    assert!(parse(b"a = 1", &toml_path).is_ok());
    assert!(parse(b"a: 1", &yml_path).is_ok());
    assert!(parse(b"a = 1", &py_path).is_ok());

    let err = parse(b"", &bad_path).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn parse_rejects_non_utf8_bytes() {
    let path = PathBuf::from("foo.yaml");
    // Lone continuation byte — invalid UTF-8 start.
    let err = parse(&[0xff], &path).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn resolve_stage_param_values_handles_file_scoped_and_whole_file_refs() {
    use crate::stage::ParamRef;

    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("params.yaml"), b"model:\n  lr: 0.01\n").unwrap();
    std::fs::write(
        tmp.path().join("custom.yaml"),
        b"epochs: 5\nmodel:\n  dropout: 0.2\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("all.json"),
        br#"{"alpha": 1, "beta": true}"#,
    )
    .unwrap();
    std::fs::write(tmp.path().join("params.py"), b"gamma = 3\n").unwrap();

    let refs = vec![
        ParamRef::parse("model.lr").unwrap(),
        ParamRef::parse_in_file(PathBuf::from("custom.yaml"), "epochs").unwrap(),
        ParamRef::parse_in_file(PathBuf::from("custom.yaml"), "model.dropout").unwrap(),
        ParamRef::all_in_file(PathBuf::from("all.json")).unwrap(),
        ParamRef::parse_in_file(PathBuf::from("params.py"), "gamma").unwrap(),
    ];

    let values = resolve_stage_param_values(tmp.path(), &[], &refs, "train").unwrap();
    assert_eq!(values.get("model.lr").map(String::as_str), Some("0.01"));
    assert_eq!(
        values.get("custom.yaml:epochs").map(String::as_str),
        Some("5")
    );
    assert_eq!(
        values.get("custom.yaml:model.dropout").map(String::as_str),
        Some("0.2")
    );
    assert_eq!(values.get("all.json:alpha").map(String::as_str), Some("1"));
    assert_eq!(
        values.get("all.json:beta").map(String::as_str),
        Some("true")
    );
    assert_eq!(values.get("params.py:gamma").map(String::as_str), Some("3"));
}

#[test]
fn resolve_stage_param_values_expands_subtree_refs() {
    use crate::stage::ParamRef;

    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("params.yaml"),
        b"lr: 0.01\ntrain:\n  epochs: 10\n  layers: 3\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("custom.yaml"),
        b"model:\n  dropout: 0.2\n  width: 128\n",
    )
    .unwrap();

    let refs = vec![
        ParamRef::parse("train").unwrap(),
        ParamRef::parse_in_file(PathBuf::from("custom.yaml"), "model").unwrap(),
    ];

    let values = resolve_stage_param_values(tmp.path(), &[], &refs, "train").unwrap();
    assert_eq!(values.len(), 4);
    assert_eq!(values.get("train.epochs").map(String::as_str), Some("10"));
    assert_eq!(values.get("train.layers").map(String::as_str), Some("3"));
    assert_eq!(
        values.get("custom.yaml:model.dropout").map(String::as_str),
        Some("0.2")
    );
    assert_eq!(
        values.get("custom.yaml:model.width").map(String::as_str),
        Some("128")
    );
}

#[test]
fn resolve_stage_param_values_with_wdir_reads_stage_local_files() {
    use crate::stage::ParamRef;

    let tmp = tempfile::TempDir::new().unwrap();
    let training = tmp.path().join("training");
    std::fs::create_dir_all(&training).unwrap();
    std::fs::write(tmp.path().join("params.yaml"), b"model:\n  lr: 9.99\n").unwrap();
    std::fs::write(training.join("params.yaml"), b"model:\n  lr: 0.01\n").unwrap();
    std::fs::write(training.join("custom.yaml"), b"epochs: 5\n").unwrap();

    let refs = vec![
        ParamRef::parse("model.lr").unwrap(),
        ParamRef::parse_in_file(PathBuf::from("custom.yaml"), "epochs").unwrap(),
    ];
    let values = resolve_stage_param_values_with_wdir(
        tmp.path(),
        &[],
        &refs,
        "train",
        Some(Path::new("training")),
    )
    .unwrap();

    assert_eq!(values.get("model.lr").map(String::as_str), Some("0.01"));
    let custom_key = format!(
        "{}:epochs",
        Path::new("training").join("custom.yaml").display()
    );
    assert_eq!(values.get(&custom_key).map(String::as_str), Some("5"));
}

#[test]
fn parse_yaml_rejects_non_map_root() {
    let err = parse_yaml("[1, 2, 3]\n").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

// --- Diff ---

#[test]
fn diff_classifies_added_removed_changed_unchanged() {
    let mut a = ScalarMap::new();
    a.insert("keep".into(), Scalar::Int(1));
    a.insert("change".into(), Scalar::Int(1));
    a.insert("remove".into(), Scalar::String("old".into()));

    let mut b = ScalarMap::new();
    b.insert("keep".into(), Scalar::Int(1));
    b.insert("change".into(), Scalar::Int(2));
    b.insert("add".into(), Scalar::Bool(true));

    let d = diff(&a, &b);
    assert_eq!(d.unchanged.get("keep"), Some(&Scalar::Int(1)));
    assert!(d.unchanged.contains_key("keep"));
    assert_eq!(
        d.changed.get("change"),
        Some(&(Scalar::Int(1), Scalar::Int(2)))
    );
    assert!(d.removed.contains_key("remove"));
    assert!(d.added.contains_key("add"));
}

#[test]
fn diff_empty_maps_produces_empty_diff() {
    let a = ScalarMap::new();
    let b = ScalarMap::new();
    let d = diff(&a, &b);
    assert!(d.is_empty());
}

// --- Renderers ---

#[test]
fn render_table_shows_three_sections() {
    let mut a = ScalarMap::new();
    a.insert("x".into(), Scalar::Int(1));
    let mut b = ScalarMap::new();
    b.insert("y".into(), Scalar::Int(2));
    let d = diff(&a, &b);
    let table = render_table(&d, RenderOptions::default());
    assert!(table.contains("=== Added ==="));
    assert!(table.contains("=== Removed ==="));
    assert!(table.contains("=== Changed ==="));
}

#[test]
fn render_pr_comment_uses_emoji_for_gains_and_regressions() {
    let mut a = ScalarMap::new();
    a.insert("accuracy".into(), Scalar::Float(0.80));
    let mut b = ScalarMap::new();
    b.insert("accuracy".into(), Scalar::Float(0.85));
    let d = diff(&a, &b);
    let out = render_pr_comment(
        &d,
        RenderOptions {
            metrics_mode: true,
            ..RenderOptions::default()
        },
        true, // higher is better
    );
    assert!(out.contains('✓'), "should mark gain: {out}");
    assert!(out.contains("0.05"), "should show abs delta: {out}");
    // Accuracy went up 0.05/0.80 = 6.25%.
    assert!(out.contains("6.25%"), "should show percent delta: {out}");
}

#[test]
fn render_pr_comment_flips_polarity_when_lower_is_better() {
    // Loss going up (regression) with higher_is_better=false.
    let mut a = ScalarMap::new();
    a.insert("loss".into(), Scalar::Float(0.10));
    let mut b = ScalarMap::new();
    b.insert("loss".into(), Scalar::Float(0.20));
    let d = diff(&a, &b);
    let out = render_pr_comment(
        &d,
        RenderOptions {
            metrics_mode: true,
            ..RenderOptions::default()
        },
        false,
    );
    assert!(out.contains('✗'), "should mark regression: {out}");
}

#[test]
fn numeric_delta_handles_zero_baseline() {
    let (abs, pct) = numeric_delta(&Scalar::Float(0.0), &Scalar::Float(1.0));
    assert_eq!(abs, "+1");
    assert_eq!(pct, "+∞%");
}

// --- read_at_ref: integration with a real git repo ---

/// Drive `git` from $PATH to set up a repo, commit a YAML file,
/// and verify `read_at_ref` reproduces the flattened map. We
/// rely on an external `git` for setup because constructing a
/// commit from scratch via gitoxide is fiddly for a unit test —
/// the production code path only *reads* via gitoxide.
#[test]
fn read_at_ref_reads_committed_params_yaml() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    git_init(repo);
    std::fs::write(
        repo.join("params.yaml"),
        b"model:\n  lr: 0.01\n  epochs: 5\n",
    )
    .unwrap();
    git(repo, &["add", "params.yaml"]);
    git(repo, &["commit", "-m", "init"]);

    let map = read_at_ref(repo, "HEAD", &[PathBuf::from("params.yaml")]).unwrap();
    assert_eq!(map.get("model.lr"), Some(&Scalar::Float(0.01)));
    assert_eq!(map.get("model.epochs"), Some(&Scalar::Int(5)));
}

#[test]
fn read_at_ref_default_paths_picks_up_params_yaml() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    if !git_available() {
        return;
    }
    git_init(repo);
    std::fs::write(repo.join("params.yaml"), b"lr: 0.1\n").unwrap();
    git(repo, &["add", "params.yaml"]);
    git(repo, &["commit", "-m", "init"]);

    let map = read_at_ref(repo, "HEAD", &[]).unwrap();
    assert_eq!(map.get("lr"), Some(&Scalar::Float(0.1)));
}

#[test]
fn read_at_ref_falls_back_to_working_tree_for_head_when_untracked() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    if !git_available() {
        return;
    }
    git_init(repo);
    // Commit nothing; params.yaml only in the working tree.
    std::fs::write(repo.join("README"), b"hi\n").unwrap();
    git(repo, &["add", "README"]);
    git(repo, &["commit", "-m", "init"]);

    std::fs::write(repo.join("params.yaml"), b"lr: 0.5\n").unwrap();
    let map = read_at_ref(repo, "HEAD", &[PathBuf::from("params.yaml")]).unwrap();
    assert_eq!(map.get("lr"), Some(&Scalar::Float(0.5)));
}

#[test]
fn read_at_ref_workspace_reads_working_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    if !git_available() {
        return;
    }
    git_init(repo);
    std::fs::write(repo.join("params.yaml"), b"lr: 0.1\n").unwrap();
    git(repo, &["add", "params.yaml"]);
    git(repo, &["commit", "-m", "init"]);

    std::fs::write(repo.join("params.yaml"), b"lr: 0.5\n").unwrap();
    let map = read_at_ref(repo, "workspace", &[PathBuf::from("params.yaml")]).unwrap();
    assert_eq!(map.get("lr"), Some(&Scalar::Float(0.5)));
}

#[test]
fn read_at_ref_missing_path_at_non_head_ref_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    if !git_available() {
        return;
    }
    git_init(repo);
    std::fs::write(repo.join("README"), b"hi\n").unwrap();
    git(repo, &["add", "README"]);
    git(repo, &["commit", "-m", "init"]);

    let err = read_at_ref(repo, "main", &[PathBuf::from("params.yaml")]).unwrap_err();
    assert!(
        matches!(err, CrabError::StageDepMissing { .. }),
        "expected StageDepMissing, got {err:?}"
    );
}

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn git_init(repo: &Path) {
    git(repo, &["init", "--initial-branch=main"]);
    git(repo, &["config", "user.email", "t@test.com"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
}

fn git(repo: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        // Clear any inherited GIT_DIR / GIT_WORK_TREE so parallel
        // tests that set those env vars can't redirect our child
        // processes to the wrong repo.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap_or_else(|e| panic!("git {args:?} failed to spawn: {e}"));
    assert!(status.success(), "git {args:?} failed");
}

// --- insta snapshots for renderers ---

fn sample_diff() -> ScalarDiff {
    let mut a = ScalarMap::new();
    a.insert("model.lr".into(), Scalar::Float(0.01));
    a.insert("model.epochs".into(), Scalar::Int(5));
    a.insert("dataset".into(), Scalar::String("train".into()));
    a.insert("dropout".into(), Scalar::Float(0.5));

    let mut b = ScalarMap::new();
    b.insert("model.lr".into(), Scalar::Float(0.02));
    b.insert("model.epochs".into(), Scalar::Int(5));
    b.insert("dataset".into(), Scalar::String("train".into()));
    b.insert("batch_size".into(), Scalar::Int(64));

    diff(&a, &b)
}

fn sample_metrics_diff() -> ScalarDiff {
    let mut a = ScalarMap::new();
    a.insert("accuracy".into(), Scalar::Float(0.80));
    a.insert("loss".into(), Scalar::Float(0.50));
    a.insert("f1".into(), Scalar::Float(0.75));

    let mut b = ScalarMap::new();
    b.insert("accuracy".into(), Scalar::Float(0.85));
    b.insert("loss".into(), Scalar::Float(0.40));
    b.insert("f1".into(), Scalar::Float(0.75));

    diff(&a, &b)
}

#[test]
fn snapshot_render_table_params() {
    let out = render_table(&sample_diff(), RenderOptions::default());
    insta::assert_snapshot!("render_table_params", out);
}

#[test]
fn snapshot_render_table_metrics() {
    let out = render_table(
        &sample_metrics_diff(),
        RenderOptions {
            metrics_mode: true,
            ..RenderOptions::default()
        },
    );
    insta::assert_snapshot!("render_table_metrics", out);
}

#[test]
fn snapshot_render_json_params() {
    let out = render_json(&sample_diff());
    insta::assert_snapshot!("render_json_params", out);
}

#[test]
fn snapshot_render_markdown_params() {
    let out = render_markdown(&sample_diff(), RenderOptions::default());
    insta::assert_snapshot!("render_markdown_params", out);
}

#[test]
fn snapshot_render_markdown_metrics() {
    let out = render_markdown(
        &sample_metrics_diff(),
        RenderOptions {
            metrics_mode: true,
            ..RenderOptions::default()
        },
    );
    insta::assert_snapshot!("render_markdown_metrics", out);
}

#[test]
fn snapshot_render_pr_comment_metrics_higher_is_better() {
    let out = render_pr_comment(
        &sample_metrics_diff(),
        RenderOptions {
            metrics_mode: true,
            ..RenderOptions::default()
        },
        true,
    );
    insta::assert_snapshot!("render_pr_comment_metrics_higher", out);
}

// --- Round-trip property tests ---

proptest::proptest! {
    #[test]
    fn yaml_round_trip_preserves_map(m in arb_scalar_map()) {
        let text = to_yaml(&m);
        let parsed = parse_yaml(&text).expect("parse");
        assert_eq!(parsed, m, "yaml round trip");
    }

    #[test]
    fn json_round_trip_preserves_map(m in arb_scalar_map()) {
        let text = to_json(&m);
        let parsed = parse_json(&text).expect("parse");
        assert_eq!(parsed, m, "json round trip");
    }

    #[test]
    fn toml_round_trip_preserves_map(m in arb_scalar_map()) {
        let text = to_toml(&m);
        let parsed = parse_toml(&text).expect("parse");
        assert_eq!(parsed, m, "toml round trip");
    }
}

/// Strategy: generate random flat `ScalarMap` values with
/// finite floats and reasonable keys. The round-trip test
/// serializes each value via its native format library
/// (`serde_yaml`, `serde_json`, `toml`) so the resulting text
/// is guaranteed to parse back to the same value.
///
/// The float generator snaps values to 4 decimal places in a
/// bounded range. This avoids hitting `ryu`'s shortest-string
/// output that occasionally round-trips through serde_json to a
/// neighboring f64 — a well-known precision artifact of the
/// format, not a parser bug. Stage params and metrics files in
/// the real world never carry more precision than this anyway.
fn arb_scalar_map() -> impl proptest::strategy::Strategy<Value = ScalarMap> {
    use proptest::prelude::*;
    let key = "[a-z][a-z0-9_]{0,7}";
    let scalar = prop_oneof![
        any::<bool>().prop_map(Scalar::Bool),
        any::<i32>().prop_map(|i| Scalar::Int(i64::from(i))),
        (-10_000i32..10_000i32).prop_map(|n| {
            // Quantize to 4 decimal places so the value has a
            // short exact decimal representation.
            Scalar::Float(f64::from(n) / 10_000.0)
        }),
        "[a-z0-9 _-]{0,16}".prop_map(Scalar::String),
    ];
    proptest::collection::btree_map(key, scalar, 0..8)
}

/// Render a flat map as YAML via `serde_yaml`. The top-level
/// shape is a `Mapping` whose values are native YAML scalars,
/// so the serializer picks the shortest round-trip form for
/// floats automatically.
fn to_yaml(m: &ScalarMap) -> String {
    use serde_yaml::{Mapping, Number, Value};
    let mut mapping = Mapping::new();
    for (k, v) in m {
        mapping.insert(Value::String(k.clone()), scalar_to_yaml(v));
    }
    if mapping.is_empty() {
        // serde_yaml emits `{}` for empty maps which re-parses
        // into a mapping as expected.
        return "{}\n".to_owned();
    }
    let _ = Number::from(0); // force the import resolver to keep Number available
    serde_yaml::to_string(&Value::Mapping(mapping)).expect("yaml serialize")
}

fn scalar_to_yaml(s: &Scalar) -> serde_yaml::Value {
    use serde_yaml::Value;
    match s {
        Scalar::Null => Value::Null,
        Scalar::Bool(b) => Value::Bool(*b),
        Scalar::Int(i) => Value::Number((*i).into()),
        Scalar::Float(f) => Value::Number(serde_yaml::Number::from(*f)),
        Scalar::String(s) => Value::String(s.clone()),
    }
}

fn to_json(m: &ScalarMap) -> String {
    let mut root = serde_json::Map::new();
    for (k, v) in m {
        root.insert(k.clone(), scalar_to_json(v));
    }
    serde_json::to_string(&serde_json::Value::Object(root)).expect("json serialize")
}

fn scalar_to_json(s: &Scalar) -> serde_json::Value {
    use serde_json::Value;
    match s {
        Scalar::Null => Value::Null,
        Scalar::Bool(b) => Value::Bool(*b),
        Scalar::Int(i) => Value::Number((*i).into()),
        Scalar::Float(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .expect("finite float"),
        Scalar::String(s) => Value::String(s.clone()),
    }
}

fn to_toml(m: &ScalarMap) -> String {
    // `toml::Value::Table` accepts only string keys and there's
    // no native null; the generator filters nulls out above so
    // this is safe.
    let mut table = toml::value::Table::new();
    for (k, v) in m {
        table.insert(k.clone(), scalar_to_toml(v));
    }
    toml::to_string(&toml::Value::Table(table)).expect("toml serialize")
}

fn scalar_to_toml(s: &Scalar) -> toml::Value {
    match s {
        Scalar::Null => {
            // Unreachable under `arb_scalar_map`. Explicit panic
            // message so a future change to the generator surfaces
            // the TOML gap loudly.
            panic!("toml has no null scalar; restrict generator")
        }
        Scalar::Bool(b) => toml::Value::Boolean(*b),
        Scalar::Int(i) => toml::Value::Integer(*i),
        Scalar::Float(f) => toml::Value::Float(*f),
        Scalar::String(s) => toml::Value::String(s.clone()),
    }
}
