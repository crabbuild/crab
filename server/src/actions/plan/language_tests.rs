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
    let unbound = frozen.prepare_step(&BTreeMap::new(), 0, 0, &empty).unwrap();
    assert_eq!(
        unbound.error.as_deref(),
        Some("This step could not start: unresolved environment.")
    );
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
        let result = Outcome {
            failed: false,
            outputs: plan.job_outputs(&BTreeMap::new(), 0, &empty).unwrap(),
        };
        let changes = [(0, Change::Completed(result))].into();
        let download = plan
            .prepare_step(&changes, 1, 0, &empty)
            .unwrap()
            .step
            .unwrap();
        assert_eq!(download["with"]["name"], format!("bundle-{id}-{attempt}"));
        assert_eq!(download["with"]["path"], "/tmp/job/temp/restored");
    }
}

const CHECKS: &str = r#"name: CI
on: [push, pull_request, merge_group]
concurrency:
  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}
  cancel-in-progress: ${{ github.event_name == 'pull_request' }}
jobs:
  build:
    runs-on: ubuntu-latest
    steps: [{run: npm run build}]
  preview:
    if: github.event.action == 'opened' && !startsWith(github.head_ref, 'draft/')
    concurrency: preview-${{ github.head_ref }}
    runs-on: ubuntu-latest
    steps: [{run: npm run preview}]
"#;

fn checks(source: &str, event: &str) -> Result<Plan, Diagnostic> {
    let base = "main".to_owned();
    let event = match event {
        "push" => Event::Push {
            branch: base,
            changed_paths: None,
        },
        "pull_request" => Event::PullRequest {
            base,
            activity: "opened".into(),
            changed_paths: None,
        },
        "merge_group" => Event::MergeGroup { base },
        _ => return fixture(source),
    };
    fixture_event(source, event)
}

// The stored form of a run for this event.
pub(super) fn admitted(event: &str, head: &str) -> crate::cells::actions::Run {
    let id = uuid::Uuid::now_v7();
    let oid = "c".repeat(40);
    let activity = match event {
        "merge_group" => json!({"merge_group": {
            "publication": {"commit": oid, "transaction": "t", "prefix": oid},
            "attempt": {"candidate": id, "request": id, "settings": 1},
            "head_event": id,
        }}),
        _ => json!("opened"),
    };
    let pull = json!({
        "activity": activity, "number": 5, "version": 1,
        "base_ref": "refs/heads/main", "base_oid": oid,
        "head_ref": format!("refs/heads/{head}"), "head_oid": oid,
    });
    let push = json!({"plan": "", "previous": null, "comparison": null});
    let of_pull = matches!(event, "pull_request" | "merge_group");
    serde_json::from_value(json!({
        "key": {"repository": id, "run": id, "attempt": 1},
        "workflow": id, "event": id, "source_transaction": "t",
        "push": (event == "push").then_some(push),
        "pull": of_pull.then_some(pull),
        "full_name": "team/private",
        "path": ".github/workflows/ci.yml", "reference": "refs/heads/main",
        "commit": oid, "owner_epoch": 1, "plan_digest": "",
        "queued_ms": 0, "source_expires_ms": 0, "queue_deadline_ms": 0, "deadline_ms": 0,
    }))
    .unwrap()
}

#[test]
fn a_run_supplies_exactly_the_values_that_planning_defers() {
    for event in ["push", "pull_request", "merge_group", "workflow_dispatch"] {
        let source = CHECKS.replace("[push,", "[push, workflow_dispatch,");
        let mut plan = checks(&source, event).unwrap();
        let known = plan.github.clone();
        plan.bind(&admitted(event, "topic"));
        plan.github.retain(|name, _| !known.contains_key(name));
        let kinds = |values: &Fields| {
            let kind = |v: &Value| (v.is_string(), v.is_i64());
            values
                .iter()
                .map(|(name, value)| (name.clone(), kind(value)))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(&plan.github),
            kinds(&condition::samples(event)),
            "{event}"
        );
    }
}

#[test]
fn only_the_commit_of_the_run_itself_can_be_checked_out() {
    let source = |name: &str| {
        CHECKS.replace(
            "jobs:\n",
            &format!("jobs:\n  own:\n    runs-on: ubuntu-latest\n    steps: [{{uses: actions/checkout@v4, with: {{ref: '${{{{ {name} }}}}'}}}}]\n"),
        )
    };
    for (event, own, other) in [
        ("push", "github.event.after", "github.event.before"),
        (
            "pull_request",
            "github.sha",
            "github.event.pull_request.head.sha",
        ),
        (
            "merge_group",
            "github.ref",
            "github.event.merge_group.base_sha",
        ),
    ] {
        assert!(checks(&source(own), event).is_ok(), "{event}");
        let issue = checks(&source(other), event).err().unwrap();
        assert_eq!(issue.reason, "unsupported checkout input", "{event}");
    }
}

#[test]
fn a_push_names_its_repository_and_the_commit_that_it_replaces() {
    let mut run = admitted("push", "topic");
    for (previous, before) in [
        (None, "0".repeat(40)),
        (Some("d".repeat(40)), "d".repeat(40)),
    ] {
        run.push.as_mut().unwrap().previous = previous;
        let mut plan = checks(CHECKS, "push").unwrap();
        plan.bind(&run);
        let value = |name: &str| plan.github[name].as_str().unwrap();
        assert_eq!(value("event.before"), before);
        assert_eq!(value("event.after"), run.commit);
        assert_eq!(value("event.ref"), "refs/heads/main");
        assert_eq!(value("event.repository.name"), "private");
        assert_eq!(value("event.repository.owner.login"), "team");
    }
}

#[test]
fn groups_and_job_conditions_follow_the_event_of_each_run() {
    let admit = |event, head| {
        let mut plan = checks(CHECKS, event).unwrap();
        plan.bind(&admitted(event, head));
        let admission = plan.admit(&BTreeMap::new()).unwrap();
        let workflow = admission.concurrency.unwrap();
        let preview = admission.job_groups.get(&1).map(|g| g.group.clone());
        let cancel = workflow.cancel_in_progress;
        (admission.states, workflow.group, cancel, preview)
    };
    let (states, workflow, cancel, preview) = admit("pull_request", "Fix/Ünïcode");
    assert_eq!(states, ["queued", "queued"]);
    assert_eq!((workflow.as_str(), cancel), ("ci-5", true));
    assert_eq!(preview.as_deref(), Some("preview-fix/ünïcode"));
    // A skipped job holds no group.
    let (states, .., preview) = admit("pull_request", "draft/x");
    assert_eq!((states, preview), (vec!["queued", "skipped"], None));
    // Other events have no head branch, so the condition sees an empty string.
    let (states, workflow, cancel, _) = admit("push", "");
    assert_eq!(states, ["queued", "skipped"]);
    assert_eq!((workflow.as_str(), cancel), ("ci-refs/heads/main", false));
    let (states, workflow, ..) = admit("merge_group", "topic");
    assert_eq!(states, ["queued", "skipped"]);
    assert_eq!(workflow, "ci-refs/crab/merge-queue/5");
}

#[test]
fn planning_checks_the_type_of_values_that_only_a_run_has() {
    for (from, to, reason) in [
        (
            "${{ github.event_name == 'pull_request' }}",
            "${{ github.head_ref }}",
            "expected boolean cancel-in-progress",
        ),
        (
            "preview-${{ github.head_ref }}",
            "${{ github.workflow }}-${{ github.event.number }}",
            SHARED_GROUP,
        ),
        (
            "!startsWith(github.head_ref, 'draft/')",
            "github.head_ref < 3",
            "ordered comparisons require numbers",
        ),
        (
            "github.event.action ==",
            "github.event.pull_request.title ==",
            "unknown condition variable",
        ),
    ] {
        let source = CHECKS.replace(from, to);
        assert_ne!(source, CHECKS);
        let problem = checks(&source, "pull_request").err().unwrap();
        assert_eq!(problem.reason, reason);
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
        assert_eq!(env["GITHUB_REF_TYPE"], "branch");
        assert_eq!(env["GITHUB_WORKFLOW"], "CI");
        assert_eq!(env["GITHUB_HEAD_REF"], "");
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
        assert_eq!(days, Ok(i64::from(attempt.min(30))));
    }
    for bad in ["-1", "true", "1.5", "'bad'", "''"] {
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
        "jobs: *a",
        "jobs: &a [*a]",
        "jobs: !tag {}",
        "jobs: {}\n---\non: push",
        &format!("x: {}{}", "[".repeat(40), "]".repeat(40)),
    ] {
        assert!(source::parse(invalid, &mut None).is_err(), "{invalid}");
    }
}

#[test]
fn an_alias_repeats_a_value_within_the_limits_of_a_workflow() {
    let source = |jobs: &str| format!("on: workflow_dispatch\njobs:\n{jobs}");
    let job = "runs-on: ubuntu-latest, steps: &steps [{run: echo one}]";
    let plan = fixture(&source(&format!(
        "  a: {{{job}}}\n  b: {{runs-on: ubuntu-latest, steps: *steps, env: &env {{X: 1}}}}\n  c: {{runs-on: ubuntu-latest, steps: *steps, env: *env}}"
    )))
    .unwrap();
    assert_eq!(plan.jobs.len(), 3);
    let step = plan.prepare_step(&BTreeMap::new(), 2, 0, &Observation::default());
    let step = step.unwrap().step.unwrap();
    assert_eq!(
        json!([step["run"], step["env"]]),
        json!(["echo one", {"X": "1"}])
    );

    // A problem in a copy belongs to the line of its original.
    let text = "  a: {runs-on: ubuntu-latest, steps: [{run: x}], env: &env\n    {X: [1]}}\n  b: {runs-on: ubuntu-latest, steps: [{run: x}], env: *env}";
    assert!(fixture(&source(text)).is_err());

    // Ten levels of nine aliases each would be a billion values.
    let mut bomb = "a0: &a0 [x, x, x, x, x, x, x, x, x]\n".to_owned();
    for level in 1..10 {
        let copies = vec![format!("*a{}", level - 1); 9].join(", ");
        bomb.push_str(&format!("a{level}: &a{level} [{copies}]\n"));
    }
    assert_eq!(
        source::parse(&bomb, &mut None).err(),
        Some("too many YAML tokens")
    );
    let mut deep = "a0: &a0 [x]\n".to_owned();
    for level in 1..40 {
        deep.push_str(&format!("a{level}: &a{level} [*a{}]\n", level - 1));
    }
    assert_eq!(
        source::parse(&deep, &mut None).err(),
        Some("workflow YAML exceeds 32 levels")
    );
    let long = format!(
        "a: &a {}\nb: [{}]",
        "x".repeat(32 * 1024),
        vec!["*a"; 100].join(", ")
    );
    assert_eq!(
        source::parse(&long, &mut None).err(),
        Some("too many YAML tokens")
    );
}

#[test]
fn a_list_can_end_at_the_indentation_of_its_key() {
    for end in ["\n", "\r\n", "\r"] {
        let source = [
            "on: workflow_dispatch",
            "jobs:",
            "  a:",
            "    runs-on: ubuntu-latest",
            "    strategy:",
            "      matrix:",
            "        node: [",
            "          22,",
            "        ]",
            "        name: [",
            "        first,",
            "        \"second\"",
            "        ]",
            "    steps:",
            "    - run: |",
            "        [",
            "      ]",
        ]
        .join(end);
        // Only the last line is wrong. Its bracket opens nothing.
        let problem = fixture(&source).err().unwrap();
        assert_eq!(
            (problem.line, &*problem.reason),
            (Some(17), "invalid workflow YAML")
        );
        let source = source.replace(&format!("{end}      ]"), &format!("{end}         ]"));
        let plan = fixture(&source).unwrap();
        let names: Vec<_> = plan
            .jobs
            .iter()
            .map(|job| job.matrix["name"].clone())
            .collect();
        assert_eq!(json!(names), json!(["first", "second"]));
        let step = plan.prepare_step(&BTreeMap::new(), 0, 0, &Observation::default());
        assert_eq!(step.unwrap().step.unwrap()["run"], "[\n ]\n");
    }
}

#[test]
fn a_job_can_replace_the_permissions_of_its_workflow() {
    let plan = |workflow: &str, job: &str| {
        fixture(&format!(
            "on: workflow_dispatch\npermissions: {workflow}\njobs:\n  a:\n    permissions: {job}\n    runs-on: ubuntu-latest\n    steps: [{{run: x}}]"
        ))
    };
    for (workflow, job, read) in [
        ("{}", "{contents: read}", true),
        ("read-all", "{}", false),
        ("{contents: read}", "{issues: read, id-token: none}", false),
        ("{contents: none, actions: read}", "read-all", true),
        (
            "{pull-requests: read, contents: read}",
            "{contents: read}",
            true,
        ),
    ] {
        assert_eq!(
            plan(workflow, job).unwrap().jobs[0].contents_read,
            read,
            "{workflow} {job}"
        );
    }
    for job in [
        "write-all",
        "none-all",
        "{contents: write}",
        "{contents: read, issues: write}",
        "{content: read}",
        "[contents]",
        "read",
    ] {
        assert!(plan("{}", job).is_err(), "{job}");
    }
    let problem = plan("{contents: write}", "{}").err().unwrap();
    assert_eq!(problem.line, Some(2));
    assert!(problem.remediation.contains("GITHUB_TOKEN"));
}

// Prepares a step of a workflow whose jobs do not depend on others.
fn prepared(source: &str, event: &str, step: usize) -> Fields {
    let mut plan = checks(source, event).unwrap();
    plan.bind(&admitted(event, "topic"));
    let step = plan.prepare_step(&BTreeMap::new(), 0, step, &Observation::default());
    step.unwrap().step.unwrap()
}

#[test]
fn values_that_a_run_does_not_have_are_empty_as_on_github() {
    let source = r#"on:
  push:
  workflow_dispatch: {inputs: {debug: {type: boolean}, version: {type: choice, options: [a, b]}}}
  workflow_call: {inputs: {chain: {type: string}}, secrets: {KEY: {required: true}}}
env: {EMPTY: , KEY: "${{ secrets.KEY }}"}
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - if: "!inputs.debug && inputs.chain == '' && vars.REGION == ''"
        env: {TOKEN: "${{ github.token }}", TAG: "${{ github.event.release.tag_name }}"}
        run: echo [${{ inputs.version }}${{ github.event.schedule }}${{ matrix.extra || 'none' }}]
      - {if: vars.DEPLOY, run: echo never}
"#;
    let step = prepared(source, "push", 0);
    assert_eq!(step["run"], "echo [none]");
    assert_eq!(
        json!(step["env"]),
        json!({"EMPTY": "", "KEY": "", "TOKEN": "", "TAG": ""})
    );
    let plan = checks(source, "push").unwrap();
    let unset = ["github.token", "secrets.key", "vars.deploy", "vars.region"];
    assert_eq!(plan.unset(), unset.map(str::to_owned).into());
    let manual = fixture(source).unwrap();
    let step = manual.prepare_step(&BTreeMap::new(), 0, 0, &Observation::default());
    assert_eq!(step.unwrap().step.unwrap()["run"], "echo [none]");
    for (from, to) in [
        ("inputs.chain", "inputs.other"),
        ("github.event.schedule", "github.event.schedules"),
        ("secrets.KEY", "secrets"),
        ("vars.REGION", "vars.REGION.name"),
    ] {
        assert!(checks(&source.replace(from, to), "push").is_err(), "{to}");
    }
}

#[test]
fn a_called_workflow_gets_no_secret_but_its_caller_can_name_some() {
    let call = |secrets: &str| {
        let ci = format!(
            "on: workflow_dispatch\njobs:\n  call:\n    uses: ./.github/workflows/reuse.yml\n    secrets: {secrets}"
        );
        let reuse = "on: {workflow_call: {secrets: {KEY: }}}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps: [{run: \"echo [${{ secrets.KEY }}]\"}]";
        calling(&[("ci", &ci), ("reuse", reuse)])
    };
    for secrets in ["inherit", "{KEY: \"${{ secrets.KEY }}\"}", "{}"] {
        let plan = call(secrets).unwrap();
        let step = plan.prepare_step(&BTreeMap::new(), 0, 0, &Observation::default());
        assert_eq!(step.unwrap().step.unwrap()["run"], "echo []");
    }
    let problem = call("{KEY: public}").err().unwrap();
    assert_eq!(problem.reason, "unsupported value for a secret");
    assert!(call("other").is_err());
}

#[test]
fn only_to_json_takes_a_whole_context() {
    let source = |step: &str| {
        format!(
            "on: {{push: , workflow_dispatch: {{inputs: {{name: {{default: x}}}}}}}}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy: {{matrix: {{node: [22]}}}}\n    steps: [{{run: \"{step}\"}}]"
        )
    };
    let run = |step: &str| {
        let plan = fixture(&source(step)).unwrap();
        let step = plan.prepare_step(&BTreeMap::new(), 0, 0, &Observation::default());
        step.unwrap().step.unwrap()["run"].clone()
    };
    assert_eq!(run("${{ toJSON(inputs) }}"), "{\n  \"name\": \"x\"\n}");
    assert_eq!(run("${{ toJSON(matrix) }}"), "{\n  \"node\": 22\n}");
    assert_eq!(run("${{ toJSON(needs) }}"), "{}");
    assert_eq!(
        prepared(&source("${{ toJSON(inputs) }}"), "push", 0)["run"],
        "{}"
    );
    for bad in ["${{ inputs }}", "x${{ matrix }}", "${{ toJSON(steps) }}"] {
        assert!(fixture(&source(bad)).is_err(), "{bad}");
    }
    let dependent = "on: workflow_dispatch\njobs:\n  a: {runs-on: ubuntu-latest, outputs: {x: \"1\"}, steps: [{run: x}]}\n  b: {needs: a, runs-on: ubuntu-latest, steps: [{run: \"${{ toJSON(needs) }}\"}]}";
    let plan = fixture(dependent).unwrap();
    let outputs = Fields::from_iter([("x".into(), json!("1"))]);
    let changes = [(
        0,
        Change::Completed(Outcome {
            failed: false,
            outputs,
        }),
    )]
    .into();
    let step = plan
        .prepare_step(&changes, 1, 0, &Observation::default())
        .unwrap();
    let needs: Value = serde_json::from_str(step.step.unwrap()["run"].as_str().unwrap()).unwrap();
    assert_eq!(
        needs,
        json!({"a": {"outputs": {"x": "1"}, "result": "success"}})
    );
}

#[test]
fn job_and_step_timeouts_are_preserved_or_rejected_at_their_source() {
    let source = "on: workflow_dispatch\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 150\n    steps:\n      - run: x\n        timeout-minutes: 90";
    let plan = fixture(source).unwrap();
    assert_eq!(plan.jobs[0].timeout_minutes, 150);
    let step = plan.prepare_step(&BTreeMap::new(), 0, 0, &Observation::default());
    assert_eq!(step.unwrap().step.unwrap()["timeout-minutes"], 90);
    let default = fixture(&source.replace("    timeout-minutes: 150\n", "")).unwrap();
    assert_eq!(default.jobs[0].timeout_minutes, 30);
    for bad in ["0", "-1", "soon", "1.5", "151"] {
        for (minutes, line) in [("150", 5), ("90", 8)] {
            let error = fixture(&source.replace(minutes, bad)).err().unwrap();
            assert_eq!(error.line, Some(line), "{bad}");
            assert!(error.remediation.contains("150"));
        }
    }
}

#[test]
fn a_refusal_points_to_the_key_that_is_not_allowed() {
    let source = "on: workflow_dispatch\njobs:\n  a:\n    runs-on: ubuntu-latest\n    container: alpine\n    steps:\n      - run: x\n        background: true";
    let problem = fixture(source).err().unwrap();
    assert_eq!(
        (problem.line, &*problem.reason),
        (Some(5), "unknown or unsupported workflow key")
    );
    let problem = fixture(&source.replace("    container: alpine\n", ""))
        .err()
        .unwrap();
    assert_eq!(problem.line, Some(7));
}

// Plans `ci.yml` beside the workflows that it calls.
fn calling(files: &[(&str, &str)]) -> Result<Plan, Diagnostic> {
    let path = |name: &str| format!(".github/workflows/{name}.yml");
    let discovery = Discovery {
        workflows: files
            .iter()
            .map(|(name, source)| super::super::Workflow {
                path: path(name),
                oid: "a".repeat(40),
                diagnostic: None,
                source: Some((*source).into()),
            })
            .collect(),
        ..Default::default()
    };
    manual(&discovery, &path("ci"), Fields::new(), "refs/heads/main")
}

const CALLER: &str = r#"on: workflow_dispatch
jobs:
  prepare:
    runs-on: ubuntu-latest
    outputs:
      name: ${{ steps.a.outputs.name }}
      count: ${{ steps.a.outputs.count }}
    steps: [{id: a, run: ./prepare}]
  call:
    needs: prepare
    strategy: {matrix: {side: [left, right]}}
    uses: ./.github/workflows/child.yml
    with:
      name: ${{ needs.prepare.outputs.name }}-${{ matrix.side }}
      count: ${{ fromJSON(needs.prepare.outputs.count) }}
      commit: ${{ github.sha }}
"#;
const CHILD: &str = r#"on:
  workflow_call:
    inputs:
      name: {type: string, required: true}
      count: {type: number, required: true}
      commit: {type: string, required: true}
jobs:
  greet:
    if: inputs.count > 1
    runs-on: ubuntu-latest
    steps: [{run: "greet ${{ inputs.name }} ${{ inputs.commit }}"}]
  nested:
    uses: ./.github/workflows/inner.yml
    with: {text: "${{ inputs.name }}!"}
"#;
const INNER: &str = r#"on:
  workflow_call:
    inputs: {text: {type: string, required: true}}
jobs:
  print:
    runs-on: ubuntu-latest
    steps: [{run: "print ${{ inputs.text }}"}]
"#;

#[test]
fn a_called_workflow_receives_the_outputs_of_earlier_jobs() {
    let plan = calling(&[("ci", CALLER), ("child", CHILD), ("inner", INNER)]).unwrap();
    let ids: Vec<_> = plan.jobs.iter().map(|job| job.id.as_str()).collect();
    let [left, right] = ["call[0]", "call[1]"];
    let jobs = [left, right].map(|leg| {
        [
            format!("{leg}/greet[0]"),
            format!("{leg}/nested[0]/print[0]"),
        ]
    });
    assert_eq!(ids[0], "prepare[0]");
    assert_eq!(ids[1..], jobs.concat());
    let states: Vec<_> = plan.jobs.iter().map(|job| job.state.as_str()).collect();
    assert_eq!(
        states,
        ["queued", "blocked", "blocked", "blocked", "blocked"]
    );

    let mut plan: Plan = serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
    let run = admitted("push", "main");
    plan.bind(&run);
    let prepared = |failed: bool, name: &str, count: &str| {
        let outputs = [("name", name), ("count", count)];
        let outputs = outputs.map(|(key, value)| (key.to_owned(), Value::from(value)));
        let outcome = Outcome {
            failed,
            outputs: Fields::from_iter(outputs),
        };
        BTreeMap::from([(0, Change::Completed(outcome))])
    };
    let changes = prepared(false, "crab", "2");
    assert_eq!(
        plan.schedule(&changes).unwrap(),
        ["success", "queued", "queued", "queued", "queued"]
    );
    let command = |job| {
        let step = plan.prepare_step(&changes, job, 0, &Observation::default());
        step.unwrap().step.unwrap()["run"].clone()
    };
    assert_eq!(command(1), format!("greet crab-left {}", run.commit));
    assert_eq!(command(4), "print crab-right!");
    assert_eq!(
        plan.schedule(&prepared(false, "crab", "1")).unwrap(),
        ["success", "skipped", "queued", "skipped", "queued"]
    );
    // A call that does not run never reads outputs that its dependency lacks.
    assert_eq!(
        plan.schedule(&prepared(true, "", "")).unwrap(),
        ["failure", "skipped", "skipped", "skipped", "skipped"]
    );
    // The called workflow declares a number.
    let text = plan.schedule(&prepared(false, "crab", "'2'"));
    assert!(text.is_err());
    let text = plan.schedule(&prepared(false, "crab", r#""2""#));
    assert_eq!(text.unwrap_err(), "invalid workflow input");
}

#[test]
fn a_late_input_cannot_choose_what_planning_must_know() {
    let plan = |job: &str| {
        let child = CHILD.replace("    if: inputs.count > 1\n", job);
        calling(&[("ci", CALLER), ("child", &child), ("inner", INNER)]).map(|_| ())
    };
    assert!(plan("    name: ${{ inputs.name }}\n").is_ok());
    for job in [
        "    timeout-minutes: ${{ inputs.count }}\n",
        "    concurrency: ${{ inputs.name }}\n",
    ] {
        let refused = plan(job).unwrap_err();
        assert_eq!(refused.reason, "expected a known planning value", "{job}");
        assert_eq!(refused.path, ".github/workflows/child.yml");
    }
}

#[test]
fn reusable_workflow_cannot_regain_a_callers_dropped_permission() {
    let caller = "on: workflow_dispatch\npermissions: {}\njobs:\n  test:\n    uses: ./.github/workflows/reuse.yml";
    let child = "on: workflow_call\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps: [{run: echo hello}]";
    let check = |child: &str| calling(&[("ci", caller), ("reuse", child)]);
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
    let groups = saved.admit(&BTreeMap::new()).unwrap().job_groups;
    assert_eq!(groups[&2].group, "report-1-second");
    assert_eq!(
        saved.schedule(&[(0, Change::Cancelled)].into()).unwrap(),
        ["cancelled", "queued", "blocked", "blocked"]
    );
    assert_eq!(
        saved
            .schedule(&[(0, Change::Cancelled), (1, Change::Cancelled)].into())
            .unwrap(),
        ["cancelled", "cancelled", "queued", "blocked"]
    );
    assert_eq!(
        saved
            .schedule(
                &[
                    (0, Change::Cancelled),
                    (1, Change::Cancelled),
                    (2, Change::Cancelled)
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
        linux_ci_tests::CI,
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
            workflows: vec![super::super::Workflow {
                path: path.into(),
                oid: "a".repeat(40),
                diagnostic: None,
                source: Some((*source).into()),
            }],
            ..Default::default()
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
            let matrix = row["matrix"].as_object().unwrap();
            assert!(matrix.len() <= 1, "reference fixtures use one axis at most");
            let axis = matrix.iter().next();
            assert_eq!(
                legs.len(),
                axis.map_or(1, |(_, values)| values.as_array().unwrap().len())
            );
            // GitHub lists logical jobs in source order. The frozen plan sorts
            // the concrete edges, including every shard of each prerequisite.
            let mut dependencies = Vec::new();
            for name in row["needs"].as_array().unwrap() {
                let prefix = format!("{}[", name.as_str().unwrap());
                let before = dependencies.len();
                dependencies.extend(
                    plan.jobs
                        .iter()
                        .filter(|j| j.id.starts_with(&prefix))
                        .map(|j| j.id.as_str()),
                );
                assert!(dependencies.len() > before, "missing prerequisite {name}");
            }
            dependencies.sort_unstable();
            for (ix, leg) in legs.iter().enumerate() {
                assert_eq!(leg.matrix.len(), matrix.len());
                if let Some((key, values)) = axis {
                    assert_eq!(leg.matrix[key], values[ix]);
                }
                assert_eq!(leg.needs, dependencies);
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
    let schedule = |observed: Observation| {
        let outputs = plan.job_outputs(&BTreeMap::new(), 0, &observed)?;
        let result = Outcome {
            failed: observed.failed,
            outputs,
        };
        plan.schedule(&[(0, Change::Completed(result))].into())
    };
    assert_eq!(
        schedule(result.clone()),
        Err("hashFiles could not read every file it needs")
    );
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
    // GitHub evaluates the outputs of a failed job too.
    result.failed = true;
    assert_eq!(schedule(result.clone()).unwrap(), ["failure", "skipped"]);
    result.files = Some([("../escape.lock".into(), [1; 32])].into());
    assert_eq!(schedule(result), Err("invalid workspace path"));
}

// The last step leaves this environment to the outputs, without its own values.
#[test]
fn job_outputs_read_the_environment_of_their_workflow_and_job() {
    let plan = fixture(
        r#"on: workflow_dispatch
env: {REGION: eu, TARGET: all, LEVEL: low}
jobs:
  build:
    runs-on: ubuntu-latest
    env: {TARGET: web, LEVEL: middle}
    outputs: {text: "${{ env.REGION }}/${{ env.TARGET }}/${{ env.LEVEL }}/${{ env.LOCAL }}"}
    steps: [{run: echo build, env: {TARGET: step, LOCAL: step}}]
"#,
    )
    .unwrap();
    let observed = Observation {
        env: [("LEVEL".into(), "high".into())].into(),
        ..Default::default()
    };
    let outputs = plan.job_outputs(&BTreeMap::new(), 0, &observed).unwrap();
    assert_eq!(outputs["text"], "eu/web/high/");
}

#[test]
fn job_outputs_stay_within_the_durable_result() {
    let plan = fixture(
        r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    outputs: {Text: "${{ steps.make.outputs.text }}"}
    steps: [{id: make, run: echo build}]
"#,
    )
    .unwrap();
    let evaluate = |size| {
        let step = runtime::Step {
            outcome: "success".into(),
            conclusion: "success".into(),
            outputs: [("text".into(), "x".repeat(size))].into(),
        };
        let observed = Observation {
            steps: [("make".into(), step)].into(),
            ..Default::default()
        };
        plan.job_outputs(&BTreeMap::new(), 0, &observed)
    };
    assert_eq!(evaluate(2000).unwrap()["text"], "x".repeat(2000));
    assert_eq!(evaluate(2048), Err("job outputs exceed 2 KiB"));
}

#[test]
fn failure_only_stops_the_remaining_matrix_when_required() {
    for (fast, tolerate, expected) in [
        (true, false, ["failure", "cancelled"]),
        (false, false, ["failure", "queued"]),
        (true, true, ["success", "queued"]),
    ] {
        let plan=fixture(&format!("on: workflow_dispatch\njobs:\n  build:\n    runs-on: ubuntu-latest\n    continue-on-error: {tolerate}\n    strategy: {{fail-fast: {fast}, max-parallel: 1, matrix: {{x: [1, 2]}}}}\n    steps: [{{run: echo hi}}]")).unwrap();
        let result = Outcome {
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
        serde_json::to_value(first).unwrap()["file_scope"],
        json!([["", "Cargo.lock"]])
    );
    let mut obs = Observation {
        file_scope: Some([(String::new(), "Cargo.lock".to_owned())].into()),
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
        obs.hash_files(&[Some(json!("/tmp/job/workspace/**/Cargo.lock"))])
            .unwrap(),
        digest
    );
    // An exclusion can only remove files, so it needs no inventory.
    let filtered = [Some(json!("**/Cargo.lock")), Some(json!("!src/**"))];
    assert_eq!(obs.hash_files(&filtered).unwrap(), "");
    assert!(obs.hash_files(&[Some(json!("**/*.lock"))]).is_err());
    assert!(obs.hash_files(&[Some(json!("**"))]).is_err());
}

#[test]
fn a_matching_directory_includes_everything_below_it() {
    let obs = Observation {
        files: Some(
            ["src/a/one", "src/a/two", "src/b/one", "other/a"]
                .map(|path| (path.to_owned(), [1; 32]))
                .into(),
        ),
        ..Default::default()
    };
    let hash = |patterns: &[&str]| {
        let patterns = patterns.iter().map(|p| Some(json!(p))).collect::<Vec<_>>();
        obs.hash_files(&patterns).unwrap()
    };
    assert_eq!(hash(&["src/a"]), hash(&["src/a/**"]));
    assert_eq!(hash(&["src/*"]), hash(&["src/**"]));
    assert_eq!(hash(&["src", "!src/b"]), hash(&["src/a"]));
    assert_ne!(hash(&["src"]), hash(&["src/a"]));
    assert_eq!(hash(&["src/c"]), "");
}

#[test]
fn inventory_covers_nested_expressions_and_falls_back_for_dynamic_patterns() {
    let request = json!({
        "env": {"KEY":"${{ format('{0}', hashFiles('**/*.lock', '!vendor/**')) }}"},
        "run": "echo ${{ hashFiles('a/b.txt') }} ${{ hashFiles('./Cargo.lock') }}",
        "with": {"key": "${{ hashFiles('src/**', 'web/*/package-lock.json') }}"}
    });
    let scope = |start: &str, end: &str| (start.to_owned(), end.to_owned());
    assert_eq!(
        condition::hash_scopes([&request]).unwrap(),
        [
            scope("", ".lock"),
            scope("a/b.txt", ""),
            scope("Cargo.lock", ""),
            scope("src", ""),
            scope("web", "package-lock.json"),
        ]
        .into()
    );
    assert!(condition::hash_scopes([&json!({"if":"hashFiles(env.PATH)"})]).is_none());
    assert_eq!(
        condition::hash_scopes([&json!({"run":"echo"})]),
        Some([].into())
    );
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
    let unread = plan
        .prepare_step(&BTreeMap::new(), 1, 1, &observation)
        .unwrap();
    assert_eq!(
        unread.error.as_deref(),
        Some("This step could not start: hashFiles could not read every file it needs.")
    );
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
    let outputs = plan.job_outputs(&BTreeMap::new(), 1, &observation).unwrap();
    let result = Outcome {
        failed: false,
        outputs,
    };
    let changes = [
        (0, Change::Completed(result.clone())),
        (1, Change::Completed(result)),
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
fn a_step_that_cannot_start_fails_with_its_reason() {
    let plan = fixture(
        r#"on: workflow_dispatch
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - id: make
        run: echo make
      - run: ${{ steps.make.outputs.script }}
        continue-on-error: ${{ github.event_name == 'workflow_dispatch' }}
      - run: echo env
        continue-on-error: true
        env: {KEY: "${{ hashFiles('a.lock') }}"}
      - run: echo if
        continue-on-error: true
        if: hashFiles('a.lock') != ''
      - if: always()
        run: echo cleanup
"#,
    )
    .unwrap();
    let step = runtime::Step {
        outcome: "success".into(),
        conclusion: "success".into(),
        outputs: [("script".into(), " ".into())].into(),
    };
    let mut observed = Observation {
        steps: [("make".into(), step)].into(),
        ..Default::default()
    };
    let prepare = |index, observed: &Observation| {
        plan.prepare_step(&BTreeMap::new(), 0, index, observed)
            .unwrap()
    };
    let unread = "hashFiles could not read every file it needs";
    // GitHub evaluates env, then if. Only a later error can be tolerated.
    for (index, reason, step) in [
        (
            1,
            "invalid expanded step command",
            json!({"continue-on-error": true}),
        ),
        (2, unread, json!({})),
        (3, unread, json!({})),
    ] {
        let refused = prepare(index, &observed);
        let error = format!("This step could not start: {reason}.");
        assert_eq!(refused.error, Some(error));
        assert_eq!(json!(refused.step), step);
    }
    observed.failed = true;
    let cleanup = prepare(4, &observed);
    assert!(cleanup.error.is_none());
    assert_eq!(cleanup.step.unwrap()["run"], "echo cleanup");
}

#[test]
fn a_step_leaves_room_for_the_outcomes_of_later_named_steps() {
    let plan = fixture(
        r#"on: workflow_dispatch
jobs:
  test:
    runs-on: ubuntu-latest
    steps: [{run: echo a}, {id: four, run: echo b}, {run: echo c}, {id: sixsix, run: echo d}]
"#,
    )
    .unwrap();
    let reserve = |index, steps: &[&str]| {
        let step = runtime::Step {
            outcome: "success".into(),
            conclusion: "success".into(),
            outputs: BTreeMap::new(),
        };
        let observed = Observation {
            steps: steps.iter().map(|&id| (id.into(), step.clone())).collect(),
            ..Default::default()
        };
        let prepared = plan.prepare_step(&BTreeMap::new(), 0, index, &observed);
        serde_json::to_value(prepared.unwrap()).unwrap()["reserve"].clone()
    };
    assert_eq!(reserve(0, &[]), 4 + 6 + 2 * 64);
    assert_eq!(reserve(1, &[]), 6 + 64);
    assert_eq!(reserve(3, &["four"]), 0);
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
    let many = |count| format!("[{}]", vec!["{run: echo ok}"; count].join(", "));
    for (steps, supported) in [
        ("[{run: echo ok}]", true),
        (many(MAX_STEPS).as_str(), true),
        (many(MAX_STEPS + 1).as_str(), false),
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
        let prepared = plan
            .prepare_step(&BTreeMap::new(), job, index, observed)
            .unwrap();
        (prepared.step.unwrap(), prepared.error)
    };
    let mut observed = Observation::default();
    for (job, dir) in ["packages/client", "packages/server"].iter().enumerate() {
        let checkout = prepare(job, 0, &observed).0;
        assert_eq!(checkout["with"]["path"], *dir);
        assert!(checkout.get("working-directory").is_none());
        assert_eq!(prepare(job, 1, &observed).0["working-directory"], *dir);
        assert_eq!(prepare(job, 2, &observed).0["working-directory"], ".");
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
        let (step, error) = prepare(0, 4, &observed);
        if path == "build" {
            assert_eq!(step["working-directory"], path);
        } else {
            let reason = "This step could not start: invalid working directory.";
            assert_eq!(error.as_deref(), Some(reason), "{path}");
            assert!(!step.contains_key("run"));
        }
    }
}

#[test]
fn a_failure_or_a_skip_reaches_every_job_after_it() {
    let source = r#"on: workflow_dispatch
jobs:
  build: {runs-on: ubuntu-latest, steps: [{run: echo build}]}
  publish: {needs: build, if: CONDITION, runs-on: ubuntu-latest, steps: [{run: echo publish}]}
  cleanup: {needs: publish, if: failure(), runs-on: ubuntu-latest, steps: [{run: echo cleanup}]}
  report: {needs: publish, if: always(), runs-on: ubuntu-latest, steps: [{run: echo report}]}
  after: {needs: report, runs-on: ubuntu-latest, steps: [{run: echo after}]}
"#;
    let names = ["build", "publish", "cleanup", "report", "after"];
    let check = |condition: &str, ended: &[(&str, bool)], expected: [&str; 5]| {
        let plan = fixture(&source.replace("CONDITION", condition)).unwrap();
        let find = |name: &str| {
            let id = format!("{name}[0]");
            plan.jobs.iter().position(|job| job.id == id).unwrap()
        };
        let changes = ended.iter().map(|&(name, failed)| {
            let outcome = Outcome {
                failed,
                ..Default::default()
            };
            (find(name), Change::Completed(outcome))
        });
        let states = plan.schedule(&changes.collect()).unwrap();
        let states = names.map(|name| states[find(name)]);
        assert_eq!(states, expected, "{condition} {ended:?}");
    };
    let (failed, passed) = (("build", true), ("build", false));
    check(
        "success()",
        &[failed],
        ["failure", "skipped", "queued", "queued", "blocked"],
    );
    check(
        "success()",
        &[failed, ("cleanup", false), ("report", false)],
        ["failure", "skipped", "success", "success", "skipped"],
    );
    check(
        "success()",
        &[passed, ("publish", false)],
        ["success", "success", "skipped", "queued", "blocked"],
    );
    // A constant condition skips a job before the job in front of it ends.
    check(
        "false",
        &[],
        ["queued", "skipped", "blocked", "blocked", "blocked"],
    );
    check(
        "false",
        &[failed],
        ["failure", "skipped", "queued", "queued", "blocked"],
    );
    check(
        "false",
        &[passed, ("report", false)],
        ["success", "skipped", "skipped", "success", "skipped"],
    );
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
    let success = Change::Completed(Outcome::default());
    let failure = Change::Completed(Outcome {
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
