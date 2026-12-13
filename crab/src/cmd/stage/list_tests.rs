use super::*;

#[test]
fn stage_list_args_accept_dvc_flags() {
    let args = StageListArgs::try_parse_from([
        "list",
        "-R",
        "--all",
        "--fail",
        "--name-only",
        "--json",
        "pipelines",
    ])
    .unwrap();

    assert!(args.recursive);
    assert!(args.all);
    assert!(args.fail);
    assert!(args.name_only);
    assert!(args.json);
    assert_eq!(args.targets, vec!["pipelines".to_owned()]);
}

#[test]
fn stage_list_lists_root_stages_with_descriptions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("crab.yaml"),
        "stages:\n  prepare:\n    cmd: python prepare.py\n    outs: [data/prepared]\n  train:\n    cmd: python train.py\n    desc: Train the model\n    deps: [data/prepared]\n    outs: [model.pkl]\n",
    )
    .unwrap();

    let payload = run_stage_list(
        &StageListArgs {
            targets: Vec::new(),
            recursive: false,
            all: false,
            fail: false,
            name_only: false,
            json: true,
        },
        root,
    )
    .unwrap();

    assert_eq!(payload.stages.len(), 2);
    assert_eq!(payload.stages[0].name, "prepare");
    assert_eq!(payload.stages[0].description, "Outputs data/prepared");
    assert_eq!(payload.stages[1].name, "train");
    assert_eq!(payload.stages[1].description, "Train the model");
}

#[test]
fn stage_list_accepts_path_qualified_dvc_stage_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("models")).unwrap();
    std::fs::write(
        root.join("models/crab.yaml"),
        "stages:\n  train:\n    cmd: python train.py\n    outs: [model.pkl]\n  eval:\n    cmd: python eval.py\n    metrics: [scores.json]\n",
    )
    .unwrap();

    let payload = run_stage_list(
        &StageListArgs {
            targets: vec!["models/dvc.yaml:eval".to_owned()],
            recursive: false,
            all: false,
            fail: false,
            name_only: false,
            json: true,
        },
        root,
    )
    .unwrap();

    assert_eq!(payload.stages.len(), 1);
    assert_eq!(payload.stages[0].name, "models.eval");
    assert_eq!(
        payload.stages[0].workflow_file,
        PathBuf::from("models/crab.yaml")
    );
    assert_eq!(payload.stages[0].description, "Reports models/scores.json");
}

#[test]
fn stage_list_all_skips_invalid_workflows_without_fail() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("bad")).unwrap();
    std::fs::write(
        root.join("crab.yaml"),
        "stages:\n  ok:\n    cmd: echo ok\n    outs: [ok.txt]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("bad/crab.yaml"),
        "stages:\n  bad:\n    unknown: true\n",
    )
    .unwrap();

    let payload = run_stage_list(
        &StageListArgs {
            targets: Vec::new(),
            recursive: false,
            all: true,
            fail: false,
            name_only: false,
            json: true,
        },
        root,
    )
    .unwrap();

    assert_eq!(payload.stages.len(), 1);
    assert_eq!(payload.skipped, vec![PathBuf::from("bad/crab.yaml")]);
}
