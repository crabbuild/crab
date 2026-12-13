use super::*;

fn parse_doc(yaml: &str) -> Value {
    serde_yaml::from_str(yaml).unwrap()
}

fn key<'a>(map: &'a serde_yaml::Mapping, name: &str) -> &'a Value {
    map.get(Value::String(name.to_owned())).unwrap()
}

fn stage<'a>(doc: &'a Value, name: &str) -> &'a serde_yaml::Mapping {
    let root = doc.as_mapping().unwrap();
    let stages = key(root, "stages").as_mapping().unwrap();
    key(stages, name).as_mapping().unwrap()
}

fn stage_sequence<'a>(doc: &'a Value, stage_name: &str, field: &str) -> &'a Vec<Value> {
    key(stage(doc, stage_name), field).as_sequence().unwrap()
}

fn value_path(value: &Value) -> &str {
    match value {
        Value::String(path) => path,
        Value::Mapping(map) => key(map, "path").as_str().unwrap(),
        _ => unreachable!("expected path-like value"),
    }
}

#[test]
fn converts_simple_pipeline() {
    let dvc = r#"
stages:
  clean:
    cmd: python clean.py
    deps:
      - raw_data.csv
    outs:
      - clean_data.csv
  train:
    cmd: python train.py
    deps:
      - clean_data.csv
      - train.py
    outs:
      - model.pkl
    params:
      - train.lr
      - train.epochs
    metrics:
      - metrics.json
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 2);
    assert!(report.warnings.is_empty());
    assert!(yaml.contains("clean"));
    assert!(yaml.contains("train"));
    assert!(yaml.contains("python clean.py"));
    assert!(yaml.contains("model.pkl"));
}

#[test]
fn preserves_cmd_list_as_separate_shell_commands() {
    let dvc = r#"
stages:
  build:
    cmd:
      - mkdir -p output
      - python build.py
      - python validate.py
    deps:
      - build.py
    outs:
      - output/
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("- mkdir -p output"));
    assert!(yaml.contains("- python build.py"));
    assert!(yaml.contains("- python validate.py"));
}

#[test]
fn maps_always_changed_to_nondeterministic() {
    let dvc = r#"
stages:
  fetch_data:
    cmd: python fetch.py
    always_changed: true
    outs:
      - data.csv
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("nondeterministic"));
    assert!(!yaml.contains("always_changed"));
}

#[test]
fn converts_push_false_to_crab_output_push_policy() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pkl:
          cache: true
          push: false
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert!(report.warnings.is_empty());

    let doc = parse_doc(&yaml);
    let outs = stage_sequence(&doc, "train", "outs");
    let out = outs[0].as_mapping().unwrap();
    assert_eq!(key(out, "path").as_str(), Some("model.pkl"));
    assert_eq!(key(out, "cache").as_bool(), Some(true));
    assert_eq!(key(out, "push").as_bool(), Some(false));
}

#[test]
fn converts_dvc_path_key_out_settings_to_crab_structured_out() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pkl:
          cache: false
          persist: true
          desc: local intermediate
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert!(report.warnings.is_empty());

    let doc = parse_doc(&yaml);
    let outs = stage_sequence(&doc, "train", "outs");
    let out = outs[0].as_mapping().unwrap();
    assert_eq!(key(out, "path").as_str(), Some("model.pkl"));
    assert_eq!(key(out, "cache").as_bool(), Some(false));
    assert_eq!(key(out, "persist").as_bool(), Some(true));
}

#[test]
fn converts_dvc_path_field_out_settings_to_crab_structured_out() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    outs:
      - path: model.pkl
        cache: false
        persist: true
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert!(report.warnings.is_empty());

    let doc = parse_doc(&yaml);
    let outs = stage_sequence(&doc, "train", "outs");
    let out = outs[0].as_mapping().unwrap();
    assert_eq!(key(out, "path").as_str(), Some("model.pkl"));
    assert_eq!(key(out, "cache").as_bool(), Some(false));
    assert_eq!(key(out, "persist").as_bool(), Some(true));
}

#[test]
fn preserves_per_output_remote() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pkl:
          remote: myremote
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert!(report.warnings.is_empty());

    let doc = parse_doc(&yaml);
    let outs = stage_sequence(&doc, "train", "outs");
    let out = outs[0].as_mapping().unwrap();
    assert_eq!(key(out, "remote").as_str(), Some("myremote"));
}

#[test]
fn passes_through_foreach() {
    let dvc = r#"
stages:
  preprocess:
    foreach:
      - raw_a
      - raw_b
      - raw_c
    do:
      cmd: "python clean.py ${item}"
      deps:
        - ${item}.csv
      outs:
        - ${item}_clean.csv
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("foreach"));
    assert!(yaml.contains("${item}"));
}

#[test]
fn passes_through_matrix() {
    let dvc = r#"
stages:
  train:
    matrix:
      model: [resnet, vgg]
      dataset: [imagenet, cifar10]
    cmd: "python train.py --model ${item.model} --data ${item.dataset}"
    deps:
      - train.py
    outs:
      - models/${item.model}-${item.dataset}.pkl
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("matrix"));
    assert!(yaml.contains("${item.model}"));
}

#[test]
fn migrated_stage_level_dvc_plot_configs_parse() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    plots:
      - train_val_test:
          y:
            train.csv: [train_acc, val_acc]
            test.csv: test_acc
          x: epoch
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);

    let doc = parse_doc(&yaml);
    let plots = stage_sequence(&doc, "train", "plots");
    assert_eq!(plots.len(), 1);
    assert!(yaml.contains("train_val_test"));
    assert!(yaml.contains("train.csv"));
    assert!(yaml.contains("test.csv"));
}

#[test]
fn passes_through_vars() {
    let dvc = r#"
vars:
  - codedir: src
  - config/extra.yaml

stages:
  train:
    cmd: "python ${codedir}/train.py"
    deps:
      - ${codedir}/train.py
    outs:
      - model.pkl
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("vars"));
    assert!(yaml.contains("codedir"));
    assert!(yaml.contains("${codedir}"));
}

#[test]
fn passes_through_top_level_params_metrics_and_file_scoped_stage_params() {
    let dvc = r#"
params:
  - params.yaml
  - custom.yaml
metrics:
  - reports/summary.json

stages:
  train:
    cmd: python train.py
    params:
      - model.lr
      - custom.yaml:
          - model.dropout
      - all.json:
    metrics:
      - metrics/train.json
    outs:
      - model.pkl
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);

    let doc = parse_doc(&yaml);
    let root = doc.as_mapping().unwrap();
    let params = key(root, "params").as_sequence().unwrap();
    let metrics = key(root, "metrics").as_sequence().unwrap();
    assert_eq!(params[0].as_str(), Some("params.yaml"));
    assert_eq!(params[1].as_str(), Some("custom.yaml"));
    assert_eq!(metrics[0].as_str(), Some("reports/summary.json"));

    let stage_params = stage_sequence(&doc, "train", "params");
    assert_eq!(stage_params[0].as_str(), Some("model.lr"));
    assert!(
        stage_params[1]
            .as_mapping()
            .unwrap()
            .contains_key(Value::String("custom.yaml".to_owned()))
    );
    assert!(
        stage_params[2]
            .as_mapping()
            .unwrap()
            .contains_key(Value::String("all.json".to_owned()))
    );
}

#[test]
fn migrated_stage_metric_settings_parse_as_metric_output() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    metrics:
      - metrics/train.json:
          cache: false
          persist: true
          push: false
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);

    let doc = parse_doc(&yaml);
    let metrics = stage_sequence(&doc, "train", "metrics");
    let metric = metrics[0].as_mapping().unwrap();
    assert!(metric.contains_key(Value::String("metrics/train.json".to_owned())));
    let settings = metric
        .get(Value::String("metrics/train.json".to_owned()))
        .unwrap()
        .as_mapping()
        .unwrap();
    assert_eq!(key(settings, "cache").as_bool(), Some(false));
    assert_eq!(key(settings, "persist").as_bool(), Some(true));
    assert_eq!(key(settings, "push").as_bool(), Some(false));
}

#[test]
fn passes_through_top_level_artifacts_metadata() {
    let dvc = r#"
artifacts:
  cv-classification:
    path: models/resnet.pt
    type: model
    desc: CV classification model
    labels:
      - resnet50
      - classification
    meta:
      framework: pytorch

stages:
  train:
    cmd: python train.py
    outs:
      - models/resnet.pt
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("artifacts"));
    assert!(yaml.contains("cv-classification"));
    assert!(yaml.contains("models/resnet.pt"));
    let doc = parse_doc(&yaml);
    assert!(
        doc.as_mapping()
            .unwrap()
            .contains_key(Value::String("artifacts".to_owned()))
    );
}

#[test]
fn migrates_artifacts_only_dvc_yaml() {
    let dvc = r#"
artifacts:
  cv-classification:
    path: models/resnet.pt
    type: model
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 0);
    assert!(yaml.contains("artifacts"));
    assert!(!yaml.contains("stages"));
    let doc = parse_doc(&yaml);
    assert!(
        !doc.as_mapping()
            .unwrap()
            .contains_key(Value::String("stages".to_owned()))
    );
}

#[test]
fn passes_through_wdir_and_frozen() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    wdir: training/
    frozen: true
    deps:
      - data.csv
    outs:
      - model.pkl
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("wdir"));
    assert!(yaml.contains("frozen"));
}

#[test]
fn passes_through_desc_and_meta() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    desc: "Train the model"
    meta:
      team: ml-platform
      cost_center: research
    deps:
      - train.py
    outs:
      - model.pkl
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert_eq!(report.stages_converted, 1);
    assert!(yaml.contains("desc"));
    assert!(yaml.contains("meta"));
    assert!(yaml.contains("Train the model"));
}

#[test]
fn migrates_live_mapping_to_directory_out_and_metric() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    live:
      dvclive:
        summary: true
        html: true
    outs:
      - model.pkl
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert!(report.warnings.is_empty());

    let doc = parse_doc(&yaml);
    let metrics = stage_sequence(&doc, "train", "metrics");
    let plots = stage_sequence(&doc, "train", "plots");
    assert_eq!(metrics[0].as_str(), Some("dvclive/metrics.json"));
    assert_eq!(plots[0].as_str(), Some("dvclive/plots"));

    let outs = stage_sequence(&doc, "train", "outs");
    let live_out = outs
        .iter()
        .filter_map(Value::as_mapping)
        .find(|out| key(out, "path").as_str() == Some("dvclive"))
        .unwrap();
    assert_eq!(key(live_out, "kind").as_str(), Some("directory"));
}

#[test]
fn migrates_live_string_and_options_only_default_dir() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    live:
      - runs/live
      - summary: true
        html: true
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert!(report.warnings.is_empty());

    let doc = parse_doc(&yaml);
    let metric_paths: Vec<_> = stage_sequence(&doc, "train", "metrics")
        .iter()
        .map(Value::as_str)
        .collect();
    assert_eq!(
        metric_paths,
        vec![Some("runs/live/metrics.json"), Some("dvclive/metrics.json")]
    );
    let plot_paths: Vec<_> = stage_sequence(&doc, "train", "plots")
        .iter()
        .map(Value::as_str)
        .collect();
    assert_eq!(
        plot_paths,
        vec![Some("runs/live/plots"), Some("dvclive/plots")]
    );
    let out_paths: Vec<_> = stage_sequence(&doc, "train", "outs")
        .iter()
        .map(value_path)
        .collect();
    assert!(out_paths.contains(&"runs/live"));
    assert!(out_paths.contains(&"dvclive"));
}

#[test]
fn live_migration_deduplicates_existing_outs_and_metrics() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    live: dvclive
    outs:
      - dvclive:
          kind: directory
    metrics:
      - dvclive/metrics.json
"#;
    let (yaml, report) = convert_dvc_to_crab(dvc).unwrap();
    assert!(report.warnings.is_empty());

    let doc = parse_doc(&yaml);
    assert_eq!(
        stage_sequence(&doc, "train", "outs")
            .iter()
            .filter(|out| value_path(out) == "dvclive")
            .count(),
        1
    );
    assert_eq!(
        stage_sequence(&doc, "train", "metrics")
            .iter()
            .filter(|path| path.as_str() == Some("dvclive/metrics.json"))
            .count(),
        1
    );
    assert_eq!(
        stage_sequence(&doc, "train", "plots")
            .iter()
            .filter(|path| path.as_str() == Some("dvclive/plots"))
            .count(),
        1
    );
}

#[test]
fn rejects_checkpoint_output_without_losing_its_semantics() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pt:
          checkpoint: true
          push: false
"#;
    let error = convert_dvc_to_crab(dvc).unwrap_err();
    assert!(matches!(
        error,
        WorkflowError::DvcMigrationInvalid { key, origin }
            if key == "dvc_checkpoint_unsupported"
                && origin.contains("model.pt")
    ));
}

#[test]
fn error_on_unsupported_metadata_only_yaml() {
    let dvc = r#"
foo:
  bar: baz
"#;
    let result = convert_dvc_to_crab(dvc);
    assert!(result.is_err());
}

#[test]
fn rejects_unknown_stage_fields_before_serializing_output() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pkl
    unknown_dvc_feature: true
"#;
    let error = convert_dvc_to_crab(dvc).unwrap_err();
    assert!(matches!(
        error,
        WorkflowError::DvcMigrationInvalid { key, .. }
            if key == "dvc_stage_field_unsupported"
    ));
}

#[test]
fn rejects_unknown_output_settings_before_serializing_output() {
    let dvc = r#"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pkl:
          cache: true
          unknown_dvc_feature: true
"#;
    let error = convert_dvc_to_crab(dvc).unwrap_err();
    assert!(matches!(
        error,
        WorkflowError::DvcMigrationInvalid { key, .. }
            if key == "dvc_output_field_unsupported"
    ));
}
