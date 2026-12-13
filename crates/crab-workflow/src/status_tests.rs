use super::*;
use crate::{CachedCmd, Cmd, EnvSpec, LockedDep, StageCacheEntry};
use crab_types::workflow::StageHash;
use std::path::PathBuf;

fn make_stage(name: &str) -> Stage {
    let mut s = Stage::new(
        StageName::parse(name).unwrap(),
        Cmd::Shell("echo hi".into()),
    );
    s.env = EnvSpec::Empty;
    s
}

fn hash_bytes(data: &[u8]) -> [u8; 32] {
    let mut hash = [0u8; 32];
    for (i, byte) in data.iter().take(31).enumerate() {
        hash[i] = *byte;
    }
    hash[31] = data.len() as u8;
    hash
}

fn seed_lockfile_entry(
    lockfile: &mut Lockfile,
    stage: &Stage,
    dep_hashes: &BTreeMap<String, [u8; 32]>,
    params: &BTreeMap<String, String>,
) {
    let entry = StageCacheEntry {
        schema_version: 1,
        stage_hash: StageHash([0xab; 32]),
        stage_name: stage.name.as_str().to_owned(),
        cmd: CachedCmd::Shell {
            shell: "echo hi".into(),
        },
        outs: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        executed_at: "2024-01-01T00:00:00Z".into(),
        duration_ms: 100,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "test".into(),
    };

    let locked_deps: Vec<LockedDep> = dep_hashes
        .iter()
        .map(|(path, hash)| LockedDep {
            path: PathBuf::from(path),
            hash: *hash,
            size: 0,
        })
        .collect();

    lockfile
        .upsert(&entry, locked_deps, params.clone(), BTreeMap::new())
        .unwrap();
}

#[test]
fn classify_up_to_date_when_hashes_match() {
    let stage = make_stage("build");
    let dep_hash = hash_bytes(b"hello");
    let mut deps = BTreeMap::new();
    deps.insert("a.txt".to_owned(), dep_hash);

    let mut lockfile = Lockfile::new();
    seed_lockfile_entry(&mut lockfile, &stage, &deps, &BTreeMap::new());

    let inputs = StageInputs {
        dep_hashes: deps,
        params: BTreeMap::new(),
        env: BTreeMap::new(),
        frozen: false,
        always_changed: false,
    };

    let status = classify_stage(&stage.name, &inputs, &lockfile);
    assert_eq!(status, StageStatus::UpToDate);
}

#[test]
fn classify_not_run_when_no_lockfile_entry() {
    let stage = make_stage("build");
    let lockfile = Lockfile::new();

    let inputs = StageInputs {
        dep_hashes: BTreeMap::new(),
        params: BTreeMap::new(),
        env: BTreeMap::new(),
        frozen: false,
        always_changed: false,
    };

    let status = classify_stage(&stage.name, &inputs, &lockfile);
    assert_eq!(status, StageStatus::NotRun);
}

#[test]
fn classify_frozen_regardless_of_lockfile() {
    let stage = make_stage("build");
    let lockfile = Lockfile::new();

    let inputs = StageInputs {
        dep_hashes: BTreeMap::new(),
        params: BTreeMap::new(),
        env: BTreeMap::new(),
        frozen: true,
        always_changed: true,
    };

    let status = classify_stage(&stage.name, &inputs, &lockfile);
    assert_eq!(status, StageStatus::Frozen);
}

#[test]
fn classify_always_changed_as_outdated() {
    let stage = make_stage("poll");
    let mut lockfile = Lockfile::new();
    seed_lockfile_entry(&mut lockfile, &stage, &BTreeMap::new(), &BTreeMap::new());

    let inputs = StageInputs {
        dep_hashes: BTreeMap::new(),
        params: BTreeMap::new(),
        env: BTreeMap::new(),
        frozen: false,
        always_changed: true,
    };

    let status = classify_stage(&stage.name, &inputs, &lockfile);
    match status {
        StageStatus::Outdated { changes, upstream } => {
            assert!(upstream.is_none());
            assert_eq!(changes[0].category, "always_changed");
            assert_eq!(changes[0].key, "poll");
        }
        other => panic!("expected Outdated, got {other:?}"),
    }
}

#[test]
fn classify_outdated_when_dep_changed() {
    let stage = make_stage("build");
    let original_hash = hash_bytes(b"original");
    let mut deps = BTreeMap::new();
    deps.insert("data.csv".to_owned(), original_hash);

    let mut lockfile = Lockfile::new();
    seed_lockfile_entry(&mut lockfile, &stage, &deps, &BTreeMap::new());

    // Now the dep has changed.
    let new_hash = hash_bytes(b"modified");
    let mut new_deps = BTreeMap::new();
    new_deps.insert("data.csv".to_owned(), new_hash);

    let inputs = StageInputs {
        dep_hashes: new_deps,
        params: BTreeMap::new(),
        env: BTreeMap::new(),
        frozen: false,
        always_changed: false,
    };

    let status = classify_stage(&stage.name, &inputs, &lockfile);
    match status {
        StageStatus::Outdated { changes, upstream } => {
            assert!(upstream.is_none());
            assert!(!changes.is_empty());
            assert_eq!(changes[0].category, "dep");
            assert_eq!(changes[0].key, "data.csv");
        }
        other => panic!("expected Outdated, got {other:?}"),
    }
}

#[test]
fn classify_outdated_when_param_changed() {
    let stage = make_stage("train");
    let mut params = BTreeMap::new();
    params.insert("model.lr".to_owned(), "0.001".to_owned());

    let mut lockfile = Lockfile::new();
    seed_lockfile_entry(&mut lockfile, &stage, &BTreeMap::new(), &params);

    // Param value changed.
    let mut new_params = BTreeMap::new();
    new_params.insert("model.lr".to_owned(), "0.01".to_owned());

    let inputs = StageInputs {
        dep_hashes: BTreeMap::new(),
        params: new_params,
        env: BTreeMap::new(),
        frozen: false,
        always_changed: false,
    };

    let status = classify_stage(&stage.name, &inputs, &lockfile);
    match status {
        StageStatus::Outdated { changes, .. } => {
            assert!(
                changes
                    .iter()
                    .any(|c| c.category == "param" && c.key == "model.lr")
            );
        }
        other => panic!("expected Outdated, got {other:?}"),
    }
}

#[test]
fn summary_exit_code_zero_when_all_up_to_date() {
    let entries = vec![
        StageStatusEntry {
            name: "a".to_owned(),
            status: StageStatus::UpToDate,
        },
        StageStatusEntry {
            name: "b".to_owned(),
            status: StageStatus::Frozen,
        },
    ];
    let summary = compute_summary(&entries);
    assert_eq!(summary.exit_code(), EXIT_UP_TO_DATE);
}

#[test]
fn summary_exit_code_one_when_outdated() {
    let entries = vec![
        StageStatusEntry {
            name: "a".to_owned(),
            status: StageStatus::UpToDate,
        },
        StageStatusEntry {
            name: "b".to_owned(),
            status: StageStatus::Outdated {
                changes: vec![],
                upstream: None,
            },
        },
    ];
    let summary = compute_summary(&entries);
    assert_eq!(summary.exit_code(), EXIT_OUTDATED);
}

#[test]
fn summary_exit_code_one_when_not_run() {
    let entries = vec![StageStatusEntry {
        name: "a".to_owned(),
        status: StageStatus::NotRun,
    }];
    let summary = compute_summary(&entries);
    assert_eq!(summary.exit_code(), EXIT_OUTDATED);
}

#[test]
fn format_text_shows_outdated_pipeline() {
    let status = PipelineStatus {
        stages: vec![
            StageStatusEntry {
                name: "clean".to_owned(),
                status: StageStatus::UpToDate,
            },
            StageStatusEntry {
                name: "train".to_owned(),
                status: StageStatus::Outdated {
                    changes: vec![
                        StatusChange {
                            category: "dep".to_owned(),
                            key: "data/features.csv".to_owned(),
                            detail: Some("content modified".to_owned()),
                        },
                        StatusChange {
                            category: "param".to_owned(),
                            key: "model.lr".to_owned(),
                            detail: Some("0.001 → 0.01".to_owned()),
                        },
                    ],
                    upstream: None,
                },
            },
            StageStatusEntry {
                name: "evaluate".to_owned(),
                status: StageStatus::Outdated {
                    changes: vec![],
                    upstream: Some("train".to_owned()),
                },
            },
            StageStatusEntry {
                name: "deploy".to_owned(),
                status: StageStatus::Frozen,
            },
        ],
        summary: PipelineSummary {
            total: 4,
            up_to_date: 1,
            outdated: 2,
            not_run: 0,
            frozen: 1,
        },
    };

    let text = format_text(&status);
    assert!(text.contains("Pipeline is outdated."));
    assert!(text.contains("clean:"));
    assert!(text.contains("up-to-date"));
    assert!(text.contains("train:"));
    assert!(text.contains("outdated"));
    assert!(text.contains("data/features.csv"));
    assert!(text.contains("content modified"));
    assert!(text.contains("model.lr"));
    assert!(text.contains("0.001 → 0.01"));
    assert!(text.contains("evaluate:"));
    assert!(text.contains("upstream: train"));
    assert!(text.contains("deploy:"));
    assert!(text.contains("frozen"));
    assert!(text.contains("skipped"));
}

#[test]
fn format_text_shows_up_to_date_pipeline() {
    let status = PipelineStatus {
        stages: vec![StageStatusEntry {
            name: "build".to_owned(),
            status: StageStatus::UpToDate,
        }],
        summary: PipelineSummary {
            total: 1,
            up_to_date: 1,
            outdated: 0,
            not_run: 0,
            frozen: 0,
        },
    };

    let text = format_text(&status);
    assert!(text.contains("Pipeline is up-to-date."));
}

#[test]
fn format_json_produces_valid_structured_output() {
    let status = PipelineStatus {
        stages: vec![
            StageStatusEntry {
                name: "clean".to_owned(),
                status: StageStatus::UpToDate,
            },
            StageStatusEntry {
                name: "train".to_owned(),
                status: StageStatus::Outdated {
                    changes: vec![StatusChange {
                        category: "dep".to_owned(),
                        key: "data.csv".to_owned(),
                        detail: Some("content modified".to_owned()),
                    }],
                    upstream: None,
                },
            },
            StageStatusEntry {
                name: "deploy".to_owned(),
                status: StageStatus::Frozen,
            },
        ],
        summary: PipelineSummary {
            total: 3,
            up_to_date: 1,
            outdated: 1,
            not_run: 0,
            frozen: 1,
        },
    };

    let json_str = format_json(&status).unwrap();

    // Verify it's valid JSON by round-tripping through serde_json.
    let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();

    // Check top-level structure.
    assert!(parsed.get("stages").unwrap().is_array());
    assert!(parsed.get("summary").unwrap().is_object());

    // Check stage entries.
    let stages = parsed["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 3);
    assert_eq!(stages[0]["name"], "clean");
    assert_eq!(stages[0]["status"]["status"], "up_to_date");
    assert_eq!(stages[1]["name"], "train");
    assert_eq!(stages[1]["status"]["status"], "outdated");
    assert_eq!(stages[1]["status"]["changes"][0]["category"], "dep");
    assert_eq!(stages[1]["status"]["changes"][0]["key"], "data.csv");
    assert_eq!(stages[2]["name"], "deploy");
    assert_eq!(stages[2]["status"]["status"], "frozen");

    // Check summary.
    let summary = &parsed["summary"];
    assert_eq!(summary["total"], 3);
    assert_eq!(summary["up_to_date"], 1);
    assert_eq!(summary["outdated"], 1);
    assert_eq!(summary["frozen"], 1);
}
