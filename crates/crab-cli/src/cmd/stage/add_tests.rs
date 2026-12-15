use super::*;
use crate::workflow::stage::Dep;

fn minimal_add_args(name: &str, command: &[&str]) -> StageAddArgs {
    StageAddArgs {
        name: name.to_owned(),
        force: false,
        deps: Vec::new(),
        params: Vec::new(),
        outs: Vec::new(),
        outs_no_cache: Vec::new(),
        outs_persist: Vec::new(),
        outs_persist_no_cache: Vec::new(),
        checkpoints: Vec::new(),
        metrics: Vec::new(),
        metrics_no_cache: Vec::new(),
        plots: Vec::new(),
        plots_no_cache: Vec::new(),
        wdir: None,
        always_changed: false,
        desc: None,
        run: false,
        json: true,
        command: command.iter().map(|part| (*part).to_owned()).collect(),
    }
}

#[test]
fn stage_add_args_accept_dvc_flags_and_command_flags() {
    let args = StageAddArgs::try_parse_from([
        "add",
        "-n",
        "train",
        "-f",
        "-d",
        "src/train.py",
        "-p",
        "seed,model.lr",
        "-p",
        "params.json:threshold",
        "-p",
        "params.toml:",
        "-o",
        "model.pkl",
        "-O",
        "debug.log",
        "--outs-persist",
        "cache",
        "--outs-persist-no-cache",
        "scratch",
        "-c",
        "checkpoint.pkl",
        "-m",
        "scores.json",
        "-M",
        "metrics-local.json",
        "--plots",
        "plots/roc.csv",
        "--plots-no-cache",
        "plots/debug.csv",
        "-w",
        "training",
        "--always-changed",
        "--desc",
        "Train the model",
        "--run",
        "python",
        "train.py",
        "--epochs",
        "10",
    ])
    .unwrap();

    assert_eq!(args.name, "train");
    assert!(args.force);
    assert_eq!(args.deps, vec!["src/train.py".to_owned()]);
    assert_eq!(
        args.params,
        vec![
            "seed,model.lr".to_owned(),
            "params.json:threshold".to_owned(),
            "params.toml:".to_owned()
        ]
    );
    assert_eq!(args.outs, vec![PathBuf::from("model.pkl")]);
    assert_eq!(args.outs_no_cache, vec![PathBuf::from("debug.log")]);
    assert_eq!(args.outs_persist, vec![PathBuf::from("cache")]);
    assert_eq!(args.outs_persist_no_cache, vec![PathBuf::from("scratch")]);
    assert_eq!(args.checkpoints, vec![PathBuf::from("checkpoint.pkl")]);
    assert_eq!(args.metrics, vec![PathBuf::from("scores.json")]);
    assert_eq!(
        args.metrics_no_cache,
        vec![PathBuf::from("metrics-local.json")]
    );
    assert_eq!(args.plots, vec![PathBuf::from("plots/roc.csv")]);
    assert_eq!(args.plots_no_cache, vec![PathBuf::from("plots/debug.csv")]);
    assert_eq!(args.wdir, Some(PathBuf::from("training")));
    assert!(args.always_changed);
    assert_eq!(args.desc.as_deref(), Some("Train the model"));
    assert!(args.run);
    assert_eq!(
        args.command,
        vec![
            "python".to_owned(),
            "train.py".to_owned(),
            "--epochs".to_owned(),
            "10".to_owned()
        ]
    );
}

#[test]
fn stage_add_writes_checkpoint_outputs_explicitly() {
    let tmp = tempfile::tempdir().unwrap();
    let mut args = minimal_add_args("train", &["python", "train.py"]);
    args.checkpoints = vec![PathBuf::from("checkpoint.pkl")];

    run_stage_add(&args, tmp.path()).unwrap();
    let text = std::fs::read_to_string(tmp.path().join("crab.yaml")).unwrap();
    assert!(text.contains("checkpoint: true"));
    assert!(!text.contains("persist: true"));
}

#[test]
fn stage_add_writes_valid_workflow_stage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut args = minimal_add_args("train", &["python", "train.py", "--epochs", "10"]);
    args.deps = vec![
        "src/train.py".to_owned(),
        "https://example.com/data.csv".to_owned(),
    ];
    args.params = vec![
        "seed,model.lr".to_owned(),
        "params.json:threshold".to_owned(),
        "params.toml:".to_owned(),
    ];
    args.outs = vec![PathBuf::from("model.pkl")];
    args.outs_no_cache = vec![PathBuf::from("debug.log")];
    args.outs_persist = vec![PathBuf::from("cache")];
    args.metrics = vec![PathBuf::from("scores.json")];
    args.metrics_no_cache = vec![PathBuf::from("metrics-local.json")];
    args.plots = vec![PathBuf::from("plots/roc.csv")];
    args.wdir = Some(PathBuf::from("training"));
    args.always_changed = true;
    args.desc = Some("Train the model".to_owned());

    let payload = run_stage_add(&args, root).unwrap();

    assert!(payload.created_workflow_file);
    assert!(!payload.overwritten);
    let text = std::fs::read_to_string(root.join("crab.yaml")).unwrap();
    let workflow = yaml::parse_at(&root.join("crab.yaml"), &text).unwrap();
    Graph::build(&workflow.stages).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("train").unwrap())
        .unwrap();
    assert!(matches!(
        &stage.cmd,
        crate::workflow::stage::Cmd::Shell(cmd)
            if cmd == "python train.py --epochs 10"
    ));
    assert!(stage.deps.iter().any(|dep| matches!(
        dep,
        Dep::Url { url, .. } if url == "https://example.com/data.csv"
    )));
    assert_eq!(
        stage
            .params
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
        vec![
            "seed".to_owned(),
            "model.lr".to_owned(),
            "params.json:threshold".to_owned(),
            "params.toml:*".to_owned()
        ]
    );
    assert!(
        stage
            .outs
            .iter()
            .any(|out| out.path == PathBuf::from("model.pkl") && out.cache)
    );
    assert!(
        stage
            .outs
            .iter()
            .any(|out| out.path == PathBuf::from("debug.log") && !out.cache)
    );
    assert!(
        stage
            .outs
            .iter()
            .any(|out| out.path == PathBuf::from("cache") && out.persist)
    );
    assert!(
        stage
            .outs
            .iter()
            .any(|out| out.path == PathBuf::from("scores.json") && out.cache)
    );
    assert!(
        stage
            .outs
            .iter()
            .any(|out| out.path == PathBuf::from("metrics-local.json") && !out.cache)
    );
    assert!(
        stage
            .outs
            .iter()
            .any(|out| out.path == PathBuf::from("plots/roc.csv") && out.cache)
    );
    assert_eq!(
        stage.metrics,
        vec![
            PathBuf::from("scores.json"),
            PathBuf::from("metrics-local.json")
        ]
    );
    assert_eq!(stage.plots, vec![PathBuf::from("plots/roc.csv")]);
    assert_eq!(stage.wdir, Some(PathBuf::from("training")));
    assert!(stage.nondeterministic);
    assert_eq!(stage.desc.as_deref(), Some("Train the model"));
}

#[test]
fn stage_add_writes_uncached_external_local_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let external_tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let absolute_out = external_tmp.path().join("model.pkl");
    let file_url_out = external_tmp.path().join("metrics.json");
    let file_url = url::Url::from_file_path(&file_url_out).unwrap();
    let mut args = minimal_add_args("export", &["python", "export.py"]);
    args.outs_no_cache = vec![absolute_out.clone(), PathBuf::from(file_url.as_str())];

    run_stage_add(&args, root).unwrap();

    let text = std::fs::read_to_string(root.join("crab.yaml")).unwrap();
    let workflow = yaml::parse_at(&root.join("crab.yaml"), &text).unwrap();
    Graph::build(&workflow.stages).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("export").unwrap())
        .unwrap();

    assert!(
        stage
            .outs
            .iter()
            .any(|out| { out.path == absolute_out && !out.cache && !out.push && !out.persist })
    );
    assert!(
        stage
            .outs
            .iter()
            .any(|out| { out.path == file_url_out && !out.cache && !out.push && !out.persist })
    );
}

#[test]
fn stage_add_writes_uncached_external_url_output() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut args = minimal_add_args("upload", &["python", "upload.py"]);
    args.outs_no_cache = vec![PathBuf::from("s3://bucket/models/model.pkl")];

    run_stage_add(&args, root).unwrap();

    let text = std::fs::read_to_string(root.join("crab.yaml")).unwrap();
    let workflow = yaml::parse_at(&root.join("crab.yaml"), &text).unwrap();
    Graph::build(&workflow.stages).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("upload").unwrap())
        .unwrap();

    assert!(stage.outs.iter().any(|out| {
        out.path == PathBuf::from("s3://bucket/models/model.pkl")
            && out.is_external_url()
            && !out.cache
            && !out.push
    }));
}

#[test]
fn stage_add_rejects_existing_stage_without_force() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("crab.yaml"),
        "stages:\n  train:\n    cmd: python old.py\n",
    )
    .unwrap();

    let err = run_stage_add(&minimal_add_args("train", &["python", "new.py"]), root).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    let text = std::fs::read_to_string(root.join("crab.yaml")).unwrap();
    assert!(text.contains("python old.py"));
    assert!(!text.contains("python new.py"));
}

#[test]
fn stage_add_force_overwrites_existing_stage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("crab.yaml"),
        "stages:\n  train:\n    cmd: python old.py\n",
    )
    .unwrap();
    let mut args = minimal_add_args("train", &["python", "new.py"]);
    args.force = true;

    let payload = run_stage_add(&args, root).unwrap();

    assert!(payload.overwritten);
    let text = std::fs::read_to_string(root.join("crab.yaml")).unwrap();
    assert!(!text.contains("python old.py"));
    assert!(text.contains("python new.py"));
}

#[test]
fn stage_add_rejects_duplicate_output_graph_before_write() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("crab.yaml"),
        "stages:\n  extract:\n    cmd: python extract.py\n    outs: [shared.txt]\n",
    )
    .unwrap();
    let mut args = minimal_add_args("train", &["python", "train.py"]);
    args.outs = vec![PathBuf::from("shared.txt")];

    let err = run_stage_add(&args, root).unwrap_err();

    assert!(matches!(err, CrabError::WorkflowDuplicateOutput { .. }));
    let text = std::fs::read_to_string(root.join("crab.yaml")).unwrap();
    assert!(!text.contains("train.py"));
}
