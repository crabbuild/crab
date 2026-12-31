use super::*;
use clap::Parser;
use std::process::Command;

fn git_available() -> bool {
    Command::new("git")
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
    let status = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn plot_args(format: PlotFormat, output: Option<PathBuf>) -> PlotArgs {
    PlotArgs {
        targets: Vec::new(),
        output,
        baseline: None,
        target: None,
        format,
        show_vega: false,
        x: None,
        y: Vec::new(),
        no_header: false,
        title: None,
        x_label: None,
        y_label: None,
        template: None,
        html_template: None,
        open: false,
        json: false,
    }
}

fn plot_diff_args(format: PlotFormat, output: Option<PathBuf>) -> PlotDiffArgs {
    PlotDiffArgs {
        targets: Vec::new(),
        revisions: Vec::new(),
        output,
        baseline: None,
        target: None,
        format,
        show_vega: false,
        x: None,
        y: Vec::new(),
        no_header: false,
        title: None,
        x_label: None,
        y_label: None,
        template: None,
        html_template: None,
        open: false,
        json: false,
    }
}

#[test]
fn plot_args_show_vega_selects_vega_format() {
    let mut args = plot_args(PlotFormat::Table, None);
    args.show_vega = true;
    assert_eq!(args.effective_format().unwrap(), PlotFormat::Vega);

    args.html_template = Some(PathBuf::from(".dvc/plots/page.html"));
    let err = args
        .effective_format()
        .expect_err("show-vega conflicts with HTML template");
    assert!(matches!(err, CrabError::Configuration { key, .. } if key == "plots --show-vega"));
    args.html_template = None;

    args.format = PlotFormat::Html;
    let err = args
        .effective_format()
        .expect_err("show-vega conflicts with explicit format");
    assert!(matches!(err, CrabError::Configuration { key, .. } if key == "plots --show-vega"));
}

#[test]
fn plot_args_html_options_select_html_format() {
    let mut args = plot_args(PlotFormat::Table, None);
    args.open = true;
    assert_eq!(args.effective_format().unwrap(), PlotFormat::Html);

    args.open = false;
    args.html_template = Some(PathBuf::from(".dvc/plots/page.html"));
    assert_eq!(args.effective_format().unwrap(), PlotFormat::Html);
}

#[test]
fn plot_args_parse_dvc_option_aliases() {
    let args = PlotArgs::try_parse_from([
        "plot",
        "-t",
        "smooth",
        "-x",
        "epoch",
        "-y",
        "loss",
        "--no-header",
        "--x-label",
        "Epoch",
        "--y-label",
        "Loss",
        "--show-vega",
        "--out",
        "plot.json",
        "metrics/loss.csv",
    ])
    .unwrap();

    assert_eq!(args.template.as_deref(), Some("smooth"));
    assert_eq!(args.x.as_deref(), Some("epoch"));
    assert_eq!(args.y, vec!["loss"]);
    assert!(args.no_header);
    assert_eq!(args.x_label.as_deref(), Some("Epoch"));
    assert_eq!(args.y_label.as_deref(), Some("Loss"));
    assert!(args.show_vega);
    assert_eq!(args.output, Some(PathBuf::from("plot.json")));
    assert_eq!(args.targets, vec![PathBuf::from("metrics/loss.csv")]);
}

#[test]
fn plot_args_parse_dvc_html_template_option() {
    let args = PlotArgs::try_parse_from([
        "plot",
        "--html-template",
        ".dvc/plots/mypage.html",
        "--out",
        "plot.html",
        "metrics/loss.csv",
    ])
    .unwrap();

    assert_eq!(
        args.html_template,
        Some(PathBuf::from(".dvc/plots/mypage.html"))
    );
    assert_eq!(args.output, Some(PathBuf::from("plot.html")));
    assert_eq!(args.targets, vec![PathBuf::from("metrics/loss.csv")]);
}

#[test]
fn metrics_show_args_parse_dvc_targets_history_and_markdown() {
    let args = ShowArgs::try_parse_from([
        "show",
        "-a",
        "-T",
        "-A",
        "-R",
        "--md",
        "metrics",
        "eval.json",
    ])
    .unwrap();

    assert_eq!(
        args.targets,
        vec![PathBuf::from("metrics"), PathBuf::from("eval.json")]
    );
    assert!(args.all_branches);
    assert!(args.all_tags);
    assert!(args.all_commits);
    assert!(args.recursive);
    assert_eq!(args.effective_format().unwrap(), Format::Md);
}

#[test]
fn metrics_show_table_keeps_same_metric_names_scoped_by_path() {
    let mut values = MetricMap::new();
    values.insert(
        MetricKey {
            path: PathBuf::from("metrics/train.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.91),
    );
    values.insert(
        MetricKey {
            path: PathBuf::from("metrics/eval.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.83),
    );
    let snapshot = MetricSnapshot {
        revision: WORKSPACE_REF.to_owned(),
        values,
    };

    let table = render_metric_show_table(&[snapshot], false);
    assert!(table.contains("path"));
    assert!(table.contains("accuracy"));
    assert!(table.contains("metrics/train.json"));
    assert!(table.contains("metrics/eval.json"));
    assert!(table.contains("0.91"));
    assert!(table.contains("0.83"));
}

#[test]
fn metrics_show_history_refs_include_workspace_branches_tags_and_commits() {
    if !git_available() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::write(repo.join("metrics.json"), br#"{"accuracy": 0.80}"#).unwrap();
    git(repo, &["add", "metrics.json"]);
    git(repo, &["commit", "-m", "main metrics"]);
    git(repo, &["tag", "v1"]);
    git(repo, &["checkout", "-b", "candidate"]);
    std::fs::write(repo.join("metrics.json"), br#"{"accuracy": 0.85}"#).unwrap();
    git(repo, &["commit", "-am", "candidate metrics"]);

    let args = ShowArgs {
        targets: Vec::new(),
        git_ref: WORKSPACE_REF.to_owned(),
        paths: Vec::new(),
        format: Format::Table,
        md: false,
        all_branches: true,
        all_tags: true,
        all_commits: true,
        recursive: false,
        json: false,
        higher_is_better: true,
    };
    let refs = show_revisions(repo, &args).unwrap();

    assert_eq!(refs.first().map(String::as_str), Some(WORKSPACE_REF));
    assert!(refs.iter().any(|ref_name| ref_name == "main"));
    assert!(refs.iter().any(|ref_name| ref_name == "candidate"));
    assert!(refs.iter().any(|ref_name| ref_name == "v1"));
    assert!(refs.iter().any(|ref_name| ref_name.len() == 40));
}

#[test]
fn metrics_diff_args_parse_dvc_targets_and_revisions() {
    let args = DiffArgs::try_parse_from([
        "diff",
        "-R",
        "--targets",
        "metrics/train.json",
        "metrics/eval.json",
        "--",
        "main",
        "candidate",
    ])
    .unwrap();

    assert_eq!(
        args.paths,
        vec![
            PathBuf::from("metrics/train.json"),
            PathBuf::from("metrics/eval.json"),
        ]
    );
    assert!(args.recursive);
    assert_eq!(args.revisions, vec!["main", "candidate"]);
    assert_eq!(
        args.comparison_refs().unwrap(),
        ("main".to_owned(), "candidate".to_owned())
    );
}

#[test]
fn metrics_diff_args_default_to_head_vs_workspace() {
    let args = DiffArgs::try_parse_from(["diff"]).unwrap();
    assert_eq!(
        args.comparison_refs().unwrap(),
        ("HEAD".to_owned(), WORKSPACE_REF.to_owned())
    );

    let args = DiffArgs::try_parse_from(["diff", "main"]).unwrap();
    assert_eq!(
        args.comparison_refs().unwrap(),
        ("main".to_owned(), WORKSPACE_REF.to_owned())
    );
}

#[test]
fn metrics_default_paths_use_declared_workflow_metrics() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::write(
        repo.join("crab.yaml"),
        "metrics:\n  - metrics/top.json\nstages:\n  train:\n    cmd: \"true\"\n    wdir: models\n    metrics:\n      - scores.json\n  eval:\n    cmd: \"true\"\n    metrics:\n      - metrics/top.json\n      - metrics/eval.json\n",
    )
    .unwrap();

    assert_eq!(
        default_paths(repo, &[]).unwrap(),
        vec![
            PathBuf::from("metrics/top.json"),
            PathBuf::from("metrics/eval.json"),
            PathBuf::from("models/scores.json"),
        ]
    );
}

#[test]
fn metrics_recursive_paths_expand_directory_targets() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::create_dir_all(repo.join("metrics/nested")).unwrap();
    std::fs::write(repo.join("metrics/train.json"), br#"{"accuracy": 0.8}"#).unwrap();
    std::fs::write(repo.join("metrics/nested/eval.yaml"), b"accuracy: 0.7\n").unwrap();
    std::fs::write(repo.join("metrics/notes.txt"), b"ignore me\n").unwrap();
    git(repo, &["add", "metrics"]);
    git(repo, &["commit", "-m", "metrics"]);

    let paths = metric_paths_for_diff(
        repo,
        "HEAD",
        WORKSPACE_REF,
        &[PathBuf::from("metrics")],
        true,
    )
    .unwrap();

    assert_eq!(
        paths,
        vec![
            PathBuf::from("metrics/nested/eval.yaml"),
            PathBuf::from("metrics/train.json"),
        ]
    );
}

#[test]
fn metrics_recursive_paths_include_files_removed_from_workspace() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(repo.join("metrics/old.json"), br#"{"accuracy": 0.8}"#).unwrap();
    git(repo, &["add", "metrics/old.json"]);
    git(repo, &["commit", "-m", "base"]);
    std::fs::remove_file(repo.join("metrics/old.json")).unwrap();

    let paths = metric_paths_for_diff(
        repo,
        "HEAD",
        WORKSPACE_REF,
        &[PathBuf::from("metrics")],
        true,
    )
    .unwrap();

    assert_eq!(paths, vec![PathBuf::from("metrics/old.json")]);
}

#[test]
fn metrics_diff_keeps_same_metric_names_scoped_by_path() {
    let mut old = MetricMap::new();
    old.insert(
        MetricKey {
            path: PathBuf::from("metrics/train.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.80),
    );
    old.insert(
        MetricKey {
            path: PathBuf::from("metrics/eval.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.70),
    );

    let mut new = MetricMap::new();
    new.insert(
        MetricKey {
            path: PathBuf::from("metrics/train.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.85),
    );
    new.insert(
        MetricKey {
            path: PathBuf::from("metrics/eval.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.75),
    );

    let diff = diff_metric_maps(&old, &new);
    assert_eq!(diff.changed.len(), 2);
    assert!(diff.changed.contains_key(&MetricKey {
        path: PathBuf::from("metrics/train.json"),
        metric: "accuracy".to_owned(),
    }));
    assert!(diff.changed.contains_key(&MetricKey {
        path: PathBuf::from("metrics/eval.json"),
        metric: "accuracy".to_owned(),
    }));
}

#[test]
fn metrics_diff_table_hides_path_only_when_requested() {
    let mut old = MetricMap::new();
    old.insert(
        MetricKey {
            path: PathBuf::from("metrics/train.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.80),
    );
    let mut new = MetricMap::new();
    new.insert(
        MetricKey {
            path: PathBuf::from("metrics/train.json"),
            metric: "accuracy".to_owned(),
        },
        Scalar::Float(0.85555),
    );

    let diff = diff_metric_maps(&old, &new);
    let with_path = render_metric_table(
        &diff,
        "main",
        "workspace",
        MetricRenderOptions {
            no_path: false,
            precision: 3,
            include_unchanged: false,
        },
    );
    assert!(with_path.contains("metrics/train.json"));
    assert!(with_path.contains("0.856"));

    let without_path = render_metric_table(
        &diff,
        "main",
        "workspace",
        MetricRenderOptions {
            no_path: true,
            precision: 3,
            include_unchanged: false,
        },
    );
    assert!(!without_path.contains("metrics/train.json"));
    assert!(without_path.contains("accuracy"));
}

#[test]
fn plot_diff_args_parse_dvc_targets_and_revisions() {
    let args = PlotDiffArgs::try_parse_from([
        "diff",
        "--targets",
        "metrics/loss.csv",
        "metrics/acc.csv",
        "--",
        "main",
        "candidate",
        "experiment",
    ])
    .unwrap();

    assert_eq!(
        args.targets,
        vec![
            PathBuf::from("metrics/loss.csv"),
            PathBuf::from("metrics/acc.csv"),
        ]
    );
    assert_eq!(args.revisions, vec!["main", "candidate", "experiment"]);
    assert_eq!(
        args.comparison_revisions().unwrap(),
        vec!["main", "candidate", "experiment"]
    );
}

#[test]
fn plot_diff_args_accepts_multiple_revisions() {
    let args = PlotDiffArgs::try_parse_from(["diff", "a", "b", "c"]).unwrap();
    assert_eq!(args.comparison_revisions().unwrap(), vec!["a", "b", "c"]);
}

#[test]
fn run_plot_diff_defaults_to_head_vs_workspace() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n").unwrap();
    git(repo, &["add", "metrics/loss.csv"]);
    git(repo, &["commit", "-m", "baseline"]);

    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.5\n").unwrap();

    let output = repo.join("plot-diff-workspace.json");
    let mut args = plot_diff_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    run_plot_diff_in(&args, repo).unwrap();

    let spec = std::fs::read_to_string(output).unwrap();
    assert!(spec.contains("\"series\""));
    assert!(spec.contains("HEAD: loss"));
    assert!(spec.contains("workspace: loss"));
}

#[test]
fn run_plot_diff_overlays_multiple_revisions() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::create_dir_all(repo.join("metrics")).unwrap();

    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n").unwrap();
    git(repo, &["add", "metrics/loss.csv"]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["tag", "base"]);

    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.7\n").unwrap();
    git(repo, &["add", "metrics/loss.csv"]);
    git(repo, &["commit", "-m", "mid"]);
    git(repo, &["tag", "mid"]);

    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.5\n").unwrap();
    git(repo, &["add", "metrics/loss.csv"]);
    git(repo, &["commit", "-m", "final"]);
    git(repo, &["tag", "final"]);

    let output = repo.join("plot-diff-multi.json");
    let mut args = plot_diff_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    args.revisions = vec!["base".to_owned(), "mid".to_owned(), "final".to_owned()];
    run_plot_diff_in(&args, repo).unwrap();

    let spec = std::fs::read_to_string(output).unwrap();
    assert!(spec.contains("base: loss"));
    assert!(spec.contains("mid: loss"));
    assert!(spec.contains("final: loss"));
}

#[test]
fn run_plot_writes_vega_for_simple_plot_path() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(
        repo.join("crab.yaml"),
        "plots:\n  - metrics/loss.csv\nstages:\n  train:\n    cmd: \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("metrics/loss.csv"),
        "epoch,train_loss\n1,0.9\n2,0.5\n",
    )
    .unwrap();

    let output = repo.join("plot.json");
    let args = plot_args(PlotFormat::Vega, Some(output.clone()));
    run_plot_in(&args, repo).unwrap();

    let spec = std::fs::read_to_string(output).unwrap();
    assert!(spec.contains("\"$schema\""));
    assert!(spec.contains("train_loss"));
    assert!(spec.contains("metrics/loss.csv"));
}

#[test]
fn run_plot_uses_stage_level_plot_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("plots")).unwrap();
    std::fs::write(
        repo.join("crab.yaml"),
        "stages:\n  train:\n    cmd: \"true\"\n    plots:\n      - plots/loss.csv\n",
    )
    .unwrap();
    std::fs::write(repo.join("plots/loss.csv"), "step,loss\n1,0.9\n2,0.5\n").unwrap();

    let output = repo.join("plot.json");
    let args = plot_args(PlotFormat::Vega, Some(output.clone()));
    run_plot_in(&args, repo).unwrap();

    let spec = std::fs::read_to_string(output).unwrap();
    assert!(spec.contains("\"$schema\""));
    assert!(spec.contains("loss"));
    assert!(spec.contains("plots/loss.csv"));
}

#[test]
fn run_plot_writes_vega_overlay_between_refs() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(
        repo.join("crab.yaml"),
        "plots:\n  - metrics/loss.csv:\n      x: epoch\n      y: [loss]\n      title: Loss\nstages:\n  train:\n    cmd: \"true\"\n",
    )
    .unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n").unwrap();
    git(repo, &["add", "crab.yaml", "metrics/loss.csv"]);
    git(repo, &["commit", "-m", "baseline"]);

    git(repo, &["checkout", "-b", "candidate"]);
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.5\n").unwrap();
    git(repo, &["commit", "-am", "candidate"]);

    let output = repo.join("plot-diff.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output.clone()));
    args.baseline = Some("main".to_owned());
    args.target = Some("candidate".to_owned());
    run_plot_in(&args, repo).unwrap();

    let spec = std::fs::read_to_string(output).unwrap();
    assert!(spec.contains("\"series\""));
    assert!(spec.contains("main: loss"));
    assert!(spec.contains("candidate: loss"));
    assert!(spec.contains("0.9"));
    assert!(spec.contains("0.5"));
}

#[test]
fn plot_data_infers_y_from_tsv_and_yaml() {
    let tmp = tempfile::tempdir().unwrap();
    let tsv = tmp.path().join("loss.tsv");
    std::fs::write(&tsv, "epoch\tloss\n1\t0.9\n2\t0.5\n").unwrap();
    let yaml = tmp.path().join("loss.yaml");
    std::fs::write(&yaml, "- epoch: 1\n  loss: 0.9\n- epoch: 2\n  loss: 0.5\n").unwrap();
    let json = tmp.path().join("train.json");
    std::fs::write(
        &json,
        r#"{"train":[{"accuracy":0.96,"loss":0.10},{"accuracy":0.98,"loss":0.07}]}"#,
    )
    .unwrap();
    let config = PlotConfig {
        id: None,
        path: PathBuf::from("loss.tsv"),
        x: Some("epoch".to_owned()),
        x_path: None,
        y: Vec::new(),
        no_header: false,
        title: None,
        x_label: None,
        y_label: None,
        template: None,
    };

    let tsv_data = read_plot_data(&tsv, &config).unwrap();
    let yaml_data = read_plot_data(&yaml, &config).unwrap();
    let json_data = read_plot_data(
        &json,
        &PlotConfig {
            id: None,
            path: PathBuf::from("train.json"),
            x: None,
            x_path: None,
            y: Vec::new(),
            no_header: false,
            title: None,
            x_label: None,
            y_label: None,
            template: None,
        },
    )
    .unwrap();

    assert_eq!(tsv_data.y_fields, vec!["loss"]);
    assert_eq!(yaml_data.y_fields, vec!["loss"]);
    assert_eq!(json_data.y_fields, vec!["loss"]);
    assert_eq!(tsv_data.rows[1].y_values, vec!["0.5"]);
    assert_eq!(yaml_data.rows[1].y_values, vec!["0.5"]);
    assert_eq!(json_data.rows[1].x, "1");
    assert_eq!(json_data.rows[1].y_values, vec!["0.07"]);
}

#[test]
fn plot_data_accepts_headerless_delimited_columns() {
    let data = parse_plot_data_bytes(
        Path::new("metrics.csv"),
        b"1,0.2,0.8\n2,0.1,0.9\n",
        &PlotConfig {
            id: None,
            path: PathBuf::from("metrics.csv"),
            x: Some("0".to_owned()),
            x_path: None,
            y: vec!["2".to_owned()],
            no_header: true,
            title: None,
            x_label: Some("epoch".to_owned()),
            y_label: Some("accuracy".to_owned()),
            template: None,
        },
    )
    .unwrap();

    assert_eq!(data.y_fields, vec!["2"]);
    assert_eq!(data.rows.len(), 2);
    assert_eq!(data.rows[0].x, "1");
    assert_eq!(data.rows[0].y_values, vec!["0.8"]);
}

#[test]
fn run_plot_accepts_target_without_crab_yaml_and_cli_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n2,0.5\n").unwrap();

    let output = repo.join("plot.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    args.x = Some("epoch".to_owned());
    args.y = vec!["loss".to_owned()];
    args.title = Some("Loss target".to_owned());
    args.template = Some("scatter".to_owned());

    run_plot_in(&args, repo).unwrap();

    let spec = std::fs::read_to_string(output).unwrap();
    assert!(spec.contains("Loss target"));
    assert!(spec.contains("\"point\""));
    assert!(spec.contains("\"field\": \"epoch\""));
    assert!(spec.contains("\"loss\""));
}

#[test]
fn run_plot_writes_headerless_vega_with_axis_labels() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(
        repo.join("metrics/headerless.csv"),
        "1,0.2,0.8\n2,0.1,0.9\n",
    )
    .unwrap();

    let output = repo.join("plot.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("metrics/headerless.csv")];
    args.x = Some("0".to_owned());
    args.y = vec!["2".to_owned()];
    args.no_header = true;
    args.x_label = Some("epoch".to_owned());
    args.y_label = Some("accuracy".to_owned());

    run_plot_in(&args, repo).unwrap();

    let spec: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output).unwrap()).unwrap();
    assert_eq!(spec["encoding"]["x"]["field"].as_str(), Some("0"));
    assert_eq!(spec["encoding"]["x"]["title"].as_str(), Some("epoch"));
    assert_eq!(spec["encoding"]["y"]["field"].as_str(), Some("value"));
    assert_eq!(spec["encoding"]["y"]["title"].as_str(), Some("accuracy"));
    let values = spec["data"]["values"].as_array().unwrap();
    assert!(
        values.iter().any(|value| {
            value["0"].as_i64() == Some(1) && value["value"].as_f64() == Some(0.8)
        })
    );
    assert!(
        values.iter().any(|value| {
            value["0"].as_i64() == Some(2) && value["value"].as_f64() == Some(0.9)
        })
    );
}

#[test]
fn run_plot_accepts_declared_dvc_plot_id_target() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(
        repo.join("metrics/train.csv"),
        "epoch,train_loss,val_loss\n1,0.9,0.8\n2,0.5,0.4\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("metrics/test.csv"),
        "epoch,test_loss\n1,0.7\n2,0.3\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("crab.yaml"),
        r#"
plots:
  - train_val_test:
      x: epoch
      y:
        metrics/train.csv: [train_loss, val_loss]
        metrics/test.csv: test_loss
"#,
    )
    .unwrap();

    let output = repo.join("plot-id.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("train_val_test")];

    run_plot_in(&args, repo).unwrap();

    let spec: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output).unwrap()).unwrap();
    let plots = spec["plots"].as_array().unwrap();
    assert_eq!(plots.len(), 2);
    assert!(plots.iter().any(|plot| {
        plot["path"].as_str() == Some("metrics/train.csv")
            && plot["title"].as_str() == Some("train_val_test")
            && plot["spec"]["data"]["values"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value["metric"].as_str() == Some("val_loss"))
    }));
    assert!(plots.iter().any(|plot| {
        plot["path"].as_str() == Some("metrics/test.csv")
            && plot["title"].as_str() == Some("train_val_test")
            && plot["spec"]["data"]["values"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value["metric"].as_str() == Some("test_loss"))
    }));
}

#[test]
fn run_plot_uses_different_file_for_declared_x_source() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::write(repo.join("actual.csv"), "actual_class\ndog\ncat\nbird\n").unwrap();
    std::fs::write(repo.join("preds.csv"), "predicted_class\ndog\ndog\nbird\n").unwrap();
    std::fs::write(
        repo.join("crab.yaml"),
        r#"
plots:
  - confusion:
      x:
        actual.csv: actual_class
      y:
        preds.csv: predicted_class
"#,
    )
    .unwrap();

    let output = repo.join("confusion.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("confusion")];

    run_plot_in(&args, repo).unwrap();

    let spec: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output).unwrap()).unwrap();
    assert_eq!(
        spec["encoding"]["x"]["field"].as_str(),
        Some("actual_class")
    );
    assert!(
        spec["data"]["values"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["actual_class"].as_str() == Some("cat")
                && value["value"].as_str() == Some("dog"))
    );
}

#[test]
fn run_plot_applies_dvc_template_anchors_from_named_file() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::create_dir_all(repo.join(".dvc/plots")).unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n2,0.5\n").unwrap();
    std::fs::write(
        repo.join(".dvc/plots/custom.json"),
        r#"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "title": "<DVC_METRIC_TITLE>",
  "data": {"values": "<DVC_METRIC_DATA>"},
  "mark": "area",
  "encoding": {
    "x": {"field": "<DVC_METRIC_X>", "type": "quantitative"},
    "y": {"field": "<DVC_METRIC_Y>", "type": "quantitative"},
    "color": {"field": "<DVC_METRIC_COLOR>", "type": "nominal"}
  }
}"#,
    )
    .unwrap();

    let output = repo.join("plot.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    args.x = Some("epoch".to_owned());
    args.y = vec!["loss".to_owned()];
    args.title = Some("Templated loss".to_owned());
    args.template = Some("custom".to_owned());

    run_plot_in(&args, repo).unwrap();

    let spec: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output).unwrap()).unwrap();
    assert_eq!(spec["title"], "Templated loss");
    assert_eq!(spec["mark"], "area");
    assert_eq!(spec["encoding"]["x"]["field"], "epoch");
    assert_eq!(spec["encoding"]["y"]["field"], "loss");
    assert_eq!(spec["data"]["values"][0]["loss"], 0.9);
}

#[test]
fn plot_templates_list_builtins_and_local_templates() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join(".crab/plots")).unwrap();
    std::fs::create_dir_all(repo.join(".dvc/plots")).unwrap();
    std::fs::write(
        repo.join(".crab/plots/custom.json"),
        r#"{"$schema":"https://vega.github.io/schema/vega-lite/v5.json"}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join(".dvc/plots/dvc_custom.json"),
        r#"{"$schema":"https://vega.github.io/schema/vega-lite/v5.json"}"#,
    )
    .unwrap();

    let payload = list_plot_templates(repo).unwrap();

    assert!(payload.templates.iter().any(|template| {
        template.name == "linear" && template.source == PlotTemplateSource::Builtin
    }));
    assert!(payload.templates.iter().any(|template| {
        template.name == "custom" && template.source == PlotTemplateSource::Local
    }));
    assert!(payload.templates.iter().any(|template| {
        template.name == "dvc_custom" && template.source == PlotTemplateSource::Local
    }));
}

#[test]
fn plot_templates_dump_builtin_spec_with_dvc_anchors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();

    let payload = plot_template_spec(repo, "linear").unwrap();

    assert_eq!(payload.name, "linear");
    assert_eq!(payload.source, PlotTemplateSource::Builtin);
    assert_eq!(payload.spec["title"], "<DVC_METRIC_TITLE>");
    assert_eq!(payload.spec["data"]["values"], "<DVC_METRIC_DATA>");
    assert_eq!(payload.spec["encoding"]["x"]["field"], "<DVC_METRIC_X>");
}

#[test]
fn run_plot_applies_builtin_template_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n2,0.5\n").unwrap();

    let output = repo.join("smooth.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output.clone()));
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    args.x = Some("epoch".to_owned());
    args.y = vec!["loss".to_owned()];
    args.title = Some("Smoothed loss".to_owned());
    args.template = Some("smooth".to_owned());

    run_plot_in(&args, repo).unwrap();

    let spec: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output).unwrap()).unwrap();
    assert_eq!(spec["title"], "Smoothed loss");
    assert_eq!(spec["transform"][0]["loess"], "loss");
    assert_eq!(spec["transform"][0]["on"], "epoch");
    assert_eq!(spec["data"]["values"][0]["loss"], 0.9);
}

#[test]
fn run_plot_open_writes_default_html_and_uses_opener() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n2,0.5\n").unwrap();

    let mut args = plot_args(PlotFormat::Table, None);
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    args.open = true;

    let mut opened = None;
    run_plot_in_with_opener(&args, repo, |path| {
        opened = Some(path.to_path_buf());
        Ok(())
    })
    .unwrap();

    let output = repo.join("crab_plots").join("index.html");
    assert_eq!(opened, Some(output.clone()));
    let html = std::fs::read_to_string(output).unwrap();
    assert!(html.contains("vegaEmbed"));
    assert!(html.contains("metrics/loss.csv"));
}

#[test]
fn run_plot_uses_custom_html_template() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::create_dir_all(repo.join(".dvc/plots")).unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n2,0.5\n").unwrap();
    std::fs::write(
        repo.join(".dvc/plots/mypage.html"),
        r#"<!doctype html>
<html>
  <head>
    <script src="local-vega.js"></script>
    <script src="local-vega-lite.js"></script>
    <script src="local-vega-embed.js"></script>
  </head>
  <body>
    <div id="custom-shell">{plot_divs}</div>
  </body>
</html>"#,
    )
    .unwrap();

    let output = repo.join("plot.html");
    let mut args = plot_args(PlotFormat::Table, Some(output.clone()));
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    args.html_template = Some(PathBuf::from(".dvc/plots/mypage.html"));

    run_plot_in(&args, repo).unwrap();

    let html = std::fs::read_to_string(output).unwrap();
    assert!(html.contains(r#"<div id="custom-shell"><div id="plots"></div>"#));
    assert!(html.contains("local-vega-embed.js"));
    assert!(html.contains("metrics/loss.csv"));
    assert!(html.contains("vegaEmbed"));
    assert!(!html.contains("{plot_divs}"));
    assert!(!html.contains("cdn.jsdelivr.net/npm/vega@5"));
}

#[test]
fn run_plot_rejects_html_template_without_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("metrics")).unwrap();
    std::fs::create_dir_all(repo.join(".dvc/plots")).unwrap();
    std::fs::write(repo.join("metrics/loss.csv"), "epoch,loss\n1,0.9\n2,0.5\n").unwrap();
    std::fs::write(repo.join(".dvc/plots/missing.html"), "<html></html>").unwrap();

    let output = repo.join("plot.html");
    let mut args = plot_args(PlotFormat::Table, Some(output));
    args.targets = vec![PathBuf::from("metrics/loss.csv")];
    args.html_template = Some(PathBuf::from(".dvc/plots/missing.html"));

    let err = run_plot_in(&args, repo).unwrap_err();
    assert!(
        err.to_string().contains("{plot_divs}"),
        "unexpected error: {err}"
    );
}

#[test]
fn run_plot_embeds_image_target_in_html() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("plots")).unwrap();
    std::fs::write(repo.join("plots/example.svg"), tiny_svg("current")).unwrap();

    let output = repo.join("image.html");
    let mut args = plot_args(PlotFormat::Html, Some(output.clone()));
    args.targets = vec![PathBuf::from("plots/example.svg")];

    run_plot_in(&args, repo).unwrap();

    let html = std::fs::read_to_string(output).unwrap();
    assert!(html.contains(r#""kind": "image""#));
    assert!(html.contains("data:image/svg+xml;base64,"));
    assert!(html.contains("plots/example.svg"));
}

#[test]
fn run_plot_embeds_image_directory_in_html() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("plots/nested")).unwrap();
    std::fs::write(repo.join("plots/a.svg"), tiny_svg("a")).unwrap();
    std::fs::write(repo.join("plots/nested/b.svg"), tiny_svg("b")).unwrap();

    let output = repo.join("images.html");
    let mut args = plot_args(PlotFormat::Html, Some(output.clone()));
    args.targets = vec![PathBuf::from("plots")];

    run_plot_in(&args, repo).unwrap();

    let html = std::fs::read_to_string(output).unwrap();
    assert!(html.contains("plots/a.svg"));
    assert!(html.contains("plots/nested/b.svg"));
    assert!(html.contains("data:image/svg+xml;base64,"));
}

#[test]
fn run_plot_rejects_image_target_for_vega_output() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::create_dir_all(repo.join("plots")).unwrap();
    std::fs::write(repo.join("plots/example.svg"), tiny_svg("current")).unwrap();

    let output = repo.join("image.json");
    let mut args = plot_args(PlotFormat::Vega, Some(output));
    args.targets = vec![PathBuf::from("plots/example.svg")];

    let err = run_plot_in(&args, repo).unwrap_err();
    assert!(
        err.to_string().contains("image plot targets require"),
        "unexpected error: {err}"
    );
}

#[test]
fn run_plot_diff_embeds_image_refs_in_html() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::create_dir_all(repo.join("plots")).unwrap();
    std::fs::write(repo.join("plots/confusion.svg"), tiny_svg("main")).unwrap();
    git(repo, &["add", "plots/confusion.svg"]);
    git(repo, &["commit", "-m", "baseline image"]);

    git(repo, &["checkout", "-b", "candidate"]);
    std::fs::write(repo.join("plots/confusion.svg"), tiny_svg("candidate")).unwrap();
    git(repo, &["commit", "-am", "candidate image"]);

    let output = repo.join("image-diff.html");
    let mut args = plot_args(PlotFormat::Html, Some(output.clone()));
    args.targets = vec![PathBuf::from("plots/confusion.svg")];
    args.baseline = Some("main".to_owned());
    args.target = Some("candidate".to_owned());

    run_plot_in(&args, repo).unwrap();

    let html = std::fs::read_to_string(output).unwrap();
    assert!(html.contains(r#""label": "main""#));
    assert!(html.contains(r#""label": "candidate""#));
    assert!(html.contains("plots/confusion.svg"));
    assert!(html.contains("data:image/svg+xml;base64,"));
}

#[test]
fn run_diff_between_branches_metrics() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::write(
        repo.join("metrics.json"),
        br#"{"accuracy": 0.80, "loss": 0.50}"#,
    )
    .unwrap();
    git(repo, &["add", "metrics.json"]);
    git(repo, &["commit", "-m", "a"]);
    git(repo, &["checkout", "-b", "b"]);
    std::fs::write(
        repo.join("metrics.json"),
        br#"{"accuracy": 0.85, "loss": 0.40}"#,
    )
    .unwrap();
    git(repo, &["commit", "-am", "b"]);

    let args = DiffArgs {
        revisions: vec!["main".into(), "b".into()],
        paths: vec![],
        format: Format::Table,
        md: false,
        all: false,
        recursive: false,
        no_path: false,
        precision: 5,
        json: false,
        higher_is_better: true,
    };
    run_diff_in(&args, repo).unwrap();
}

fn tiny_svg(label: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><text x="1" y="12">{label}</text></svg>"#
    )
}
