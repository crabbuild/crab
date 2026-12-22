use super::*;
use serde_json::json;

const MATRIX: &str = include_str!("../../../tests/actions/language/matrix.yml");
const NODE: &str = include_str!("../../../tests/actions/node.yml");
const PINNED: &str = include_str!("../../../tests/actions/node-pinned.yml");
const ACTION: &str = include_str!("../../../tests/actions/action.yml");
const DISPATCH: &str = r#"on:
  push:
  workflow_dispatch:
    inputs:
      label: {description: Build lane, default: Blue}
      lint: {type: boolean, default: true}
      runner: {type: choice, required: true, options: [ubuntu-latest, ubuntu-24.04]}
jobs:
  build:
    runs-on: ubuntu-latest
    steps: [{run: echo build}]
"#;

#[test]
fn run_identity_is_bound_after_admission_for_steps_and_dependent_outputs() {
    let yaml = include_str!("../../../tests/actions/artifact-context.yml");
    let frozen = fixture(yaml).unwrap();
    assert!(frozen.supports_executor());
    let saved = serde_json::to_vec(&frozen).unwrap();
    let empty = Observation::default();
    assert!(frozen.prepare_step(&BTreeMap::new(), 0, 0, &empty).is_err());
    let run = uuid::Uuid::now_v7();
    let repository = uuid::Uuid::now_v7();
    let id = run.as_u128().to_string();
    for attempt in [1, 2] {
        let mut plan = serde_json::from_slice::<Plan>(&saved).unwrap();
        plan.bind_identity(
            crate::cells::actions::Key {
                repository,
                run,
                attempt,
            },
            &"a".repeat(40),
        );
        let first = plan
            .prepare_step(&BTreeMap::new(), 0, 0, &empty)
            .unwrap()
            .step
            .unwrap();
        assert_eq!(first["env"]["BUILD_ID"], id);
        assert_eq!(first["env"]["ATTEMPT"], attempt.to_string());
        assert!(first["run"].as_str().unwrap().contains("/tmp/job/temp"));
        let changes = [(0, Change::Completed(empty.clone()))].into();
        let download = plan
            .prepare_step(&changes, 1, 0, &empty)
            .unwrap()
            .step
            .unwrap();
        assert_eq!(download["with"]["name"], format!("bundle-{id}-{attempt}"));
        assert_eq!(download["with"]["path"], "/tmp/job/temp/restored");
    }
    for field in ["run_id", "run_attempt", "sha", "workspace"] {
        let job = format!("  build:\n    if: github.{field} != ''\n");
        assert!(fixture(&yaml.replace("  build:\n", &job)).is_err());
        let group = format!("concurrency: ${{{{ github.{field} }}}}\n{yaml}");
        assert!(fixture(&group).is_err());
    }
}

#[test]
fn step_identity_uses_the_admitted_revision_without_changing_the_approved_plan() {
    let yaml = r#"name: CI
on: push
env:
  TREE: ${{ github.workspace }}/tree
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skipped
      - run: echo ${{ github.sha }}
        working-directory: ${{ env.TREE }}
"#;
    let plan = fixture_event(
        yaml,
        Event::Push {
            branch: "feature/docs".into(),
            changed_paths: None,
        },
    )
    .unwrap();
    let approved = serde_json::to_vec(&plan).unwrap();
    for commit in ["a".repeat(40), "b".repeat(40)] {
        let mut plan: Plan = serde_json::from_slice(&approved).unwrap();
        plan.bind_identity(
            crate::cells::actions::Key {
                repository: uuid::Uuid::now_v7(),
                run: uuid::Uuid::now_v7(),
                attempt: 1,
            },
            &commit,
        );
        let prepare = |index| {
            serde_json::to_value(
                plan.prepare_step(&BTreeMap::new(), 0, index, &Observation::default())
                    .unwrap(),
            )
            .unwrap()
        };
        let first = prepare(0);
        assert!(first["step"].is_null());
        let env = &first["github_env"];
        assert_eq!(env["GITHUB_SHA"], commit);
        assert_eq!(env["GITHUB_JOB"], "build");
        assert_eq!(env["GITHUB_EVENT_NAME"], "push");
        assert_eq!(env["GITHUB_REF"], "refs/heads/feature/docs");
        assert_eq!(env["GITHUB_REF_NAME"], "feature/docs");
        assert_eq!(env["GITHUB_WORKFLOW"], "CI");
        let next = prepare(1);
        assert!(next.get("github_env").is_none());
        assert_eq!(next["step"]["run"], format!("echo {commit}"));
        assert_eq!(next["step"]["working-directory"], "tree");
        assert_eq!(next["step"]["env"]["TREE"], "/tmp/job/workspace/tree");
    }
}

#[test]
fn artifact_retention_follows_the_admitted_attempt_and_rejects_invalid_expansions() {
    let source = include_str!("../../../tests/actions/artifact-rerun.yml");
    let mut plan = fixture(source).unwrap();
    let mut key = crate::cells::actions::Key {
        repository: uuid::Uuid::now_v7(),
        run: uuid::Uuid::now_v7(),
        attempt: 1,
    };
    let mut observed = Observation::default();
    observed.steps.insert(
        "source".into(),
        runtime::Step {
            outcome: "success".into(),
            conclusion: "success".into(),
            outputs: BTreeMap::new(),
        },
    );
    for attempt in [1, 2, 30, 31] {
        key.attempt = attempt;
        plan.bind_identity(key, &"a".repeat(40));
        let upload = plan
            .prepare_step(&BTreeMap::new(), 0, 2, &observed)
            .unwrap()
            .step
            .unwrap();
        let days = artifact::retention_days(&upload["with"]["retention-days"]);
        assert_eq!(days.ok(), (attempt <= 30).then_some(i64::from(attempt)));
    }
    for bad in ["-1", "31", "true", "1.5", "'bad'", "''"] {
        let problem = fixture(&source.replace(
            "retention-days: ${{ github.run_attempt }}",
            &format!("retention-days: {bad}"),
        ))
        .err()
        .unwrap();
        assert_eq!(problem.reason, "invalid artifact retention", "{bad}");
    }
}

#[test]
fn matrix_templates_preserve_typed_values_and_runtime_references() {
    let plan = fixture(MATRIX).unwrap();
    assert_eq!(
        plan.jobs
            .iter()
            .map(|j| j.runner.as_str())
            .collect::<Vec<_>>(),
        ["ubuntu-latest", "ubuntu-24.04", "ubuntu-latest"]
    );
    assert_eq!(plan.jobs[2].needs, ["build[0]", "build[1]"]);
    assert_eq!(plan.jobs[2].state, "blocked");
    for (from, to) in [
        ("steps.record.outputs.target", "steps.later.outputs.target"),
        ("matrix['os']", "matrix['other']"),
        ("needs.build.outputs.target", "needs.other.outputs.target"),
        ("runner.os", "runner.unknown"),
        ("shell: bash", "shell: other"),
        ("matrix.os", "hashFiles('missing')"),
    ] {
        assert!(fixture(&MATRIX.replace(from, to)).is_err(), "{to}");
    }
}

#[test]
fn diagnostic_tracks_the_actual_mapping_not_script_or_comment_text() {
    let source = "on: workflow_dispatch\njobs:\n  'build':\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo *hello &world\n      - uses: actions/checkout@v9";
    let problem = fixture(source).err().unwrap();
    assert_eq!(problem.line, Some(8));
    assert_eq!(problem.reason, "action revision absent from catalog");
    assert!(fixture(&source.replace("@v9", "@v4")).is_ok());
    for invalid in [
        "on: push\non: push",
        "jobs: &a {}",
        "jobs: !tag {}",
        "jobs: {}\n---\non: push",
        &format!("x: {}{}", "[".repeat(40), "]".repeat(40)),
    ] {
        assert!(source::parse(invalid, &mut None).is_err(), "{invalid}");
    }
}

#[test]
fn reusable_workflow_cannot_regain_a_callers_dropped_permission() {
    let path = ".github/workflows/ci.yml";
    let caller = "on: workflow_dispatch\npermissions: {}\njobs:\n  test:\n    uses: ./.github/workflows/reuse.yml";
    let child = "on: workflow_call\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps: [{run: echo hello}]";
    let check = |child: &str| {
        let discovery = Discovery {
            diagnostic: None,
            workflows: [(path, caller), (".github/workflows/reuse.yml", child)]
                .into_iter()
                .map(|(path, source)| super::super::Workflow {
                    path: path.into(),
                    oid: "a".repeat(40),
                    diagnostic: None,
                    source: Some(source.into()),
                })
                .collect(),
        };
        manual(&discovery, path, Fields::new(), "refs/heads/main")
    };
    assert!(!check(child).unwrap().jobs[0].contents_read);
    assert!(check(&format!("permissions: {{contents: read}}\n{child}")).is_err());
    let exporting = r#"on:
  workflow_call:
    outputs:
      artifact:
        value: ${{ jobs.build.outputs.path }}
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      path: ${{ steps.write.outputs.path }}
    steps:
      - id: write
        run: echo 'path=lib' >> "$GITHUB_OUTPUT"
"#;
    assert!(check(exporting).is_ok());
    assert!(check(&exporting.replace("build.outputs.path", "build.outputs.missing")).is_err());
}

#[test]
fn replacement_releases_only_the_next_eligible_status_matrix_leg() {
    let plan = fixture(
        r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    steps: [{run: echo build}]
  report:
    needs: build
    if: always() && needs.build.result == 'cancelled'
    runs-on: ubuntu-latest
    strategy:
      matrix: {name: [first, second]}
      max-parallel: 1
    concurrency: "report-${{ strategy.job-index }}-${{ matrix.name }}"
    steps: [{run: echo report}]
  publish:
    needs: report
    runs-on: ubuntu-latest
    steps: [{run: echo publish}]
"#,
    )
    .unwrap();
    let saved: Plan = serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
    assert_eq!(saved.job_groups[&2].group, "report-1-second");
    assert_eq!(
        saved.schedule(&[(0, Change::Expired)].into()).unwrap(),
        ["cancelled", "queued", "blocked", "blocked"]
    );
    assert_eq!(
        saved
            .schedule(&[(0, Change::Expired), (1, Change::Expired)].into())
            .unwrap(),
        ["cancelled", "cancelled", "queued", "blocked"]
    );
    assert_eq!(
        saved
            .schedule(
                &[
                    (0, Change::Expired),
                    (1, Change::Expired),
                    (2, Change::Expired)
                ]
                .into()
            )
            .unwrap(),
        ["cancelled", "cancelled", "cancelled", "skipped"]
    );
}

#[test]
fn expression_templates_budget_the_expanded_result_and_check_inactive_segments() {
    let source = |s: &str| {
        format!(
            "on: workflow_dispatch\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          {s}"
        )
    };
    assert!(fixture(&source("echo ${{ format('}}}}{0}', 1) }}")).is_ok());
    for expression in [
        "echo ${{ runner.os }} ${{ steps.future.outcome }}",
        "echo ${{ true || unknown.value }}",
        "echo ${{ format('{1}', 'a') }}",
        "echo ${{ format('}', 0) }}",
        "echo ${{ format('{0}', 1)",
        &format!(
            "echo ${{{{ format('{{0}}{{0}}', '{}') }}}}",
            "x".repeat(8200)
        ),
    ] {
        assert!(fixture(&source(expression)).is_err());
    }
}

#[test]
#[ignore = "requires npm ci in tests/actions/language with Node 22.15+ or 24"]
fn compare_with_github_actions_language_services() {
    use github_actions_models::{
        action::Action,
        workflow::{Job, Workflow},
    };
    use std::process::{Command, Stdio};

    let expressions = [
        "format('ubuntu-{0}', matrix.os)",
        "format('{{{1}}} {0}', true, inputs.version)",
        "toJSON(fromJSON('[\"one\",\"two\"]'))",
        "matrix['os'] == 'LATEST' && inputs.version >= 22",
        "join(fromJSON('[\"Node\",\"22\"]'), '-')",
        "contains(fromJSON('[\"push\",\"manual\"]'), 'PUSH')",
        "endsWith('v22', inputs.version)",
        "startsWith('test', 'TE') && !false || false",
        "github.ref_name == 'main' && 'yes' || 'no'",
        "case(inputs.version == 20, 'old', inputs.version == 22, 'current', 'unknown')",
        "inputs.version == '22'",
        "null == false && '' == 0",
        "'München' == 'MÜNCHEN'",
        "fromJSON('false')",
        "format('it''s {0}', 'ready')",
    ];
    let context =
        json!({"inputs":{"version":22},"matrix":{"os":"latest"},"github":{"ref_name":"main"}});
    let rerun = include_str!("../../../tests/actions/artifact-rerun.yml");
    let cache = include_str!("../../../tests/actions/cache.yml");
    let workflows = [
        NODE,
        PINNED,
        MATRIX,
        "on: push\njobs: {broken: {runs-on: ubuntu-latest, unknown: true}}",
        include_str!("../../../tests/actions/artifacts.yml"),
        include_str!("../../../tests/actions/artifact-context.yml"),
        DISPATCH,
        rerun,
        cache,
    ];
    let mut child = Command::new("node")
        .current_dir("tests/actions/language")
        .args(["--import", "./schema.mjs", "compare.mjs"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &json!({"workflows":workflows,"action":ACTION,"expressions":expressions,"context":context}),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["actionErrors"], json!([]));
    serde_yaml::from_str::<Action>(ACTION).unwrap();
    let scope = condition::Context {
        inputs: context["inputs"].as_object().unwrap(),
        github: context["github"].as_object().unwrap(),
        matrix: Some(context["matrix"].as_object().unwrap()),
        strategy: None,
        needs: &[],
        settled: &[],
        runtime: None,
        step: None,
    };
    for (i, expr) in expressions.iter().enumerate() {
        let value = scope
            .resolve(&Value::from(format!("${{{{ {expr} }}}}")))
            .unwrap();
        assert_eq!(value, result["values"][i], "{expr}");
    }
    for (i, source) in workflows.iter().enumerate() {
        let path = ".github/workflows/ci.yml";
        let discovery = Discovery {
            diagnostic: None,
            workflows: vec![super::super::Workflow {
                path: path.into(),
                oid: "a".repeat(40),
                diagnostic: None,
                source: Some((*source).into()),
            }],
        };
        let event = if *source == rerun || *source == cache {
            Event::WorkflowDispatch {
                inputs: Fields::new(),
            }
        } else {
            Event::Push {
                branch: "main".into(),
                changed_paths: None,
            }
        };
        let plan = preview(&discovery, path, event, "refs/heads/main");
        let reference = &result["plans"][i];
        if i == 3 {
            assert!(reference.is_null() && plan.is_err());
            continue;
        }
        let plan = plan.unwrap();
        if *source == DISPATCH {
            let forms = dispatch_forms(&discovery);
            let DispatchForm::Inputs(specs) = &forms[path] else {
                panic!("manual inputs rejected")
            };
            assert_eq!(json!(specs), result["dispatchInputs"][i]);
        }
        let model: Workflow = serde_yaml::from_str(source).unwrap();
        assert_eq!(model.jobs.len(), reference.as_array().unwrap().len());
        let mut uses = BTreeSet::new();
        for row in reference.as_array().unwrap() {
            let id = row["id"].as_str().unwrap();
            let Job::NormalJob(job) = &model.jobs[id] else {
                panic!("unexpected reusable job")
            };
            assert_eq!(json!(job.needs), row["needs"]);
            let legs = plan
                .jobs
                .iter()
                .filter(|j| j.id.starts_with(&format!("{id}[")))
                .collect::<Vec<_>>();
            let axis = &row["matrix"]["os"];
            assert_eq!(legs.len(), axis.as_array().map_or(1, Vec::len));
            for (ix, leg) in legs.iter().enumerate() {
                assert_eq!(leg.matrix.get("os"), axis.get(ix));
                let needs: BTreeSet<_> = leg
                    .needs
                    .iter()
                    .map(|dep| dep.split('[').next().unwrap())
                    .collect();
                assert_eq!(json!(needs), row["needs"]);
            }
            uses.extend(
                row["uses"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap()),
            );
        }
        assert_eq!(uses, plan.pins.keys().map(String::as_str).collect());
    }
}

#[test]
fn observed_workspace_hash_and_step_outputs_gate_dependent_jobs() {
    use sha2::{Digest, Sha256};
    let source = r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    steps: [{id: record, run: echo build}]
    outputs:
      hash: "${{ hashFiles('/**/*.lock', '!vendor/**') }}"
      path: "${{ format('{0}/{1}', runner.os, steps.record.outputs.target) }}"
  publish:
    needs: build
    if: needs.build.outputs.path == 'Linux/bin' && needs.build.outputs.hash == 'HASH'
    runs-on: ubuntu-latest
    steps: [{run: echo publish}]
"#;
    let digest = Sha256::digest(b"locked");
    let expected = format!("{:x}", Sha256::digest(digest));
    let plan = fixture(&source.replace("HASH", &expected)).unwrap();
    let mut result = Observation::default();
    result.runner.insert("os".into(), "Linux".into());
    result.steps.insert(
        "record".into(),
        runtime::Step {
            outcome: "success".into(),
            conclusion: "success".into(),
            outputs: [("target".into(), "bin".into())].into(),
        },
    );
    let schedule = |result: Observation| plan.schedule(&[(0, Change::Completed(result))].into());
    assert!(schedule(result.clone()).is_err());
    result.files = Some(BTreeMap::new());
    assert_eq!(schedule(result.clone()).unwrap(), ["success", "skipped"]);
    result.files = Some(
        [
            ("Cargo.lock".into(), digest.into()),
            ("vendor/other.lock".into(), [0; 32]),
        ]
        .into(),
    );
    assert_eq!(schedule(result.clone()).unwrap(), ["success", "queued"]);
    result.files = Some([("../escape.lock".into(), [1; 32])].into());
    assert!(schedule(result).is_err());
}

#[test]
fn failure_only_stops_the_remaining_matrix_when_required() {
    for (fast, tolerate, expected) in [
        (true, false, ["failure", "cancelled"]),
        (false, false, ["failure", "queued"]),
        (true, true, ["success", "queued"]),
    ] {
        let plan=fixture(&format!("on: workflow_dispatch\njobs:\n  build:\n    runs-on: ubuntu-latest\n    continue-on-error: {tolerate}\n    strategy: {{fail-fast: {fast}, max-parallel: 1, matrix: {{x: [1, 2]}}}}\n    steps: [{{run: echo hi}}]")).unwrap();
        let result = Observation {
            failed: true,
            ..Default::default()
        };
        assert_eq!(
            plan.schedule(&[(0, Change::Completed(result))].into())
                .unwrap(),
            expected
        );
    }
}

#[test]
fn only_complete_hash_queries_can_use_a_filtered_observation() {
    let plan = fixture(MATRIX).unwrap();
    let first = plan
        .prepare_step(&BTreeMap::new(), 1, 0, &Observation::default())
        .unwrap();
    assert_eq!(
        serde_json::to_value(first).unwrap()["file_suffixes"],
        json!(["Cargo.lock"])
    );
    let mut obs = Observation {
        file_suffixes: Some(["Cargo.lock".to_owned()].into()),
        files: Some(BTreeMap::new()),
        ..Default::default()
    };
    assert_eq!(obs.hash_files(&[Some(json!("**/Cargo.lock"))]).unwrap(), "");
    obs.files
        .as_mut()
        .unwrap()
        .insert("src/Cargo.lock".into(), [1; 32]);
    let digest = obs.hash_files(&[Some(json!("**/Cargo.lock"))]).unwrap();
    assert_ne!(digest, "");
    assert_eq!(
        obs.hash_files(&[Some(json!("/tmp/job/workspace/src/Cargo.lock"))])
            .unwrap(),
        digest
    );
    assert!(obs.hash_files(&[Some(json!("**/*.lock"))]).is_err());
    assert!(obs.hash_files(&[Some(json!("**"))]).is_err());
}

#[test]
fn inventory_covers_nested_expressions_and_falls_back_for_dynamic_patterns() {
    let request = json!({
        "env": {"KEY":"${{ format('{0}', hashFiles('**/*.lock', '!vendor/**')) }}"},
        "run": "echo ${{ hashFiles('a/b.txt') }} ${{ hashFiles('Cargo.lock') }}"
    });
    assert_eq!(
        condition::hash_suffixes(&request).unwrap(),
        [".lock".into(), "b.txt".into(), "Cargo.lock".into()].into()
    );
    for value in [
        "hashFiles(env.PATH)",
        "hashFiles('**/*')",
        "hashFiles('src/**')",
    ] {
        assert!(condition::hash_suffixes(&json!({"if":value})).is_none());
    }
}

#[test]
fn step_preparation_uses_workspace_and_frozen_dependency_outputs() {
    let plan = fixture(MATRIX).unwrap();
    let mut observation = Observation::default();
    observation.runner.insert("os".into(), "Linux".into());
    let prepare = |runtime: &Observation| {
        plan.prepare_step(&BTreeMap::new(), 1, 1, runtime)
            .map(|i| i.step)
    };
    assert!(prepare(&observation).is_err());
    observation.files = Some(BTreeMap::new());
    assert!(prepare(&observation).unwrap().is_none());
    observation.files = Some([("src/Cargo.lock".into(), [1; 32])].into());
    let prepared = prepare(&observation).unwrap().unwrap();
    assert_eq!(prepared["shell"], "bash");
    assert_eq!(
        prepared["run"],
        "echo \"target=24.04\" >> \"$GITHUB_OUTPUT\"\n"
    );
    observation.steps.insert(
        "record".into(),
        runtime::Step {
            outcome: "success".into(),
            conclusion: "success".into(),
            outputs: [("target".into(), "24.04".into())].into(),
        },
    );
    assert!(prepare(&observation).is_err());
    let changes = [
        (0, Change::Completed(observation.clone())),
        (1, Change::Completed(observation)),
    ]
    .into();
    let report = plan
        .prepare_step(&changes, 2, 0, &Observation::default())
        .unwrap()
        .step
        .unwrap();
    assert_eq!(report["run"], "echo \"24.04\"");
}

#[test]
fn step_failure_skips_implicit_success_and_resolves_cleanup_environment() {
    let plan = fixture(
        r#"on: workflow_dispatch
env: {BASE: global}
jobs:
  test:
    runs-on: ubuntu-latest
    env: {BASE: job}
    steps:
      - run: echo initial
      - run: echo skip
      - if: failure() && !cancelled()
        env:
          BASE: ${{ env.BASE }}-step
        run: echo ${{ env.BASE }}-${{ job.status }}
"#,
    )
    .unwrap();
    let mut obs = Observation {
        failed: true,
        ..Default::default()
    };
    let prepare = |index, runtime: &Observation| {
        plan.prepare_step(&BTreeMap::new(), 0, index, runtime)
            .unwrap()
            .step
    };
    assert!(prepare(1, &obs).is_none());
    assert_eq!(prepare(2, &obs).unwrap()["run"], "echo job-step-failure");
    obs.env.insert("BASE".into(), "previous".into());
    assert_eq!(
        prepare(2, &obs).unwrap()["run"],
        "echo previous-step-failure"
    );
}

#[test]
fn executor_requires_initial_checkout_and_supported_directories() {
    let denied = fixture("on: workflow_dispatch\npermissions: {}\njobs: {test: {runs-on: ubuntu-latest, steps: [{uses: actions/checkout@v4}]}}").unwrap();
    assert!(!denied.supports_executor());
    assert!(
        denied
            .prepare_step(&BTreeMap::new(), 0, 0, &Observation::default())
            .is_err()
    );
    for (steps, supported) in [
        ("[{run: echo ok}]", true),
        ("[{run: echo ok}, {run: echo next}]", true),
        ("[{uses: actions/checkout@v4}]", true),
        ("[{run: echo first}, {uses: actions/checkout@v4}]", false),
        ("[{uses: actions/checkout@v4, with: {path: nested}}]", true),
        ("[{run: echo ok, working-directory: src}]", true),
    ] {
        let source = format!(
            "on: workflow_dispatch\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps: {steps}"
        );
        assert_eq!(
            fixture(&source).unwrap().supports_executor(),
            supported,
            "{steps}"
        );
    }
}

#[test]
fn run_directories_apply_per_step_after_matrix_and_output_expansion() {
    let yaml = r#"on: workflow_dispatch
defaults:
  run:
    working-directory: root
jobs:
  test:
    runs-on: ubuntu-latest
    strategy: {matrix: {dir: [client, server]}}
    defaults:
      run:
        working-directory: packages/${{ matrix.dir }}
    steps:
      - uses: actions/checkout@v4
        with:
          path: packages/${{ matrix.dir }}
      - run: pwd
      - run: pwd
        working-directory: .
      - id: choose
        run: echo dir=build >> "$GITHUB_OUTPUT"
      - run: pwd
        working-directory: ${{ steps.choose.outputs.dir }}
"#;
    let plan = fixture(yaml).unwrap();
    assert!(plan.supports_executor());
    let prepare = |job, index, observed: &Observation| {
        plan.prepare_step(&BTreeMap::new(), job, index, observed)
            .map(|i| i.step.unwrap())
    };
    let mut observed = Observation::default();
    for (job, dir) in ["packages/client", "packages/server"].iter().enumerate() {
        let checkout = prepare(job, 0, &observed).unwrap();
        assert_eq!(checkout["with"]["path"], *dir);
        assert!(checkout.get("working-directory").is_none());
        assert_eq!(
            prepare(job, 1, &observed).unwrap()["working-directory"],
            *dir
        );
        assert_eq!(
            prepare(job, 2, &observed).unwrap()["working-directory"],
            "."
        );
    }
    for path in [
        "build",
        "../temp",
        "a/.GiT",
        "/tmp",
        "a//b",
        "",
        "/tmp/job/workspace-other/foo",
        "/tmp/job/workspace/../lease",
        "/tmp/job/workspace/.git",
        "/tmp/job/workspace//outside",
    ] {
        observed.steps.insert(
            "choose".into(),
            runtime::Step {
                outcome: "success".into(),
                conclusion: "success".into(),
                outputs: [("dir".into(), path.into())].into(),
            },
        );
        match prepare(0, 4, &observed) {
            Ok(step) => assert_eq!(step["working-directory"], "build"),
            Err(error) => {
                assert_ne!(path, "build");
                assert_eq!(error, "invalid working directory");
            }
        }
    }
}

#[test]
fn failed_job_retry_includes_transitive_cleanup_and_keeps_matrix_provenance() {
    let plan = fixture(
        r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    strategy: {fail-fast: false, matrix: {x: [1, 2]}}
    steps: [{run: echo build}]
  publish:
    needs: build
    runs-on: ubuntu-latest
    steps: [{run: echo publish}]
  cleanup:
    needs: publish
    if: always()
    runs-on: ubuntu-latest
    steps: [{run: echo cleanup}]
"#,
    )
    .unwrap();
    let success = Change::Completed(Observation::default());
    let failure = Change::Completed(Observation {
        failed: true,
        ..Default::default()
    });
    let first = [
        (0, success.clone()),
        (1, failure.clone()),
        (3, success.clone()),
    ]
    .into();
    assert_eq!(
        plan.schedule(&first).unwrap(),
        ["success", "failure", "skipped", "success"]
    );
    let selected = plan
        .reuse_other_jobs(&first, 1, Some(&plan.jobs[0].id))
        .unwrap();
    assert_eq!(
        plan.schedule(&selected).unwrap(),
        ["queued", "failure", "blocked", "blocked"]
    );
    assert!(plan.reuse_other_jobs(&first, 1, Some("missing")).is_err());
    assert!(
        plan.reuse_other_jobs(&first, 1, Some(&plan.jobs[2].id))
            .is_err()
    );
    let mut second = plan.reuse_other_jobs(&first, 1, None).unwrap();
    assert_eq!(
        plan.schedule(&second).unwrap(),
        ["success", "queued", "blocked", "blocked"]
    );
    second.extend([(1, failure), (3, success.clone())]);
    let mut third = plan.reuse_other_jobs(&second, 2, None).unwrap();
    assert!(matches!(
        third.get(&0),
        Some(Change::Reused { attempt: 1, .. })
    ));
    third.insert(1, success);
    assert_eq!(
        plan.schedule(&third).unwrap(),
        ["success", "success", "queued", "blocked"]
    );
    assert!(plan.reuse_other_jobs(&third, 3, None).is_err());
}
