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
        // Tests in other modules may have set `GIT_DIR` to a
        // shared test repo via `GitDirGuard`. Clearing both
        // env vars makes subprocess git commands honor only
        // the explicit `current_dir`.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn run_show_reads_params_at_head() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::write(repo.join("params.yaml"), b"lr: 0.1\nepochs: 3\n").unwrap();
    git(repo, &["add", "params.yaml"]);
    git(repo, &["commit", "-m", "init"]);

    let args = ShowArgs {
        git_ref: "HEAD".into(),
        paths: vec![],
        format: Format::Table,
        json: false,
    };
    run_show_in(&args, repo).unwrap();
}

#[test]
fn run_diff_between_branches() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git_init(repo);
    std::fs::write(repo.join("params.yaml"), b"lr: 0.1\n").unwrap();
    git(repo, &["add", "params.yaml"]);
    git(repo, &["commit", "-m", "a"]);
    git(repo, &["checkout", "-b", "b"]);
    std::fs::write(repo.join("params.yaml"), b"lr: 0.2\n").unwrap();
    git(repo, &["commit", "-am", "b"]);

    let args = DiffArgs {
        revisions: vec!["main".into(), "b".into()],
        paths: vec![],
        format: Format::Table,
        md: false,
        all: false,
        deps: false,
        no_path: false,
        json: false,
    };
    run_diff_in(&args, repo).unwrap();
}

#[test]
fn diff_args_parse_dvc_targets_and_revisions() {
    let args = DiffArgs::try_parse_from([
        "diff",
        "--targets",
        "params.yaml",
        "conf/model.yaml",
        "--all",
        "--md",
        "--no-path",
        "--",
        "main",
        "candidate",
    ])
    .unwrap();

    assert_eq!(
        args.paths,
        vec![
            PathBuf::from("params.yaml"),
            PathBuf::from("conf/model.yaml")
        ]
    );
    assert!(args.all);
    assert!(args.md);
    assert!(args.no_path);
    assert_eq!(args.revisions, vec!["main", "candidate"]);
    assert_eq!(
        args.comparison_refs().unwrap(),
        ("main".to_owned(), "candidate".to_owned())
    );
}

#[test]
fn diff_args_default_to_head_vs_workspace() {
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
fn default_targets_include_workflow_and_stage_param_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::write(
        repo.join("crab.yaml"),
        "params:\n  - conf/global.yaml\nstages:\n  train:\n    cmd: \"true\"\n    wdir: models\n    params:\n      - model.lr\n      - train.yaml:\n          - epochs\n      - all.json:\n",
    )
    .unwrap();

    let targets = default_targets(repo, &[], false).unwrap();
    let rendered = targets
        .iter()
        .map(|target| {
            (
                target.path.clone(),
                target
                    .keys
                    .as_ref()
                    .map(|keys| keys.iter().cloned().collect::<Vec<_>>()),
            )
        })
        .collect::<Vec<_>>();

    assert_eq!(
        rendered,
        vec![
            (PathBuf::from("conf/global.yaml"), None),
            (PathBuf::from("models/all.json"), None),
            (
                PathBuf::from("models/train.yaml"),
                Some(vec!["epochs".to_owned()])
            ),
            (PathBuf::from("params.yaml"), None),
        ]
    );

    let deps = default_targets(repo, &[], true).unwrap();
    assert_eq!(
        deps.iter()
            .map(|target| target.path.clone())
            .collect::<Vec<_>>(),
        vec![
            PathBuf::from("conf/global.yaml"),
            PathBuf::from("models/all.json"),
            PathBuf::from("models/train.yaml"),
        ]
    );
}

#[test]
fn params_diff_target_keys_expand_subtrees() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    std::fs::write(
        repo.join("params.yaml"),
        b"lr: 0.01\ntrain:\n  epochs: 10\n  layers: 3\n",
    )
    .unwrap();

    let targets = vec![ParamTarget {
        path: PathBuf::from("params.yaml"),
        keys: Some(BTreeSet::from(["train".to_owned()])),
    }];
    let map = read_param_map_at_ref(repo, WORKSPACE_REF, &targets).unwrap();

    assert_eq!(map.len(), 2);
    assert!(map.contains_key(&ParamKey {
        path: PathBuf::from("params.yaml"),
        param: "train.epochs".to_owned(),
    }));
    assert!(map.contains_key(&ParamKey {
        path: PathBuf::from("params.yaml"),
        param: "train.layers".to_owned(),
    }));
}

#[test]
fn params_diff_keeps_same_param_names_scoped_by_path() {
    let mut old = ParamMap::new();
    old.insert(
        ParamKey {
            path: PathBuf::from("params.yaml"),
            param: "lr".to_owned(),
        },
        Scalar::Float(0.1),
    );
    old.insert(
        ParamKey {
            path: PathBuf::from("conf/model.yaml"),
            param: "lr".to_owned(),
        },
        Scalar::Float(0.01),
    );

    let mut new = ParamMap::new();
    new.insert(
        ParamKey {
            path: PathBuf::from("params.yaml"),
            param: "lr".to_owned(),
        },
        Scalar::Float(0.2),
    );
    new.insert(
        ParamKey {
            path: PathBuf::from("conf/model.yaml"),
            param: "lr".to_owned(),
        },
        Scalar::Float(0.02),
    );

    let diff = diff_param_maps(&old, &new);
    assert_eq!(diff.changed.len(), 2);
    assert!(diff.changed.contains_key(&ParamKey {
        path: PathBuf::from("params.yaml"),
        param: "lr".to_owned(),
    }));
    assert!(diff.changed.contains_key(&ParamKey {
        path: PathBuf::from("conf/model.yaml"),
        param: "lr".to_owned(),
    }));
}

#[test]
fn params_diff_table_hides_path_only_when_requested() {
    let mut old = ParamMap::new();
    old.insert(
        ParamKey {
            path: PathBuf::from("params.yaml"),
            param: "lr".to_owned(),
        },
        Scalar::Float(0.1),
    );
    let mut new = ParamMap::new();
    new.insert(
        ParamKey {
            path: PathBuf::from("params.yaml"),
            param: "lr".to_owned(),
        },
        Scalar::Float(0.2),
    );
    let diff = diff_param_maps(&old, &new);

    let with_path = render_param_table(
        &diff,
        "HEAD",
        "workspace",
        ParamRenderOptions {
            no_path: false,
            include_unchanged: false,
        },
    );
    assert!(with_path.contains("params.yaml"));

    let without_path = render_param_table(
        &diff,
        "HEAD",
        "workspace",
        ParamRenderOptions {
            no_path: true,
            include_unchanged: false,
        },
    );
    assert!(!without_path.contains("params.yaml"));
    assert!(without_path.contains("lr"));
}

#[test]
fn scalar_json_roundtrip_shapes() {
    let cases = [
        (Scalar::Bool(true), "true"),
        (Scalar::Int(42), "42"),
        (Scalar::String("abc".into()), "\"abc\""),
    ];
    for (s, expected) in cases {
        let j: ScalarJson = (&s).into();
        let out = serde_json::to_string(&j).unwrap();
        assert_eq!(out, expected, "mapping for {s:?}");
    }
    // Float carries its own display.
    let f = ScalarJson::from(&Scalar::Float(0.25));
    assert_eq!(serde_json::to_string(&f).unwrap(), "0.25");
    // Null serializes as JSON null.
    let n = ScalarJson::from(&Scalar::Null);
    assert_eq!(serde_json::to_string(&n).unwrap(), "null");
}
