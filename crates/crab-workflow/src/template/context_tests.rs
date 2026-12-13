use super::*;
use std::path::PathBuf;

#[test]
fn resolve_simple_key() {
    let vars = serde_yaml::from_str("codedir: src").unwrap();
    let params = Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    assert_eq!(ctx.resolve("codedir").unwrap(), "src");
}

#[test]
fn resolve_nested_key() {
    let params = serde_yaml::from_str("model:\n  lr: 0.001\n  epochs: 10").unwrap();
    let vars = Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    assert_eq!(ctx.resolve("model.lr").unwrap(), "0.001");
    assert_eq!(ctx.resolve("model.epochs").unwrap(), "10");
}

#[test]
fn params_override_vars() {
    let vars = serde_yaml::from_str("lr: 0.1").unwrap();
    let params = serde_yaml::from_str("lr: 0.001").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    assert_eq!(ctx.resolve("lr").unwrap(), "0.001");
}

#[test]
fn undefined_key_returns_error() {
    let ctx = TemplateContext::empty();
    let err = ctx.resolve("nonexistent").unwrap_err();
    assert!(matches!(err, WorkflowError::TemplateUndefined { .. }));
}

#[test]
fn env_access_disabled_by_default() {
    let ctx = TemplateContext::empty();
    let err = ctx.resolve("env.HOME").unwrap_err();
    assert!(matches!(err, WorkflowError::TemplateUndefined { .. }));
}

#[test]
fn env_access_when_enabled() {
    // SAFETY: This test runs single-threaded and the env var is
    // unique to this test, so no other thread reads it concurrently.
    unsafe {
        std::env::set_var("CRAB_TEST_TEMPLATE_VAR", "hello");
    }
    let ctx = TemplateContext::new(
        Value::Mapping(serde_yaml::Mapping::new()),
        Value::Mapping(serde_yaml::Mapping::new()),
        true,
    );

    assert_eq!(ctx.resolve("env.CRAB_TEST_TEMPLATE_VAR").unwrap(), "hello");
    unsafe {
        std::env::remove_var("CRAB_TEST_TEMPLATE_VAR");
    }
}

#[test]
fn resolve_sequence_index() {
    let params = serde_yaml::from_str("widths:\n  - 64\n  - 128\n  - 256").unwrap();
    let vars = Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    assert_eq!(ctx.resolve("widths.0").unwrap(), "64");
    assert_eq!(ctx.resolve("widths.2").unwrap(), "256");
}

#[test]
fn resolve_bool_and_null() {
    let params = serde_yaml::from_str("debug: true\nnothing: null").unwrap();
    let vars = Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    assert_eq!(ctx.resolve("debug").unwrap(), "true");
    assert_eq!(ctx.resolve("nothing").unwrap(), "null");
}

#[test]
fn complex_value_returns_error() {
    let params = serde_yaml::from_str("model:\n  lr: 0.001\n  epochs: 10").unwrap();
    let vars = Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    // Resolving a mapping (not a leaf) should error.
    let err = ctx.resolve("model").unwrap_err();
    assert!(matches!(err, WorkflowError::TemplateInvalid { .. }));
}

#[test]
fn load_vars_inline_maps() {
    let sources = vec![
        serde_yaml::from_str::<Value>("codedir: src").unwrap(),
        serde_yaml::from_str::<Value>("datadir: data").unwrap(),
    ];
    let merged = TemplateContext::load_vars(&sources, Path::new(".")).unwrap();
    let ctx = TemplateContext::new(merged, Value::Mapping(serde_yaml::Mapping::new()), false);

    assert_eq!(ctx.resolve("codedir").unwrap(), "src");
    assert_eq!(ctx.resolve("datadir").unwrap(), "data");
}

#[test]
fn load_vars_later_overrides_earlier() {
    let sources = vec![
        serde_yaml::from_str::<Value>("x: first").unwrap(),
        serde_yaml::from_str::<Value>("x: second").unwrap(),
    ];
    let merged = TemplateContext::load_vars(&sources, Path::new(".")).unwrap();
    let ctx = TemplateContext::new(merged, Value::Mapping(serde_yaml::Mapping::new()), false);

    assert_eq!(ctx.resolve("x").unwrap(), "second");
}

#[test]
fn load_vars_deep_merges_non_conflicting_maps() {
    let sources = vec![
        serde_yaml::from_str::<Value>("grp:\n  a: 1").unwrap(),
        serde_yaml::from_str::<Value>("grp:\n  b: 2").unwrap(),
    ];
    let merged = TemplateContext::load_vars(&sources, Path::new(".")).unwrap();
    let ctx = TemplateContext::new(merged, Value::Mapping(serde_yaml::Mapping::new()), false);

    assert_eq!(ctx.resolve("grp.a").unwrap(), "1");
    assert_eq!(ctx.resolve("grp.b").unwrap(), "2");
}

#[test]
fn load_vars_mapping_file_selector_imports_selected_keys() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("params.yaml"),
        "clean:\n  filename: data/clean.csv\nfeats:\n  dirname: features\ntrain:\n  epochs: 5\n",
    )
    .unwrap();
    let sources =
        vec![serde_yaml::from_str::<Value>("params.yaml:\n  - clean\n  - feats").unwrap()];

    let merged = TemplateContext::load_vars(&sources, tmp.path()).unwrap();
    let ctx = TemplateContext::new(merged, Value::Mapping(serde_yaml::Mapping::new()), false);

    assert_eq!(ctx.resolve("clean.filename").unwrap(), "data/clean.csv");
    assert_eq!(ctx.resolve("feats.dirname").unwrap(), "features");
    assert!(matches!(
        ctx.resolve("train.epochs"),
        Err(WorkflowError::TemplateUndefined { .. })
    ));
}

#[test]
fn load_vars_accepts_python_params_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("params.py"),
        "lr = 0.01\nclass Train:\n    epochs = 5\n",
    )
    .unwrap();
    let sources = vec![Value::String("params.py".to_owned())];

    let merged = TemplateContext::load_vars(&sources, tmp.path()).unwrap();
    let ctx = TemplateContext::new(merged, Value::Mapping(serde_yaml::Mapping::new()), false);

    assert_eq!(ctx.resolve("lr").unwrap(), "0.01");
    assert_eq!(ctx.resolve("Train.epochs").unwrap(), "5");
}

#[test]
fn load_vars_selects_python_params_keys() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("params.py"), "lr = 0.01\nmomentum = 0.9\n").unwrap();
    let sources = vec![Value::String("params.py:lr".to_owned())];

    let merged = TemplateContext::load_vars(&sources, tmp.path()).unwrap();
    let ctx = TemplateContext::new(merged, Value::Mapping(serde_yaml::Mapping::new()), false);

    assert_eq!(ctx.resolve("lr").unwrap(), "0.01");
    assert!(matches!(
        ctx.resolve("momentum"),
        Err(WorkflowError::TemplateUndefined { .. })
    ));
}

#[test]
fn load_params_accepts_python_literal_assignments() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("params.py"),
        "model = {'lr': 0.01}\nwidths = [64, 128]\nflag = True\n",
    )
    .unwrap();

    let params = TemplateContext::load_params(&[PathBuf::from("params.py")], tmp.path()).unwrap();
    let ctx = TemplateContext::new(Value::Mapping(serde_yaml::Mapping::new()), params, false);

    assert_eq!(ctx.resolve("model.lr").unwrap(), "0.01");
    assert_eq!(ctx.resolve("widths.1").unwrap(), "128");
    assert_eq!(ctx.resolve("flag").unwrap(), "true");
}

#[test]
fn parse_file_ref_no_sections() {
    let (path, sections) = parse_file_ref("config/extra.yaml");
    assert_eq!(path, "config/extra.yaml");
    assert!(sections.is_empty());
}

#[test]
fn parse_file_ref_with_sections() {
    let (path, sections) = parse_file_ref("config/extra.yaml:section1,section2");
    assert_eq!(path, "config/extra.yaml");
    assert_eq!(sections, vec!["section1", "section2"]);
}
