use super::*;

#[test]
fn parses_minimal_single_stage() {
    let yaml = r#"
stages:
  clean:
    cmd: "python clean.py"
"#;
    let wf = parse(yaml).expect("parse");
    assert_eq!(wf.stages.len(), 1);
    let stage = wf
        .stages
        .get(&StageName::parse("clean").unwrap())
        .expect("clean");
    assert!(matches!(stage.cmd, Cmd::Shell(ref s) if s == "python clean.py"));
    assert!(stage.deps.is_empty());
    assert!(stage.outs.is_empty());
}

#[test]
fn parses_dvc_cmd_list_as_separate_shell_commands() {
    let yaml = r#"
stages:
  build:
    cmd:
      - mkdir -p output
      - python build.py
      - python validate.py
"#;
    let wf = parse(yaml).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("build").unwrap())
        .expect("build");
    assert!(matches!(
        stage.cmd,
        Cmd::ShellList(ref commands) if commands == &vec![
            "mkdir -p output".to_owned(),
            "python build.py".to_owned(),
            "python validate.py".to_owned(),
        ]
    ));
}

#[test]
fn rejects_empty_argv_command() {
    let yaml = r#"
stages:
  empty:
    cmd:
      argv: []
"#;
    let error = parse(yaml).unwrap_err();
    assert!(matches!(
        error,
        WorkflowError::YamlInvalid { key, origin }
            if key == "stage 'empty' cmd" && origin == "argv must contain a program"
    ));
}

#[test]
fn accepts_dvc_top_level_artifacts_metadata() {
    let yaml = r#"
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
    cmd: "python train.py"
    outs:
      - models/resnet.pt
"#;
    let wf = parse(yaml).expect("parse DVC artifacts metadata");
    assert_eq!(wf.stages.len(), 1);
    assert!(wf.stages.contains_key(&StageName::parse("train").unwrap()));
    assert_eq!(
        wf.artifacts.schema_version,
        ArtifactMetadata::SCHEMA_VERSION
    );
    assert_eq!(wf.artifacts.declarations.len(), 1);
    assert!(wf.artifacts.declarations.contains_key("cv-classification"));
}

#[test]
fn preserves_checkpoint_output_semantics() {
    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    outs:
      - path: model.pt
        checkpoint: true
"#;
    let workflow = parse(yaml).expect("checkpoint field should remain explicit");
    assert!(workflow.stages[&StageName::parse("train").unwrap()].outs[0].checkpoint);
}

#[test]
fn rejects_empty_dvc_cmd_list() {
    let yaml = r#"
stages:
  build:
    cmd: []
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::YamlInvalid { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn parses_full_schema() {
    let yaml = r#"
params:
  - params.yaml
metrics:
  - metrics/train.json
plots:
  - metrics/roc.csv
defaults:
  env: allowlist
  retry:
    max_attempts: 2
stages:
  clean:
    cmd: "python clean.py"
    deps:
      - data/raw.csv
      - src/clean.py
    outs:
      - data/clean.parquet
  train:
    cmd:
      argv: ["python", "train.py"]
    deps:
      - data/clean.parquet
    params:
      - model.lr
      - model.epochs
    outs:
      - path: models/model.pkl
        kind: file
        cache: true
        max_bytes: 1048576
    metrics:
      - metrics/train.json
    env:
      - CUDA_VISIBLE_DEVICES
    retry:
      max_attempts: 3
      on_signals: [9]
    timeout: "6h"
  notify:
    cmd: "./notify.sh"
    deps:
      - reports/summary.html
    side_effects: true
    on_cache_hit: "./notify.sh --resend"
"#;
    let wf = parse(yaml).expect("parse full schema");
    assert_eq!(wf.params, vec![PathBuf::from("params.yaml")]);
    assert_eq!(wf.metrics, vec![PathBuf::from("metrics/train.json")]);
    assert_eq!(wf.plots, vec![PathBuf::from("metrics/roc.csv")]);

    let train = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(
        matches!(train.cmd, Cmd::Argv(ref v) if v == &vec!["python".to_owned(), "train.py".to_owned()])
    );
    assert_eq!(train.params.len(), 2);
    assert_eq!(train.params[0].as_str(), "model.lr");
    assert_eq!(train.outs.len(), 1);
    assert_eq!(train.outs[0].max_bytes, Some(1_048_576));
    assert!(
        matches!(train.env, EnvSpec::Allowlist(ref v) if v == &vec!["CUDA_VISIBLE_DEVICES".to_owned()])
    );
    let retry = train.retry.as_ref().expect("train retry");
    assert_eq!(retry.max_attempts, 3);
    assert_eq!(retry.on_signals, vec![9]);
    assert_eq!(train.timeout, Some(Duration::from_secs(6 * 3600)));

    let notify = wf
        .stages
        .get(&StageName::parse("notify").unwrap())
        .expect("notify stage");
    assert!(notify.side_effects);
    assert!(matches!(notify.on_cache_hit, Some(Cmd::Shell(ref s)) if s == "./notify.sh --resend"));
}

#[test]
fn parses_file_scoped_stage_params() {
    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    params:
      - model.lr
      - custom.yaml:
          - epochs
          - model.dropout
      - all.json:
"#;
    let wf = parse(yaml).expect("parse file-scoped params");
    let train = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");

    assert_eq!(train.params.len(), 4);
    assert_eq!(train.params[0].as_str(), "model.lr");
    assert_eq!(train.params[1].file(), Some(Path::new("custom.yaml")));
    assert_eq!(train.params[1].key(), Some("epochs"));
    assert_eq!(train.params[1].lock_key_for("epochs"), "custom.yaml:epochs");
    assert_eq!(train.params[2].file(), Some(Path::new("custom.yaml")));
    assert_eq!(train.params[2].key(), Some("model.dropout"));
    assert_eq!(train.params[3].file(), Some(Path::new("all.json")));
    assert!(train.params[3].tracks_all());
}

#[test]
fn rejects_unknown_top_level_field() {
    let yaml = r#"
surprise: true
stages:
  a:
    cmd: "true"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::YamlParse { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn rejects_unknown_stage_field() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    whatever: 5
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::YamlParse { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn rejects_unknown_retry_field() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    retry:
      max_attempts: 3
      bogus: 1
"#;
    let err = parse(yaml).unwrap_err();
    assert!(matches!(err, WorkflowError::YamlParse { .. }));
}

#[test]
fn rejects_invalid_stage_name() {
    let yaml = r#"
stages:
  "bad name":
    cmd: "true"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::StageNameInvalid { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn parse_error_display_includes_line_number() {
    // Malformed YAML — unterminated mapping. serde_yaml's
    // Display impl includes the position; we only need to
    // confirm a digit is somewhere in the error text.
    let yaml = "stages:\n  clean:\n    cmd: [\n";
    let err = parse(yaml).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.chars().any(|c| c.is_ascii_digit()),
        "no line number in: {msg}"
    );
}

#[test]
fn parse_error_surfaces_source_location() {
    // Confirm `serde_yaml::Error::location()` yields a line
    // position through the `#[source]` chain. This is what
    // the error catalog's `details_json` will report.
    let yaml = "stages:\n  clean:\n    cmd: [unterminated\n";
    let err = parse(yaml).unwrap_err();
    let WorkflowError::YamlParse { source, .. } = &err else {
        panic!("wrong variant: {err}");
    };
    let loc = source.location().expect("serde_yaml reports location");
    assert!(loc.line() >= 1);
}

#[test]
fn parse_at_attaches_path_to_error() {
    let path = std::path::PathBuf::from("workflows/broken.yaml");
    let err = parse_at(&path, "stages: [oops").unwrap_err();
    match err {
        WorkflowError::YamlParse { path: p, .. } => assert_eq!(p, path),
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn parses_all_dep_forms() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    deps:
      - data/raw.csv
      - path: data/clean.parquet
      - crab:
          repo: "bucket/other"
          rev: "main"
          path: "shared/ref.bin"
      - git:
          url: "https://example.com/repo.git"
          rev: "deadbeef"
          path: "src/util.py"
      - url:
          url: "https://example.com/blob.bin"
          digest: "b3:0000"
      - oci:
          reference: "registry/img:tag"
          digest: "sha256:0000"
      - stage_out:
          stage: "upstream"
          out: "out/file.bin"
"#;
    let wf = parse(yaml).expect("parse all dep forms");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.deps.len(), 7);
    assert!(matches!(stage.deps[0], Dep::Path(ref p) if p == &PathBuf::from("data/raw.csv")));
    assert!(matches!(stage.deps[1], Dep::Path(ref p) if p == &PathBuf::from("data/clean.parquet")));
    assert!(matches!(stage.deps[2], Dep::CrabRef { .. }));
    assert!(matches!(stage.deps[3], Dep::GitRef { .. }));
    assert!(matches!(stage.deps[4], Dep::Url { .. }));
    assert!(matches!(stage.deps[5], Dep::OciImage { .. }));
    assert!(matches!(stage.deps[6], Dep::StageOut { .. }));
}

#[test]
fn parses_dvc_style_url_string_deps_as_url_deps() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    deps:
      - https://example.com/data.txt
      - s3://bucket/data.txt
      - data/local.txt
"#;
    let wf = parse(yaml).expect("parse url string deps");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert!(
        matches!(stage.deps[0], Dep::Url { ref url, digest: None } if url == "https://example.com/data.txt")
    );
    assert!(
        matches!(stage.deps[1], Dep::Url { ref url, digest: None } if url == "s3://bucket/data.txt")
    );
    assert!(
        matches!(stage.deps[2], Dep::Path(ref path) if path == &PathBuf::from("data/local.txt"))
    );
}

#[test]
fn parses_out_forms() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    outs:
      - data/simple.bin
      - path: data/dir
        kind: directory
        cache: false
        push: false
        persist: true
        max_bytes: 4096
      - model.pkl:
          cache: false
          push: false
          persist: true
          desc: "compat metadata"
      - metrics.json:
"#;
    let wf = parse(yaml).expect("parse outs");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.outs.len(), 4);
    assert_eq!(stage.outs[0].kind, OutKind::File);
    assert!(stage.outs[0].cache);
    assert_eq!(stage.outs[1].kind, OutKind::Directory);
    assert!(!stage.outs[1].cache);
    assert!(!stage.outs[1].push);
    assert!(stage.outs[1].persist);
    assert_eq!(stage.outs[1].max_bytes, Some(4096));
    assert_eq!(stage.outs[2].path, PathBuf::from("model.pkl"));
    assert!(!stage.outs[2].cache);
    assert!(!stage.outs[2].push);
    assert!(stage.outs[2].persist);
    assert_eq!(stage.outs[3].path, PathBuf::from("metrics.json"));
    assert!(stage.outs[3].cache);
}

#[test]
fn parses_file_url_outs_as_uncached_external_local_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let raw = url::Url::from_file_path(tmp.path().join("raw.bin"))
        .unwrap()
        .to_string();
    let mapped = url::Url::from_file_path(tmp.path().join("mapped.bin"))
        .unwrap()
        .to_string();
    let structured = url::Url::from_file_path(tmp.path().join("structured.bin"))
        .unwrap()
        .to_string();
    let yaml = format!(
        "stages:\n  a:\n    cmd: \"true\"\n    outs:\n      - \"{raw}\"\n      - \"{mapped}\":\n          persist: true\n      - path: \"{structured}\"\n"
    );

    let wf = parse(&yaml).expect("parse file URL outs");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.outs.len(), 3);
    for out in &stage.outs {
        assert!(out.path.is_absolute());
        assert!(!out.cache);
        assert!(!out.push);
    }
    assert!(stage.outs[1].persist);
}

#[test]
fn parses_provider_url_outs_as_uncached_external_outputs() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    outs:
      - s3://bucket/model.pkl
      - azure://container/metrics.json:
          kind: directory
          persist: true
      - path: remote://models/checkpoints/latest
"#;

    let wf = parse(yaml).expect("parse provider URL outs");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();

    assert_eq!(stage.outs.len(), 3);
    assert_eq!(stage.outs[0].path, PathBuf::from("s3://bucket/model.pkl"));
    assert_eq!(
        stage.outs[1].path,
        PathBuf::from("azure://container/metrics.json")
    );
    assert_eq!(stage.outs[1].kind, OutKind::Directory);
    assert!(stage.outs[1].persist);
    assert_eq!(
        stage.outs[2].path,
        PathBuf::from("remote://models/checkpoints/latest")
    );
    for out in &stage.outs {
        assert!(out.is_external_url());
        assert!(!out.cache);
        assert!(!out.push);
    }
}

#[test]
fn parses_dvc_path_key_out_with_remote() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    outs:
      - model.pkl:
          remote: cold-storage
"#;
    let wf = parse(yaml).expect("parse out remote");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.outs[0].remote.as_deref(), Some("cold-storage"));
}

#[test]
fn parses_structured_out_with_remote() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    outs:
      - path: model.pkl
        remote: cold-storage
"#;
    let wf = parse(yaml).expect("parse structured out remote");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.outs[0].remote.as_deref(), Some("cold-storage"));
}

#[test]
fn rejects_empty_out_remote_name() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    outs:
      - model.pkl:
          remote: ""
"#;
    let err = parse(yaml).unwrap_err();
    assert!(matches!(err, WorkflowError::StageOutMalformed { .. }));
}

#[test]
fn rejects_out_with_double_dot() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    outs:
      - "outs/../escape"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(matches!(err, WorkflowError::StageOutMalformed { .. }));
}

#[test]
fn rejects_on_cache_hit_without_side_effects() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    on_cache_hit: "./replay.sh"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::YamlInvalid { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn rejects_dep_map_with_multiple_discriminators() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    deps:
      - path: "a.bin"
        url:
          url: "https://x"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(matches!(err, WorkflowError::YamlInvalid { .. }));
}

#[test]
fn rejects_dep_map_with_no_discriminator() {
    // Empty map — serde will accept it because all fields are
    // Option and default, but `into_dep` must reject it.
    let yaml = r#"
stages:
  a:
    cmd: "true"
    deps:
      - {}
"#;
    let err = parse(yaml).unwrap_err();
    // An empty inline map parses as RawDepStructured with all
    // Nones, which is our error path.
    assert!(
        matches!(
            err,
            WorkflowError::YamlInvalid { .. } | WorkflowError::YamlParse { .. }
        ),
        "wrong variant: {err}"
    );
}

#[test]
fn env_accepts_named_and_list_forms() {
    let yaml_named = r#"
stages:
  a:
    cmd: "true"
    env: empty
"#;
    let wf = parse(yaml_named).expect("named env");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert!(matches!(stage.env, EnvSpec::Empty));

    let yaml_list = r#"
stages:
  b:
    cmd: "true"
    env: ["PATH", "HOME"]
"#;
    let wf = parse(yaml_list).expect("list env");
    let stage = wf.stages.get(&StageName::parse("b").unwrap()).unwrap();
    assert!(
        matches!(stage.env, EnvSpec::Allowlist(ref v) if v == &vec!["PATH".to_owned(), "HOME".to_owned()])
    );
}

#[test]
fn defaults_apply_when_stage_omits_fields() {
    let yaml = r#"
defaults:
  env: empty
  retry:
    max_attempts: 5
stages:
  a:
    cmd: "true"
"#;
    let wf = parse(yaml).expect("defaults");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert!(matches!(stage.env, EnvSpec::Empty));
    let retry = stage.retry.as_ref().expect("inherited retry");
    assert_eq!(retry.max_attempts, 5);
}

#[test]
fn stage_retry_overrides_defaults() {
    let yaml = r#"
defaults:
  retry:
    max_attempts: 5
stages:
  a:
    cmd: "true"
    retry:
      max_attempts: 2
"#;
    let wf = parse(yaml).expect("override");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.retry.as_ref().unwrap().max_attempts, 2);
}

#[test]
fn timeout_parses_hms_suffixes() {
    for (input, expected_secs) in [("90s", 90u64), ("5m", 300), ("2h", 7200), ("500ms", 0)] {
        let yaml = format!("stages:\n  a:\n    cmd: \"true\"\n    timeout: \"{input}\"\n");
        let wf = parse(&yaml).expect("timeout");
        let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
        let got = stage.timeout.expect("timeout set");
        assert_eq!(got.as_secs(), expected_secs, "input {input}");
    }
}

#[test]
fn timeout_rejects_invalid_string() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    timeout: "forever"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(matches!(err, WorkflowError::YamlInvalid { .. }));
}

#[test]
fn stage_name_rejects_unicode() {
    let yaml = r#"
stages:
  "café":
    cmd: "true"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(matches!(err, WorkflowError::StageNameInvalid { .. }));
}

#[test]
fn stage_name_rejects_slash() {
    let yaml = r#"
stages:
  "nested/name":
    cmd: "true"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(matches!(err, WorkflowError::StageNameInvalid { .. }));
}

#[test]
fn roundtrip_yields_equivalent_workflow() {
    // Parse the canonical full-schema example, re-emit each
    // stage via `serde_yaml::to_string` using [`Stage`]'s derive,
    // then re-parse the emitted fragment — the resulting Stage
    // must be field-equal to the original. This guards against
    // silent fields being dropped in the raw → Stage lowering.
    let yaml = r#"
stages:
  a:
    cmd: "echo hi"
    deps: [in.txt]
    outs: [out.txt]
    nondeterministic: true
"#;
    let wf = parse(yaml).expect("parse");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    let emitted = serde_yaml::to_string(stage).expect("serialize");
    let reparsed: Stage = serde_yaml::from_str(&emitted).expect("reparse");
    assert_eq!(stage, &reparsed);
}

#[test]
fn dvc_always_changed_sets_nondeterministic_flag() {
    let yaml = r#"
stages:
  pull_latest:
    cmd: "python pull_latest.py"
    deps:
      - pull_latest.py
    outs:
      - latest.csv
    always_changed: true
"#;
    let wf = parse(yaml).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("pull_latest").unwrap())
        .unwrap();
    assert!(stage.nondeterministic);
    assert!(stage.always_changed());
}

#[test]
fn semantic_validation_rejects_non_finite_retry_multipliers() {
    for multiplier in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        // Programmatic callers can construct policies without YAML parsing.
        let mut workflow = parse("stages:\n  a:\n    cmd: 'true'\n").unwrap();
        let stage = workflow.stages.values_mut().next().unwrap();
        stage.retry = Some(RetryPolicy {
            backoff_multiplier: multiplier,
            ..RetryPolicy::no_retry()
        });
        let errors = validate_semantics(&workflow);

        assert!(
            errors.iter().any(|error| matches!(
                error,
                WorkflowError::WorkflowValidation { field, .. }
                    if field == "stage 'a' retry.backoff_multiplier"
            )),
            "accepted {multiplier}"
        );
    }
}

#[test]
fn parsing_rejects_invalid_stage_and_default_retry_policies() {
    for (field, value) in [
        ("max_attempts", "0"),
        ("backoff_multiplier", "-1"),
        ("backoff_multiplier", ".nan"),
        ("backoff_multiplier", ".inf"),
        ("backoff_multiplier", "-.inf"),
    ] {
        for (yaml, owner) in [
            (
                format!("stages:\n  a:\n    cmd: 'true'\n    retry:\n      {field}: {value}\n"),
                "a",
            ),
            (
                format!(
                    "defaults:\n  retry:\n    {field}: {value}\nstages:\n  a:\n    cmd: 'true'\n"
                ),
                "_defaults",
            ),
        ] {
            let error = parse(&yaml).expect_err("invalid retry policy");
            assert!(matches!(
                error,
                WorkflowError::WorkflowValidation { field: actual, .. }
                    if actual == format!("stage '{owner}' retry.{field}")
            ));
        }
    }
}

#[test]
fn parsing_preserves_nonnegative_finite_retry_multipliers() {
    for multiplier in [0.0, 0.5, 1.0, 2.0] {
        let yaml = format!(
            "stages:\n  a:\n    cmd: 'true'\n    retry:\n      backoff_multiplier: {multiplier}\n"
        );
        let workflow = parse(&yaml).expect("valid finite multiplier");
        assert!(validate_semantics(&workflow).is_empty());
    }
}

#[test]
fn retry_durations_parse() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    retry:
      max_attempts: 3
      initial_backoff: "500ms"
      max_backoff: "10s"
      backoff_multiplier: 2.0
      on_exit_codes: [1, 2]
      on_timeout: true
"#;
    let wf = parse(yaml).expect("parse");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    let retry = stage.retry.as_ref().expect("retry");
    assert_eq!(retry.max_attempts, 3);
    assert_eq!(retry.initial_backoff, Duration::from_millis(500));
    assert_eq!(retry.max_backoff, Duration::from_secs(10));
    assert!((retry.backoff_multiplier - 2.0).abs() < f64::EPSILON);
    assert_eq!(retry.on_exit_codes, vec![1, 2]);
    assert!(retry.on_timeout);
}

#[test]
fn dvc_plot_id_is_preserved_for_multi_source_plots() {
    let yaml = r#"
plots:
  - train_val_test:
      x: epoch
      y:
        metrics/train.csv: [train_loss, val_loss]
        metrics/test.csv: test_loss
      title: Compare loss
      template: linear
"#;
    let wf = parse(yaml).expect("parse plot id");

    assert_eq!(
        wf.plots,
        vec![
            PathBuf::from("metrics/train.csv"),
            PathBuf::from("metrics/test.csv"),
        ]
    );
    assert_eq!(wf.plot_configs.len(), 2);
    assert!(
        wf.plot_configs
            .iter()
            .all(|config| config.id.as_deref() == Some("train_val_test"))
    );
    assert!(wf.plot_configs.iter().any(|config| config.path.as_path()
        == Path::new("metrics/train.csv")
        && config.y == vec!["train_loss", "val_loss"]));
    assert!(wf.plot_configs.iter().any(|config| config.path.as_path()
        == Path::new("metrics/test.csv")
        && config.y == vec!["test_loss"]));
}

#[test]
fn dvc_plot_id_can_source_x_from_a_different_file() {
    let yaml = r#"
plots:
  - confusion:
      x:
        actual.csv: actual_class
      y:
        preds.csv: predicted_class
      template: confusion
"#;
    let wf = parse(yaml).expect("parse cross-file plot");

    assert_eq!(wf.plots, vec![PathBuf::from("preds.csv")]);
    assert_eq!(wf.plot_configs.len(), 1);
    let config = &wf.plot_configs[0];
    assert_eq!(config.id.as_deref(), Some("confusion"));
    assert_eq!(config.path, PathBuf::from("preds.csv"));
    assert_eq!(config.x_path, Some(PathBuf::from("actual.csv")));
    assert_eq!(config.x.as_deref(), Some("actual_class"));
    assert_eq!(config.y, vec!["predicted_class"]);
    assert_eq!(config.template.as_deref(), Some("confusion"));
}

#[test]
fn parses_resources_block() {
    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    resources:
      gpu: 1
      memory: "16G"
      cpu: 4
"#;
    let wf = parse(yaml).expect("parse resources");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert_eq!(stage.resources.gpu, 1);
    assert_eq!(stage.resources.cpu, 4);
    assert_eq!(stage.resources.memory_bytes, 16 * 1024 * 1024 * 1024);
}

#[test]
fn resources_defaults_when_omitted() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
"#;
    let wf = parse(yaml).expect("parse");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.resources.cpu, 1);
    assert_eq!(stage.resources.gpu, 0);
    assert_eq!(stage.resources.memory_bytes, 0);
}

#[test]
fn resources_partial_fields() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    resources:
      gpu: 2
"#;
    let wf = parse(yaml).expect("parse partial resources");
    let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
    assert_eq!(stage.resources.gpu, 2);
    assert_eq!(stage.resources.cpu, 1);
    assert_eq!(stage.resources.memory_bytes, 0);
}

#[test]
fn resources_memory_suffixes() {
    for (input, expected) in [
        ("1K", 1024u64),
        ("1KB", 1024),
        ("512M", 512 * 1024 * 1024),
        ("512MB", 512 * 1024 * 1024),
        ("2G", 2 * 1024 * 1024 * 1024),
        ("2GB", 2 * 1024 * 1024 * 1024),
        ("1T", 1024u64 * 1024 * 1024 * 1024),
        ("1073741824", 1073741824),
    ] {
        let yaml = format!(
            "stages:\n  a:\n    cmd: \"true\"\n    resources:\n      memory: \"{input}\"\n"
        );
        let wf = parse(&yaml).unwrap_or_else(|e| panic!("failed for {input}: {e}"));
        let stage = wf.stages.get(&StageName::parse("a").unwrap()).unwrap();
        assert_eq!(
            stage.resources.memory_bytes, expected,
            "memory mismatch for input '{input}'"
        );
    }
}

#[test]
fn resources_rejects_unknown_field() {
    let yaml = r#"
stages:
  a:
    cmd: "true"
    resources:
      gpu: 1
      tpu: 2
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::YamlParse { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn template_substitution_in_cmd() {
    let vars = serde_yaml::from_str("codedir: src").unwrap();
    let params = serde_yaml::from_str("model:\n  lr: 0.001").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd: "python ${codedir}/train.py --lr ${model.lr}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse with context");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python src/train.py --lr 0.001"
    ));
}

#[test]
fn parse_with_base_dir_loads_default_params_yaml_for_templates() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("params.yaml"),
        "codedir: src\nmodel:\n  lr: 0.001\n  filename: model.pkl\n",
    )
    .unwrap();

    let yaml = r#"
stages:
  train:
    cmd: "python ${codedir}/train.py --lr ${model.lr}"
    outs:
      - ${model.filename}
"#;
    let wf = parse_with_base_dir(yaml, tmp.path()).expect("parse with default params.yaml");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python src/train.py --lr 0.001"
    ));
    assert_eq!(stage.outs[0].path, PathBuf::from("model.pkl"));
}

#[test]
fn vars_python_params_file_drives_template_substitution() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("params.py"),
        "codedir = 'src'\nclass Train:\n    lr = 0.01\n",
    )
    .unwrap();

    let yaml = r#"
vars:
  - params.py
stages:
  train:
    cmd: "python ${codedir}/train.py --lr ${Train.lr}"
"#;
    let wf = parse_with_base_dir(yaml, tmp.path()).expect("parse with Python vars file");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python src/train.py --lr 0.01"
    ));
}

#[test]
fn vars_file_selector_drives_template_substitution() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("params.yaml"),
        "clean:\n  filename: data/clean.csv\nfeats:\n  dirname: features\ntrain:\n  epochs: 5\n",
    )
    .unwrap();

    let yaml = r#"
vars:
  - params.yaml:
      - clean
      - feats
stages:
  featurize:
    cmd: "python featurize.py ${clean.filename} ${feats.dirname}"
"#;
    let wf = parse_with_base_dir(yaml, tmp.path()).expect("parse with vars selector");
    let stage = wf
        .stages
        .get(&StageName::parse("featurize").unwrap())
        .expect("featurize stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python featurize.py data/clean.csv features"
    ));
}

#[test]
fn command_template_unpacks_dictionary_params() {
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let params = serde_yaml::from_str(
        "mydict:\n  foo: foo\n  bar: 1\n  bool: true\n  nested:\n    baz: bar\n  list: [2, 3, 'qux']\n",
    )
    .unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd: "R train.r ${mydict}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse with context");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s)
            if s == "R train.r --foo 'foo' --bar 1 --bool --nested.baz 'bar' --list 2 3 'qux'"
    ));
}

#[test]
fn template_substitution_in_deps_and_outs() {
    let vars = serde_yaml::from_str("datadir: data/processed").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  clean:
    cmd: "python clean.py"
    deps:
      - ${datadir}/raw.csv
    outs:
      - ${datadir}/clean.parquet
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("clean").unwrap())
        .expect("clean stage");
    assert!(matches!(
        stage.deps[0],
        Dep::Path(ref p) if p == &PathBuf::from("data/processed/raw.csv")
    ));
    assert_eq!(
        stage.outs[0].path,
        PathBuf::from("data/processed/clean.parquet")
    );
}

#[test]
fn template_substitution_in_dvc_path_key_out() {
    let vars = serde_yaml::from_str("model:\n  path: models/us.pkl").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    outs:
      - ${model.path}:
          cache: false
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse with context");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert_eq!(stage.outs[0].path, PathBuf::from("models/us.pkl"));
    assert!(!stage.outs[0].cache);
}

#[test]
fn template_substitution_in_argv_cmd() {
    let vars = serde_yaml::from_str("script: train.py").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd:
      argv: ["python", "${script}"]
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Argv(ref v) if v == &vec!["python".to_owned(), "train.py".to_owned()]
    ));
}

#[test]
fn template_substitution_in_dvc_cmd_list() {
    let vars = serde_yaml::from_str("codedir: src").unwrap();
    let params = serde_yaml::from_str("model:\n  lr: 0.001").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd:
      - mkdir -p models
      - python ${codedir}/train.py --lr ${model.lr}
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse with context");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::ShellList(ref commands) if commands == &vec![
            "mkdir -p models".to_owned(),
            "python src/train.py --lr 0.001".to_owned(),
        ]
    ));
}

#[test]
fn template_undefined_key_includes_stage_and_field() {
    let ctx = TemplateContext::empty();
    let yaml = r#"
stages:
  train:
    cmd: "python --lr ${model.lr}"
"#;
    let err = parse_with_context(yaml, &ctx).unwrap_err();
    match err {
        WorkflowError::TemplateUndefined { key, field, stage } => {
            assert_eq!(key, "model.lr");
            assert_eq!(field, "cmd");
            assert_eq!(stage, "train");
        }
        other => panic!("wrong error variant: {other}"),
    }
}

#[test]
fn no_templates_passes_through_unchanged() {
    let ctx = TemplateContext::empty();
    let yaml = r#"
stages:
  clean:
    cmd: "python clean.py"
    deps:
      - data/raw.csv
    outs:
      - data/clean.parquet
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("clean").unwrap())
        .expect("clean stage");
    assert!(matches!(stage.cmd, Cmd::Shell(ref s) if s == "python clean.py"));
    assert!(matches!(stage.deps[0], Dep::Path(ref p) if p == &PathBuf::from("data/raw.csv")));
    assert_eq!(stage.outs[0].path, PathBuf::from("data/clean.parquet"));
}

#[test]
fn template_substitution_in_structured_out() {
    let vars = serde_yaml::from_str("outdir: models").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    outs:
      - path: ${outdir}/model.pkl
        kind: file
        cache: true
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert_eq!(stage.outs[0].path, PathBuf::from("models/model.pkl"));
}

#[test]
fn vars_field_accepted_in_yaml() {
    let yaml = r#"
vars:
  - codedir: src
  - datadir: data
stages:
  clean:
    cmd: "python clean.py"
"#;
    let wf = parse(yaml).expect("parse with vars field");
    assert_eq!(wf.stages.len(), 1);
}

#[test]
fn foreach_list_expands_into_multiple_stages() {
    let yaml = r#"
stages:
  preprocess:
    foreach: [raw_a, raw_b, raw_c]
    do:
      cmd: "python clean.py ${item}"
      deps:
        - "${item}.csv"
      outs:
        - "${item}_clean.csv"
"#;
    let wf = parse(yaml).expect("parse foreach list");
    assert_eq!(wf.stages.len(), 3);
    assert!(
        wf.stages
            .contains_key(&StageName::parse("preprocess@raw_a").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("preprocess@raw_b").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("preprocess@raw_c").unwrap())
    );

    let stage_a = wf
        .stages
        .get(&StageName::parse("preprocess@raw_a").unwrap())
        .unwrap();
    assert!(matches!(stage_a.cmd, Cmd::Shell(ref s) if s == "python clean.py raw_a"));
    assert!(matches!(stage_a.deps[0], Dep::Path(ref p) if p == &PathBuf::from("raw_a.csv")));
    assert_eq!(stage_a.outs[0].path, PathBuf::from("raw_a_clean.csv"));
}

#[test]
fn foreach_command_template_unpacks_dictionary_params() {
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let params = serde_yaml::from_str("args:\n  lr: 0.01\n  model: resnet\n").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    foreach: [a]
    do:
      cmd: "python train.py ${args} --fold ${item}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse foreach dictionary command");
    let stage = wf
        .stages
        .get(&StageName::parse("train@a").unwrap())
        .expect("expanded train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python train.py --lr 0.01 --model 'resnet' --fold a"
    ));
}

#[test]
fn foreach_dict_expands_with_key_suffix() {
    let yaml = r#"
stages:
  build:
    foreach:
      uk:
        region: eu-west-1
        bucket: data-uk
      us:
        region: us-east-1
        bucket: data-us
    do:
      cmd: "python sync.py --region ${item.region} --bucket ${item.bucket}"
"#;
    let wf = parse(yaml).expect("parse foreach dict");
    assert_eq!(wf.stages.len(), 2);
    assert!(
        wf.stages
            .contains_key(&StageName::parse("build@uk").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("build@us").unwrap())
    );

    let stage_uk = wf
        .stages
        .get(&StageName::parse("build@uk").unwrap())
        .unwrap();
    assert!(matches!(
        stage_uk.cmd,
        Cmd::Shell(ref s) if s.contains("eu-west-1") && s.contains("data-uk")
    ));
}

#[test]
fn foreach_coexists_with_regular_stages() {
    let yaml = r#"
stages:
  setup:
    cmd: "echo setup"
  preprocess:
    foreach: [a, b]
    do:
      cmd: "python clean.py ${item}"
  finalize:
    cmd: "echo done"
"#;
    let wf = parse(yaml).expect("parse mixed stages");
    // 1 regular (setup) + 2 expanded (preprocess@a, preprocess@b) + 1 regular (finalize)
    assert_eq!(wf.stages.len(), 4);
    assert!(wf.stages.contains_key(&StageName::parse("setup").unwrap()));
    assert!(
        wf.stages
            .contains_key(&StageName::parse("preprocess@a").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("preprocess@b").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("finalize").unwrap())
    );
}

#[test]
fn foreach_with_global_context_resolves_vars() {
    let vars = serde_yaml::from_str("codedir: src").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  clean:
    foreach: [a, b]
    do:
      cmd: "python ${codedir}/clean.py ${item}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage_a = wf
        .stages
        .get(&StageName::parse("clean@a").unwrap())
        .unwrap();
    assert!(matches!(
        stage_a.cmd,
        Cmd::Shell(ref s) if s == "python src/clean.py a"
    ));
}

#[test]
fn foreach_with_param_referenced_list() {
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let params = serde_yaml::from_str("datasets: \"[x, y, z]\"").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  process:
    foreach: "${datasets}"
    do:
      cmd: "python process.py ${item}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    assert_eq!(wf.stages.len(), 3);
    assert!(
        wf.stages
            .contains_key(&StageName::parse("process@x").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("process@y").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("process@z").unwrap())
    );
}

#[test]
fn foreach_with_param_referenced_mapping_value() {
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let params = serde_yaml::from_str(
        "myobject:\n  us:\n    prop1: alpha\n    prop2: model-us.pkl\n  eu:\n    prop1: beta\n    prop2: model-eu.pkl\n",
    )
    .unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  mystages:
    foreach: ${myobject}
    do:
      cmd: "./script.py ${key} ${item.prop1}"
      outs:
        - ${item.prop2}
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse foreach from param mapping");
    assert_eq!(wf.stages.len(), 2);

    let us = wf
        .stages
        .get(&StageName::parse("mystages@us").unwrap())
        .expect("mystages@us");
    assert!(matches!(us.cmd, Cmd::Shell(ref s) if s == "./script.py us alpha"));
    assert_eq!(us.outs[0].path, PathBuf::from("model-us.pkl"));

    let eu = wf
        .stages
        .get(&StageName::parse("mystages@eu").unwrap())
        .expect("mystages@eu");
    assert!(matches!(eu.cmd, Cmd::Shell(ref s) if s == "./script.py eu beta"));
    assert_eq!(eu.outs[0].path, PathBuf::from("model-eu.pkl"));
}

#[test]
fn foreach_empty_list_returns_error() {
    let yaml = r#"
stages:
  process:
    foreach: []
    do:
      cmd: "echo ${item}"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::ForeachEmpty { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn foreach_name_collision_with_regular_stage_returns_error() {
    // A foreach expansion that produces a name colliding with
    // another stage should fail.
    let yaml = r#"
stages:
  build@uk:
    cmd: "echo existing"
  build:
    foreach:
      uk:
        region: eu-west-1
    do:
      cmd: "echo ${item.region}"
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::YamlInvalid { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn foreach_list_of_dicts_uses_index_suffix() {
    let yaml = r#"
stages:
  train:
    foreach:
      - name: alpha
        lr: "0.01"
      - name: beta
        lr: "0.001"
    do:
      cmd: "python train.py --name ${item.name} --lr ${item.lr}"
"#;
    let wf = parse(yaml).expect("parse foreach list of dicts");
    assert_eq!(wf.stages.len(), 2);
    assert!(
        wf.stages
            .contains_key(&StageName::parse("train@0").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("train@1").unwrap())
    );

    let stage0 = wf
        .stages
        .get(&StageName::parse("train@0").unwrap())
        .unwrap();
    assert!(matches!(
        stage0.cmd,
        Cmd::Shell(ref s) if s == "python train.py --name alpha --lr 0.01"
    ));
}

#[test]
fn undefined_var_in_deps_reports_stage_and_field() {
    let ctx = TemplateContext::empty();
    let yaml = r#"
stages:
  preprocess:
    cmd: "python clean.py"
    deps:
      - ${missing_var}/input.csv
"#;
    let err = parse_with_context(yaml, &ctx).unwrap_err();
    match err {
        WorkflowError::TemplateUndefined { key, field, stage } => {
            assert_eq!(key, "missing_var");
            assert_eq!(field, "deps");
            assert_eq!(stage, "preprocess");
        }
        other => panic!("expected WorkflowTemplateUndefined, got: {other}"),
    }
}

#[test]
fn undefined_var_in_outs_reports_stage_and_field() {
    let ctx = TemplateContext::empty();
    let yaml = r#"
stages:
  export:
    cmd: "python export.py"
    outs:
      - ${outdir}/result.bin
"#;
    let err = parse_with_context(yaml, &ctx).unwrap_err();
    match err {
        WorkflowError::TemplateUndefined { key, field, stage } => {
            assert_eq!(key, "outdir");
            assert_eq!(field, "outs");
            assert_eq!(stage, "export");
        }
        other => panic!("expected WorkflowTemplateUndefined, got: {other}"),
    }
}

#[test]
fn nested_dotted_path_resolves_through_pipeline() {
    let params = serde_yaml::from_str("model:\n  lr: 0.001\n  arch: resnet").unwrap();
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd: "python train.py --lr ${model.lr} --arch ${model.arch}"
    deps:
      - src/train.py
    outs:
      - models/model.pkl
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python train.py --lr 0.001 --arch resnet"
    ));
}

#[test]
fn array_index_access_resolves_through_pipeline() {
    let params = serde_yaml::from_str("widths:\n  - 64\n  - 128\n  - 256").unwrap();
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  resize:
    cmd: "python resize.py --width ${widths[0]} --max ${widths[2]}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("resize").unwrap())
        .expect("resize stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python resize.py --width 64 --max 256"
    ));
}

#[test]
fn vars_block_values_available_for_substitution() {
    // Use parse_with_context with a context built from vars,
    // simulating what parse_with_base_dir does.
    let vars = serde_yaml::from_str("codedir: src/ml\ndatadir: data/raw").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
vars:
  - codedir: src/ml
  - datadir: data/raw
stages:
  train:
    cmd: "python ${codedir}/train.py"
    deps:
      - ${datadir}/features.csv
    outs:
      - ${datadir}/output.parquet
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python src/ml/train.py"
    ));
    assert!(matches!(
        stage.deps[0],
        Dep::Path(ref p) if p == &PathBuf::from("data/raw/features.csv")
    ));
    assert_eq!(stage.outs[0].path, PathBuf::from("data/raw/output.parquet"));
}

#[test]
fn params_override_vars_on_key_conflict() {
    let vars = serde_yaml::from_str("lr: 0.1\ncodedir: src").unwrap();
    let params = serde_yaml::from_str("lr: 0.001").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    cmd: "python train.py --lr ${lr} --dir ${codedir}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train stage");
    // lr should come from params (0.001), not vars (0.1)
    // codedir should come from vars since params doesn't have it
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python train.py --lr 0.001 --dir src"
    ));
}

#[test]
fn escaped_expression_passes_through_as_literal() {
    let vars = serde_yaml::from_str("name: world").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    // Use a raw string with single-quoted YAML value to avoid YAML
    // interpreting `\$` as an escape. In single-quoted YAML strings,
    // backslashes are literal.
    let yaml = "stages:\n  echo:\n    cmd: 'echo \\${HOME} and ${name}'\n";
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("echo").unwrap())
        .expect("echo stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "echo ${HOME} and world"
    ));
}

#[test]
fn multiple_expressions_in_single_field() {
    let vars = serde_yaml::from_str("src: code\ndata: datasets\nversion: v2").unwrap();
    let params = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  process:
    cmd: "python ${src}/process.py --input ${data}/raw --version ${version}"
    deps:
      - ${src}/process.py
      - ${data}/raw
    outs:
      - ${data}/processed-${version}
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("process").unwrap())
        .expect("process stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python code/process.py --input datasets/raw --version v2"
    ));
    assert!(matches!(
        stage.deps[0],
        Dep::Path(ref p) if p == &PathBuf::from("code/process.py")
    ));
    assert!(matches!(
        stage.deps[1],
        Dep::Path(ref p) if p == &PathBuf::from("datasets/raw")
    ));
    assert_eq!(stage.outs[0].path, PathBuf::from("datasets/processed-v2"));
}

#[test]
fn template_resolution_in_all_string_fields() {
    let vars = serde_yaml::from_str("base: project\nscript: run").unwrap();
    let params = serde_yaml::from_str("timeout_val: 30").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  full:
    cmd: "python ${base}/${script}.py"
    deps:
      - ${base}/input.csv
    outs:
      - ${base}/output.bin
    timeout: "${timeout_val}s"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("full").unwrap())
        .expect("full stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python project/run.py"
    ));
    assert!(matches!(
        stage.deps[0],
        Dep::Path(ref p) if p == &PathBuf::from("project/input.csv")
    ));
    assert_eq!(stage.outs[0].path, PathBuf::from("project/output.bin"));
    assert_eq!(stage.timeout, Some(Duration::from_secs(30)));
}

#[test]
fn parses_wdir_field() {
    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    wdir: training/
    deps:
      - data.csv
    outs:
      - model.pkl
"#;
    let wf = parse(yaml).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train");
    assert_eq!(stage.wdir, Some(PathBuf::from("training/")));
}

#[test]
fn wdir_none_when_absent() {
    let yaml = r#"
stages:
  clean:
    cmd: "python clean.py"
"#;
    let wf = parse(yaml).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("clean").unwrap())
        .expect("clean");
    assert_eq!(stage.wdir, None);
}

#[test]
fn wdir_rejects_absolute_path() {
    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    wdir: /absolute/path
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::WdirInvalid { reason, .. } if reason.contains("relative")),
        "wrong error: {err}"
    );
}

#[test]
fn wdir_rejects_parent_traversal() {
    let yaml = r#"
stages:
  train:
    cmd: "python train.py"
    wdir: sub/../escape
"#;
    let err = parse(yaml).unwrap_err();
    assert!(
        matches!(err, WorkflowError::WdirInvalid { reason, .. } if reason.contains("..")),
        "wrong error: {err}"
    );
}

#[test]
fn wdir_supports_template_substitution() {
    let yaml = r#"
vars:
  - project_dir: training
stages:
  train:
    cmd: "python train.py"
    wdir: "${project_dir}"
"#;
    let wf = parse_with_base_dir(yaml, Path::new(".")).expect("parse");
    let stage = wf
        .stages
        .get(&StageName::parse("train").unwrap())
        .expect("train");
    assert_eq!(stage.wdir, Some(PathBuf::from("training")));
}

#[test]
fn matrix_2x3_produces_six_expanded_stages() {
    let yaml = r#"
stages:
  train:
    matrix:
      model: [resnet, vgg]
      dataset: [imagenet, cifar10, coco]
    cmd: "python train.py --model ${item.model} --data ${item.dataset}"
    deps:
      - "data/${item.dataset}/"
    outs:
      - "models/${item.model}-${item.dataset}.pkl"
"#;
    let wf = parse(yaml).expect("parse matrix 2x3");
    assert_eq!(wf.stages.len(), 6);

    // Verify all expected stage names are present with @val1-val2 pattern.
    let expected_names = [
        "train@resnet-imagenet",
        "train@resnet-cifar10",
        "train@resnet-coco",
        "train@vgg-imagenet",
        "train@vgg-cifar10",
        "train@vgg-coco",
    ];
    for name in &expected_names {
        assert!(
            wf.stages.contains_key(&StageName::parse(name).unwrap()),
            "missing expanded stage: {name}"
        );
    }
}

#[test]
fn matrix_command_template_unpacks_dictionary_params() {
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let params = serde_yaml::from_str("args:\n  lr: 0.01\n  model: resnet\n").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  train:
    matrix:
      dataset: [cifar10]
    cmd: "python train.py ${args} --data ${item.dataset}"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse matrix dictionary command");
    let stage = wf
        .stages
        .get(&StageName::parse("train@cifar10").unwrap())
        .expect("expanded train stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python train.py --lr 0.01 --model 'resnet' --data cifar10"
    ));
}

#[test]
fn matrix_substitution_in_cmd_deps_outs() {
    let yaml = r#"
stages:
  train:
    matrix:
      model: [resnet, vgg]
      dataset: [imagenet, cifar10, coco]
    cmd: "python train.py --model ${item.model} --data ${item.dataset}"
    deps:
      - "data/${item.dataset}/"
      - "src/train.py"
    outs:
      - "models/${item.model}-${item.dataset}.pkl"
"#;
    let wf = parse(yaml).expect("parse matrix");

    // Check cmd substitution.
    let stage = wf
        .stages
        .get(&StageName::parse("train@resnet-imagenet").unwrap())
        .expect("train@resnet-imagenet");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python train.py --model resnet --data imagenet"
    ));

    // Check deps substitution.
    assert!(matches!(
        stage.deps[0],
        Dep::Path(ref p) if p == &PathBuf::from("data/imagenet/")
    ));
    // Static dep preserved.
    assert!(matches!(
        stage.deps[1],
        Dep::Path(ref p) if p == &PathBuf::from("src/train.py")
    ));

    // Check outs substitution.
    assert_eq!(
        stage.outs[0].path,
        PathBuf::from("models/resnet-imagenet.pkl")
    );

    // Verify a different combination.
    let stage_vgg_coco = wf
        .stages
        .get(&StageName::parse("train@vgg-coco").unwrap())
        .expect("train@vgg-coco");
    assert!(matches!(
        stage_vgg_coco.cmd,
        Cmd::Shell(ref s) if s == "python train.py --model vgg --data coco"
    ));
    assert!(matches!(
        stage_vgg_coco.deps[0],
        Dep::Path(ref p) if p == &PathBuf::from("data/coco/")
    ));
    assert_eq!(
        stage_vgg_coco.outs[0].path,
        PathBuf::from("models/vgg-coco.pkl")
    );
}

#[test]
fn matrix_complex_values_use_index_names_and_nested_item_paths() {
    let yaml = r#"
stages:
  train:
    matrix:
      labels:
        - [label1, label2, label3]
      config:
        - n_estimators: 150
          max_depth: 20
    cmd: "python train.py --trees ${item.config.n_estimators} --label ${item.labels[1]}"
    outs:
      - "${key}.pkl"
"#;
    let wf = parse(yaml).expect("parse matrix with complex values");
    let stage = wf
        .stages
        .get(&StageName::parse("train@labels0-config0").unwrap())
        .expect("expanded stage");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python train.py --trees 150 --label label2"
    ));
    assert_eq!(stage.outs[0].path, PathBuf::from("labels0-config0.pkl"));
}

#[test]
fn matrix_with_param_sourced_values() {
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let params = serde_yaml::from_str("base_dir: experiments\nscript: train.py").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  sweep:
    matrix:
      lr: ["0.001", "0.01"]
      arch: [resnet, vgg, efficientnet]
    cmd: "python ${base_dir}/${script} --lr ${item.lr} --arch ${item.arch}"
    deps:
      - "${base_dir}/${script}"
    outs:
      - "${base_dir}/output/${item.arch}-${item.lr}.pkl"
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse matrix with params");
    assert_eq!(wf.stages.len(), 6);

    // Verify param substitution combined with matrix item substitution.
    let stage = wf
        .stages
        .get(&StageName::parse("sweep@0_001-resnet").unwrap())
        .expect("sweep@0_001-resnet");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "python experiments/train.py --lr 0.001 --arch resnet"
    ));
    assert!(matches!(
        stage.deps[0],
        Dep::Path(ref p) if p == &PathBuf::from("experiments/train.py")
    ));
    assert_eq!(
        stage.outs[0].path,
        PathBuf::from("experiments/output/resnet-0.001.pkl")
    );

    // Verify another combination to confirm Cartesian product.
    let stage2 = wf
        .stages
        .get(&StageName::parse("sweep@0_01-efficientnet").unwrap())
        .expect("sweep@0_01-efficientnet");
    assert!(matches!(
        stage2.cmd,
        Cmd::Shell(ref s) if s == "python experiments/train.py --lr 0.01 --arch efficientnet"
    ));
    assert_eq!(
        stage2.outs[0].path,
        PathBuf::from("experiments/output/efficientnet-0.01.pkl")
    );
}

#[test]
fn matrix_values_can_reference_param_sequences() {
    let vars = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let params =
        serde_yaml::from_str("datasets: [dataset1, dataset2]\nprocessors: [cpu, gpu]\n").unwrap();
    let ctx = TemplateContext::new(vars, params, false);

    let yaml = r#"
stages:
  preprocess:
    matrix:
      dataset: ${datasets}
      processor: ${processors}
    cmd: "./preprocess.py ${item.dataset} ${item.processor}"
    deps:
      - ${item.dataset}
    outs:
      - ${key}.json
"#;
    let wf = parse_with_context(yaml, &ctx).expect("parse matrix from param sequences");
    assert_eq!(wf.stages.len(), 4);

    let stage = wf
        .stages
        .get(&StageName::parse("preprocess@dataset1-cpu").unwrap())
        .expect("preprocess@dataset1-cpu");
    assert!(matches!(
        stage.cmd,
        Cmd::Shell(ref s) if s == "./preprocess.py dataset1 cpu"
    ));
    assert!(matches!(stage.deps[0], Dep::Path(ref p) if p == &PathBuf::from("dataset1")));
    assert_eq!(stage.outs[0].path, PathBuf::from("dataset1-cpu.json"));
}

#[test]
fn matrix_coexists_with_regular_and_foreach_stages() {
    let yaml = r#"
stages:
  setup:
    cmd: "echo setup"
  preprocess:
    foreach: [a, b]
    do:
      cmd: "python clean.py ${item}"
  train:
    matrix:
      model: [resnet, vgg]
      dataset: [imagenet, cifar10]
    cmd: "python train.py --model ${item.model} --data ${item.dataset}"
  finalize:
    cmd: "echo done"
"#;
    let wf = parse(yaml).expect("parse mixed stages with matrix");
    // 1 (setup) + 2 (foreach) + 4 (matrix 2×2) + 1 (finalize) = 8
    assert_eq!(wf.stages.len(), 8);
    assert!(wf.stages.contains_key(&StageName::parse("setup").unwrap()));
    assert!(
        wf.stages
            .contains_key(&StageName::parse("preprocess@a").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("preprocess@b").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("train@resnet-imagenet").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("train@resnet-cifar10").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("train@vgg-imagenet").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("train@vgg-cifar10").unwrap())
    );
    assert!(
        wf.stages
            .contains_key(&StageName::parse("finalize").unwrap())
    );
}
