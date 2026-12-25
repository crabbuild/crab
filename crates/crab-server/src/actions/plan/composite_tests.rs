use super::super::{Discovery, manual};
use super::*;
use serde_json::json;

const CI: &str = ".github/workflows/ci.yml";

fn discovery(files: &[(&str, &str)]) -> Discovery {
    let (workflows, actions): (Vec<_>, Vec<_>) = files
        .iter()
        .partition(|(path, _)| path.starts_with(".github/workflows/"));
    Discovery {
        workflows: workflows
            .into_iter()
            .map(|(path, source)| crate::actions::Workflow {
                path: (*path).into(),
                oid: "a".repeat(40),
                diagnostic: None,
                source: Some((*source).into()),
            })
            .collect(),
        actions: actions
            .into_iter()
            .map(|(path, source)| ((*path).into(), (*source).into()))
            .collect(),
        ..Default::default()
    }
}

fn planned(files: &[(&str, &str)]) -> Result<Plan, super::super::Diagnostic> {
    manual(&discovery(files), CI, Fields::new(), "refs/heads/main")
}

// As the server found the shared actions with these names.
fn planned_with(
    workflow: &str,
    shared: &[(&str, Result<Import, &'static str>)],
) -> Result<Plan, super::super::Diagnostic> {
    let mut discovery = discovery(&[(CI, workflow)]);
    let shared = shared.iter().cloned();
    discovery.imports = shared.map(|(uses, found)| (uses.into(), found)).collect();
    manual(&discovery, CI, Fields::new(), "refs/heads/main")
}

fn import(repository: u128, commit: char, source: &str) -> Import {
    Import {
        repository: Uuid::from_u128(repository),
        commit: commit.to_string().repeat(40),
        file: "action.yml".into(),
        source: source.into(),
    }
}

// A workflow whose job has these steps after its checkout.
fn workflow(steps: &str) -> String {
    let steps = steps.replace('\n', "\n      ");
    format!(
        "on: workflow_dispatch\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      {steps}\n"
    )
}

// Prepares the steps of a job as the host does, and reports as the runner does.
struct Job {
    plan: Plan,
    seen: Observation,
    index: usize,
}

impl Job {
    fn new(files: &[(&str, &str)]) -> Self {
        Self::of(planned(files).unwrap())
    }

    fn of(plan: Plan) -> Self {
        assert!(plan.supports_executor());
        let files = plan.sources.iter();
        let files = files.map(|(path, text)| (path.clone(), Sha256::digest(text).into()));
        let seen = Observation {
            files: Some(files.collect()),
            ..Default::default()
        };
        let mut job = Self {
            plan,
            seen,
            index: 0,
        };
        // The checkout.
        job.step(0, &[]);
        job
    }

    // The instruction for the next step, and why outputs could not be passed on.
    fn step(&mut self, exit: i32, outputs: &[(&str, &str)]) -> (Value, Option<&'static str>) {
        let index = self.index;
        let changes = BTreeMap::new();
        let instruction = self
            .plan
            .prepare_step(&changes, 0, index, &self.seen)
            .unwrap();
        // The names of the steps stay on the host.
        let labels = json!(instruction.labels);
        let mut instruction = serde_json::to_value(instruction).unwrap();
        instruction["labels"] = labels;
        if let Some(state) = instruction.get("state") {
            self.seen.failed = state["failed"].as_bool().unwrap();
            self.seen.steps = serde_json::from_value(state["steps"].clone()).unwrap();
            let calls = state.get("calls").cloned().unwrap_or_else(|| json!([]));
            self.seen.calls = serde_json::from_value(calls).unwrap();
        }
        let step = &instruction["step"];
        let failed = exit != 0 || !instruction["error"].is_null();
        let outcome = match (step.is_null(), failed) {
            (true, _) => "skipped",
            (false, true) => "failure",
            (false, false) => "success",
        };
        let tolerated = step["continue-on-error"] == true;
        let conclusion = if tolerated { "success" } else { outcome };
        let result = Step {
            outcome: outcome.into(),
            conclusion: conclusion.into(),
            outputs: outputs
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into()))
                .collect(),
        };
        let (steps, status) = match self.seen.calls.last_mut() {
            Some(call) => (&mut call.steps, &mut call.failed),
            None => (&mut self.seen.steps, &mut self.seen.failed),
        };
        *status |= conclusion == "failure";
        if let Some(id) = instruction["id"].as_str() {
            steps.insert(id.into(), result);
        }
        let (seen, reason) = self.plan.settle(&changes, 0, index, &self.seen).unwrap();
        self.seen = seen;
        self.index += 1;
        (instruction, reason)
    }

    // The commands of all later steps, each of which ends with success.
    fn commands(&mut self) -> Vec<Value> {
        let left = self.plan.layout(&self.document()).unwrap().steps.len() - self.index;
        (0..left)
            .map(|_| self.step(0, &[]).0["step"]["run"].clone())
            .collect()
    }

    fn document(&self) -> Value {
        let doc = source::parse(&self.plan.sources[CI], &mut None).unwrap().0;
        doc["jobs"]["build"].clone()
    }

    fn outcome(&self, id: &str) -> [&str; 2] {
        let step = &self.seen.steps[id];
        [&step.outcome, &step.conclusion]
    }
}

const GREET: &str = r#"name: Greet
description: Says hello
author: Crab
branding: {icon: sun}
inputs:
  name: {description: Who, required: true}
  greeting: {default: "Hello on ${{ github.ref_name }}"}
  count: {}
outputs:
  text: {description: The text, value: "${{ steps.say.outputs.text }}!"}
  level: {value: "${{ env.LEVEL }}"}
runs:
  using: Composite
  steps:
    - id: say
      shell: bash
      env: {TEXT: "${{ inputs.greeting }}, ${{ inputs.NAME }} x${{ inputs.count }}"}
      run: ${{ github.action_path }}/say.sh
    - name: Report
      if: inputs.count == '3'
      shell: sh
      working-directory: ${{ github.action_path }}
      run: echo ${{ env.LEVEL }} ${{ env.LATE }} ${{ env.TEXT }}.
"#;

#[test]
fn an_action_sees_its_inputs_and_passes_on_its_outputs() {
    let caller = r#"on: workflow_dispatch
env: {LEVEL: workflow, BASE: workflow}
jobs:
  build:
    runs-on: ubuntu-latest
    defaults: {run: {shell: sh, working-directory: web}}
    outputs: {text: "${{ steps.greet.outputs.text }}"}
    steps:
      - uses: actions/checkout@v4
      - id: greet
        name: Greet
        uses: ./.github/actions/greet/
        with: {Name: World, count: 3, other: ignored}
        env: {LEVEL: "call-${{ env.BASE }}"}
      - run: echo ${{ steps.greet.outputs.text }} ${{ steps.greet.outputs.level }} ${{ env.LEVEL }}
"#;
    let file = ".github/actions/greet/action.yml";
    let mut job = Job::new(&[(CI, caller), (file, GREET)]);
    let (say, _) = job.step(0, &[("text", "Hello")]);
    assert_eq!(
        say["labels"],
        json!([
            "actions/checkout@v4",
            "Greet / say",
            "Greet / Report",
            "Run shell command"
        ])
    );
    assert_eq!((&say["id"], &say["count"]), (&json!("say"), &json!(4)));
    assert_eq!(
        say["step"],
        json!({
            "id": "say",
            "shell": "bash",
            "run": "/tmp/job/workspace/.github/actions/greet/say.sh",
            "action_path": "/tmp/job/workspace/.github/actions/greet",
            "env": {
                "BASE": "workflow",
                "LEVEL": "call-workflow",
                "TEXT": "Hello on main, World x3",
            },
        })
    );
    // What a step writes to GITHUB_ENV never replaces the env of the call.
    for name in ["LEVEL", "LATE"] {
        job.seen.env.insert(name.into(), "late".into());
    }
    let (report, _) = job.step(0, &[]);
    assert_eq!(report["step"]["run"], "echo call-workflow late .");
    assert_eq!(report["step"]["shell"], "sh");
    let path = ".github/actions/greet";
    assert_eq!(report["step"]["working-directory"], path);
    assert!(job.seen.calls.is_empty());
    let (after, _) = job.step(0, &[]);
    assert_eq!(after["step"]["run"], "echo Hello! call-workflow late");
    assert_eq!(after["step"]["working-directory"], "web");
    assert!(after["step"].get("action_path").is_none());
    let outputs = job.plan.job_outputs(&BTreeMap::new(), 0, &job.seen);
    assert_eq!(outputs.unwrap()["text"], "Hello!");
}

const STATUS: &str = r#"runs:
  using: composite
  steps:
    - {id: first, shell: sh, run: echo first}
    - {shell: sh, run: echo default}
    - {if: failure(), shell: sh, run: "echo failed ${{ job.status }} ${{ steps.first.outcome }}"}
    - {if: always(), shell: sh, run: echo always}
"#;

#[test]
fn the_status_inside_an_action_is_its_own() {
    let steps = |options: &str| {
        workflow(&format!(
            "- {{id: call, uses: ./status, {options}}}\n- run: echo next\n- {{if: failure(), run: echo cleanup}}"
        ))
    };
    let run = |options: &str, exit: i32| {
        let mut job = Job::new(&[(CI, &steps(options)), ("status/action.yaml", STATUS)]);
        let mut commands = vec![job.step(exit, &[]).0["step"]["run"].clone()];
        commands.extend(job.commands());
        let commands = commands
            .iter()
            .map(|c| c.as_str().unwrap_or("-").to_owned());
        let outcome = job.outcome("call").map(str::to_owned);
        (commands.collect::<Vec<_>>(), outcome, job.seen.failed)
    };
    let owned = |list: [&str; 2]| list.map(str::to_owned);
    assert_eq!(
        run("name: Call", 0),
        (
            [
                "echo first",
                "echo default",
                "-",
                "echo always",
                "echo next",
                "-"
            ]
            .map(str::to_owned)
            .to_vec(),
            owned(["success", "success"]),
            false
        )
    );
    // The job still counts as successful while the action cleans up.
    let failed = "echo failed success failure";
    assert_eq!(
        run("name: Call", 1),
        (
            [
                "echo first",
                "-",
                failed,
                "echo always",
                "-",
                "echo cleanup"
            ]
            .map(str::to_owned)
            .to_vec(),
            owned(["failure", "failure"]),
            true
        )
    );
    assert_eq!(
        run("continue-on-error: true", 1),
        (
            ["echo first", "-", failed, "echo always", "echo next", "-"]
                .map(str::to_owned)
                .to_vec(),
            owned(["failure", "success"]),
            false
        )
    );
    // Not even always() runs a step of an action that was skipped.
    assert_eq!(
        run("if: github.ref_name == 'other'", 0),
        (
            ["-", "-", "-", "-", "echo next", "-"]
                .map(str::to_owned)
                .to_vec(),
            owned(["skipped", "skipped"]),
            false
        )
    );
}

#[test]
fn a_failed_job_does_not_fail_the_steps_of_a_cleanup_action() {
    let steps = "- run: exit 1\n- {if: always(), uses: ./status}";
    let mut job = Job::new(&[(CI, &workflow(steps)), ("status/action.yml", STATUS)]);
    job.step(1, &[]);
    let commands = job.commands();
    let expected = json!(["echo first", "echo default", null, "echo always"]);
    assert_eq!(json!(commands), expected);
    assert!(job.seen.failed);
}

#[test]
fn nested_actions_keep_their_steps_and_inputs_apart() {
    let outer = r#"inputs: {who: {default: nobody}}
outputs: {all: {value: "${{ steps.a.outputs.x }}-${{ steps.b.outputs.x }}"}}
runs:
  using: composite
  steps:
    - {id: a, shell: sh, run: "echo outer ${{ inputs.who }}"}
    - {id: b, uses: ./inner, with: {who: "${{ steps.a.outputs.x }}"}}
    - {shell: sh, run: "echo ${{ steps.b.outputs.x }} ${{ inputs.who }} ${{ github.action_path }}"}
"#;
    let inner = r#"inputs: {who: {}, twice: {default: "${{ runner.os }}"}}
outputs: {x: {value: "<${{ steps.a.outputs.x }}>"}}
runs:
  using: composite
  steps:
    - {id: a, shell: sh, run: "echo inner ${{ inputs.who }} ${{ inputs.twice }}"}
"#;
    let steps = "- {id: a, run: echo job}\n- {id: b, uses: ./outer, with: {who: me}}\n- run: echo ${{ steps.a.outputs.x }} ${{ steps.b.outputs.all }}";
    let mut job = Job::new(&[
        (CI, &workflow(steps)),
        ("outer/action.yml", outer),
        ("inner/action.yml", inner),
    ]);
    job.seen.runner.insert("os".into(), "Linux".into());
    let mut commands = Vec::new();
    for outputs in [&[("x", "1")][..], &[("x", "2")], &[("x", "3")], &[], &[]] {
        let (instruction, reason) = job.step(0, outputs);
        assert_eq!(reason, None);
        commands.push(instruction["step"]["run"].clone());
        if commands.len() == 3 {
            assert_eq!(instruction["labels"][3], "./outer / ./inner / a");
        }
    }
    let expected = json!([
        "echo job",
        "echo outer me",
        "echo inner 2 Linux",
        "echo <3> me /tmp/job/workspace/outer",
        "echo 1 2-<3>",
    ]);
    assert_eq!(json!(commands), expected);
}

#[test]
fn an_action_runs_only_as_it_was_planned() {
    let steps = "- {id: call, uses: ./status, continue-on-error: true}\n- run: echo next";
    let files: &[(&str, &str)] = &[(CI, &workflow(steps)), ("status/action.yml", STATUS)];
    let changed = [("status/action.yml".to_owned(), [1; 32])];
    for (files_seen, reason) in [
        (None, "its file could not be read"),
        (Some([].into()), "its file is missing in the workspace"),
        (
            Some(changed.into()),
            "its file has changed since the checkout",
        ),
    ] {
        let mut job = Job::new(files);
        job.seen.files = files_seen;
        let (first, _) = job.step(0, &[]);
        assert_eq!(
            first["error"],
            format!("This action could not start: {reason}.")
        );
        assert_eq!(first["step"], json!({}));
        let rest = job.commands();
        assert_eq!(json!(rest), json!([null, null, null, "echo next"]));
        assert_eq!(job.outcome("call"), ["failure", "success"]);
    }
    // The runner must look at the file right before the action starts.
    let plan = planned(files).unwrap();
    let checkout = plan
        .prepare_step(&BTreeMap::new(), 0, 0, &Observation::default())
        .unwrap();
    let checkout = serde_json::to_value(checkout).unwrap();
    assert_eq!(checkout["file_scope"], json!([["status/action.yml", ""]]));
}

#[test]
fn what_an_action_receives_and_returns_stays_within_the_state_of_the_job() {
    let echo = r#"inputs: {text: {}}
outputs: {text: {value: "${{ inputs.text }}${{ steps.a.outputs.x }}"}, copy: {value: "${{ steps.a.outputs.x }}"}}
runs: {using: composite, steps: [{id: a, shell: sh, run: echo a}, {if: always(), shell: sh, run: echo b}]}
"#;
    let steps = "- {id: big, run: echo big}\n- {id: call, uses: ./echo, with: {text: \"${{ steps.big.outputs.x }}\"}}\n- {if: always(), run: \"echo ${{ steps.call.outcome }}[${{ steps.call.outputs.text }}]\"}";
    let files: &[(&str, &str)] = &[(CI, &workflow(steps)), ("echo/action.yml", echo)];
    // A value that fits in one place does not fit in two.
    let mut job = Job::new(files);
    job.step(0, &[("x", &"x".repeat(9000))]);
    let (first, _) = job.step(0, &[]);
    assert_eq!(
        first["error"],
        "This action could not start: its inputs and environment exceed 16 KiB."
    );
    assert_eq!(json!(job.commands()), json!([null, "echo failure[]"]));

    let mut job = Job::new(files);
    job.step(0, &[("x", "")]);
    job.step(0, &[("x", &"x".repeat(4000))]);
    let (_, reason) = job.step(0, &[]);
    assert_eq!(reason, None);
    let (last, _) = job.step(0, &[]);
    let expected = format!("echo success[{}]", "x".repeat(4000));
    assert_eq!(last["step"]["run"], expected);

    let mut job = Job::new(files);
    job.step(0, &[("x", "")]);
    job.step(0, &[("x", &"x".repeat(9000))]);
    let (_, reason) = job.step(0, &[]);
    assert_eq!(reason, Some("the outputs of its steps exceed 16 KiB"));
    assert_eq!(json!(job.commands()), json!(["echo failure[]"]));
}

#[test]
fn an_action_belongs_to_the_approved_plan() {
    let steps = workflow("- uses: ./status");
    let action = "status/action.yml";
    let plan = planned(&[(CI, &steps), (action, STATUS)]).unwrap();
    let changed = STATUS.replace("echo first", "echo other");
    let other = planned(&[(CI, &steps), (action, &changed)]).unwrap();
    assert_ne!(plan.digest().unwrap(), other.digest().unwrap());
    let trusted = |files: &[(&str, &str)]| plan.matches_definitions(&discovery(files));
    assert!(trusted(&[(CI, &steps), (action, STATUS)]));
    assert!(!trusted(&[(CI, &steps), (action, &changed)]));
    // The first name wins, so a new file can replace an action.
    assert!(!trusted(&[(CI, &steps), ("status/action.yaml", STATUS)]));
    let encoded = serde_json::to_vec(&plan).unwrap();
    let restored: Plan = serde_json::from_slice(&encoded).unwrap();
    assert!(restored.supports_executor());
    assert_eq!(restored.digest().unwrap(), plan.digest().unwrap());
}

#[test]
fn planning_names_the_file_and_line_of_a_problem_in_an_action() {
    let action = |steps: &str| format!("runs:\n  using: composite\n  steps:\n    {steps}\n");
    let caller = |step: &str| workflow(&format!("- {step}"));
    let local = "uses: ./a";
    let refused = |workflow: String, action: String| {
        let files: &[(&str, &str)] = &[(CI, &workflow), ("a/action.yml", &action)];
        let problem = planned(files).err().unwrap();
        (problem.path, problem.line, problem.reason.into_owned())
    };
    let inside = |line, reason: &str| ("a/action.yml".to_owned(), Some(line), reason.to_owned());
    for (steps, line, reason) in [
        ("- run: echo", 4, "missing shell"),
        ("- {run: echo, shell: pwsh}", 4, "unsupported shell"),
        (
            "- {run: echo, shell: sh, timeout-minutes: 1}",
            4,
            "unknown or unsupported workflow key",
        ),
        (
            "- uses: actions/checkout@v4",
            4,
            "unsupported checkout in a composite action",
        ),
        ("- uses: ./a", 4, "recursive or excessive action calls"),
        ("- uses: ./missing", 4, "unavailable action file"),
        (
            "- {run: \"echo ${{ jobs.other.result }}\", shell: sh}",
            4,
            "unsupported condition or undeclared dependency",
        ),
        (
            "- {run: \"echo ${{ inputs.unknown }}\", shell: sh}",
            4,
            "unknown condition variable",
        ),
    ] {
        assert_eq!(
            refused(caller(local), action(steps)),
            inside(line, reason),
            "{steps}"
        );
    }
    let step = "- {run: echo, shell: sh}";
    for (action, line, reason) in [
        (
            "runs: {using: docker, image: Dockerfile}".into(),
            1,
            "unsupported kind of action",
        ),
        ("name: none".into(), 1, "unsupported kind of action"),
        (
            "runs: {using: node20, main: ../../index.js}".into(),
            1,
            "invalid program of an action",
        ),
        (
            "runs:\n  using: node24\n  main: a.js\n  post: b.js\n  post-if: jobs.a.result".into(),
            5,
            "unsupported condition or undeclared dependency",
        ),
        (
            format!("inputs: {{'a b': {{}}}}\n{}", action(step)),
            1,
            "invalid input of an action",
        ),
        (
            format!("{}outputs: {{x: {{}}}}\n", action(step)),
            5,
            "invalid output of a composite action",
        ),
    ] {
        assert_eq!(refused(caller(local), action), inside(line, reason));
    }
    let at_call = |reason: &str| (CI.to_owned(), Some(7), reason.to_owned());
    for (step, reason) in [
        ("uses: ./b", "unavailable action file"),
        ("uses: ./../a", "expected a pinned action"),
        (
            "{uses: ./a, timeout-minutes: 5}",
            "unsupported timeout for a composite action",
        ),
        ("{uses: ./a, shell: sh}", "invalid run or uses step"),
    ] {
        assert_eq!(
            refused(caller(step), action("- {run: echo, shell: sh}")),
            at_call(reason),
            "{step}"
        );
    }
    // Without the commit there is no file to run.
    let bare = workflow("- uses: ./a").replace("- uses: actions/checkout@v4", "- run: echo");
    let reason = "a local action needs the commit in the workspace";
    assert_eq!(refused(bare, action(step)), at_call(reason));
}

#[test]
fn a_condition_can_skip_a_step_with_the_shell_of_another_system() {
    let step =
        |system: &str| format!("- {{if: \"runner.os == '{system}'\", shell: pwsh, run: dir}}");
    let steps = workflow(&[step("Windows"), step("Linux")].join("\n"));
    let mut job = Job::new(&[(CI, &steps)]);
    job.seen.runner.insert("os".into(), "Linux".into());
    assert!(job.step(0, &[]).0["step"].is_null());
    let error = "This step could not start: unsupported shell.";
    assert_eq!(job.step(1, &[]).0["error"], error);
}

#[test]
fn a_job_counts_the_steps_of_its_actions() {
    let five = format!(
        "runs: {{using: composite, steps: [{}]}}",
        ["{run: echo, shell: sh}"; 5].join(",")
    );
    let plan = |calls: usize| {
        let steps = workflow(&["- uses: ./five"; 13][..calls].join("\n"));
        planned(&[(CI, &steps), ("five/action.yml", &five)])
    };
    assert!(plan(9).unwrap().supports_executor());
    assert!(!plan(10).unwrap().supports_executor());
    assert_eq!(plan(13).err().unwrap().reason, "invalid step count");
}

#[test]
fn only_local_paths_name_an_action() {
    for (uses, folder) in [
        ("./", Some("")),
        ("./.", Some("")),
        ("./a/./b/", Some("a/b")),
        ("./.github/workflows/x.yml", Some(".github/workflows/x.yml")),
        ("./../a", None),
        ("./.git/a", None),
        ("a/b@v1", None),
        ("docker://a", None),
    ] {
        assert_eq!(target(uses).as_deref(), folder, "{uses}");
    }
    assert_eq!(files(""), ["action.yml", "action.yaml"]);
    assert_eq!(files("a/b"), ["a/b/action.yml", "a/b/action.yaml"]);
    let source = r#"jobs:
  call: {uses: ./.github/workflows/x.yml}
  build: {steps: [{uses: actions/checkout@v4}, {uses: ./a}, {run: echo ./b}]}
  other: {uses: acme/flows/.github/workflows/x.yml@v1, steps: [{uses: acme/lint@v1}]}
runs: {steps: [{uses: ./c/}, {uses: acme/tools/setup@main}]}
"#;
    let (local, shared) = uses(source);
    assert_eq!(Vec::from_iter(local), [".github/workflows/x.yml", "a", "c"]);
    assert_eq!(
        Vec::from_iter(shared),
        ["acme/lint@v1", "acme/tools/setup@main"]
    );
    assert_eq!(uses("jobs: [./a"), Default::default());
}

#[test]
fn a_shared_action_names_a_repository_and_a_revision() {
    let shared = |owner, name, folder: &str, revision| {
        Some(Shared {
            owner,
            name,
            folder: folder.into(),
            revision,
        })
    };
    for (uses, expected) in [
        ("acme/lint@v1", shared("acme", "lint", "", "v1")),
        (
            "Swatinem/rust-cache@v2.7",
            shared("Swatinem", "rust-cache", "", "v2.7"),
        ),
        (
            "acme/tools//setup/@releases/v1",
            shared("acme", "tools", "setup", "releases/v1"),
        ),
        // Nothing replaces what the server implements, whatever the revision.
        ("actions/checkout@v4", None),
        ("actions/cache/save@unknown", None),
        (
            "actions/setup-python@v5",
            shared("actions", "setup-python", "", "v5"),
        ),
        ("acme/lint", None),
        ("acme/lint@", None),
        ("acme/lint@v1@v2", None),
        ("acme@v1", None),
        ("acme/lint/../x@v1", None),
        ("acme/l nt@v1", None),
        ("docker://acme/lint@sha256:1", None),
        ("./acme/lint@v1", None),
        ("../acme/lint@v1", None),
    ] {
        assert_eq!(Shared::parse(uses), expected, "{uses}");
    }
}

#[test]
fn a_shared_action_runs_from_the_folder_of_its_commit() {
    let tools = r#"inputs: {who: {default: nobody}}
outputs: {text: {value: "${{ steps.lint.outputs.text }}"}}
runs:
  using: composite
  steps:
    - {shell: sh, working-directory: "${{ github.action_path }}/bin", run: "echo ${{ inputs.who }}"}
    - {id: lint, uses: acme/lint@v1, with: {path: "${{ github.action_path }}"}}
"#;
    let lint = r#"inputs: {path: {}}
outputs: {text: {value: "${{ steps.a.outputs.x }}"}}
runs: {using: composite, steps: [{id: a, shell: bash, run: "lint ${{ inputs.path }}"}]}
"#;
    let steps = "- {id: tools, uses: acme/tools/setup@main, with: {who: me}}
- run: echo ${{ steps.tools.outputs.text }}";
    // Neither the job nor a shared action needs the commit in the workspace.
    let workflow = workflow(steps).replace("- uses: actions/checkout@v4", "- run: echo first");
    let shared = [
        (
            "acme/tools/setup@main",
            Ok(Import {
                file: "setup/action.yaml".into(),
                ..import(1, 'a', tools)
            }),
        ),
        ("acme/lint@v1", Ok(import(2, 'b', lint))),
    ];
    let plan = planned_with(&workflow, &shared).unwrap();
    let first = plan
        .prepare_step(&BTreeMap::new(), 0, 0, &Observation::default())
        .unwrap();
    let commits = ['a', 'b'].map(|c| c.to_string().repeat(40));
    assert_eq!(
        first.actions,
        BTreeMap::from([
            (commits[0].clone(), Uuid::from_u128(1)),
            (commits[1].clone(), Uuid::from_u128(2)),
        ])
    );
    // No file of the workspace decides about a shared action.
    let first = serde_json::to_value(first).unwrap();
    assert_eq!(first["file_scope"], json!([]));
    assert_eq!(first.get("actions"), None);

    let mut job = Job::of(plan);
    job.seen.files = None;
    let folders = commits.map(|commit| format!("/tmp/job/actions/{commit}"));
    let setup = format!("{}/setup", folders[0]);
    let (greet, _) = job.step(0, &[]);
    assert_eq!(greet["step"]["run"], "echo me");
    assert_eq!(greet["step"]["action_path"], setup);
    assert_eq!(greet["step"]["working-directory"], format!("{setup}/bin"));
    let (lint, _) = job.step(0, &[("x", "clean")]);
    assert_eq!(lint["step"]["run"], format!("lint {setup}"));
    assert_eq!(lint["step"]["action_path"], folders[1]);
    assert_eq!(
        lint["labels"][2],
        "acme/tools/setup@main / acme/lint@v1 / a"
    );
    assert_eq!(job.step(0, &[]).0["step"]["run"], "echo clean");
}

#[test]
fn the_plan_holds_what_a_shared_action_meant() {
    let workflow = workflow("- uses: acme/lint@v1");
    let lint = "runs: {using: composite, steps: [{shell: sh, run: echo lint}]}";
    let plan = |import: Import| planned_with(&workflow, &[("acme/lint@v1", Ok(import))]).unwrap();
    let first = plan(import(1, 'a', lint));
    let digest = first.digest().unwrap();
    // A tag that moved, another repository of that name and another text each
    // need a new approval.
    for other in [
        import(1, 'b', lint),
        import(2, 'a', lint),
        import(1, 'a', &lint.replace("echo lint", "echo other")),
    ] {
        assert_ne!(plan(other).digest().unwrap(), digest);
    }
    let encoded = serde_json::to_vec(&first).unwrap();
    let restored: Plan = serde_json::from_slice(&encoded).unwrap();
    assert!(restored.supports_executor());
    assert_eq!(restored.digest().unwrap(), digest);
    // The trusted definitions of a branch name the same action.
    assert!(first.matches_definitions(&discovery(&[(CI, &workflow)])));
    // A plan without shared actions keeps its form.
    let plain = planned(&[(
        CI,
        "on: workflow_dispatch\njobs: {a: {runs-on: ubuntu-latest, steps: [{run: echo}]}}",
    )]);
    let plain = serde_json::to_value(plain.unwrap()).unwrap();
    assert_eq!(plain.get("imports"), None);
}

#[test]
fn planning_names_the_problem_of_a_shared_action() {
    let caller = |uses: &str| workflow(&format!("- uses: {uses}"));
    let action = |step: &str| format!("runs:\n  using: composite\n  steps:\n    - {step}\n");
    let refused = |uses: &str, shared: &[(&str, Result<Import, &'static str>)]| {
        let problem = planned_with(&caller(uses), shared).err().unwrap();
        (problem.path, problem.line, problem.reason.into_owned())
    };
    let at_call = |reason: &str| (CI.to_owned(), Some(7), reason.to_owned());
    let missing = "unavailable action repository";
    assert_eq!(refused("acme/lint@v1", &[]), at_call(missing));
    for reason in [
        missing,
        "unavailable action revision",
        "unavailable action file",
    ] {
        let found = [("acme/lint@v1", Err(reason))];
        assert_eq!(refused("acme/lint@v1", &found), at_call(reason));
    }
    // Inside the action, the diagnostic names its file and line.
    for (step, reason) in [
        ("run: echo", "missing shell"),
        ("uses: ./other", "a shared action cannot use a local one"),
        ("uses: acme/lint@v1", "recursive or excessive action calls"),
        ("uses: acme/other@v1", missing),
        (
            "uses: actions/checkout@v4",
            "unsupported checkout in a composite action",
        ),
        ("uses: docker://alpine", "expected a pinned action"),
    ] {
        let found = [("acme/lint@v1", Ok(import(1, 'a', &action(step))))];
        let inside = ("acme/lint/action.yml@v1".into(), Some(4), reason.to_owned());
        assert_eq!(refused("acme/lint@v1", &found), inside, "{step}");
    }
    let pre = "runs: {using: node20, pre: index.js, main: index.js}";
    let found = [("acme/lint@v1", Ok(import(1, 'a', pre)))];
    let reason = "unsupported pre phase of an action".to_owned();
    assert_eq!(
        refused("acme/lint@v1", &found),
        ("acme/lint/action.yml@v1".into(), Some(1), reason)
    );
}

const CACHE: &str = r#"inputs:
  key: {default: none}
  token: {default: "${{ github.server_url == 'https://github.com' && github.token || '' }}"}
runs: {using: node24, main: dist/main.js, post: ../lib/post.js, post-if: "success() || env.KEEP == 'yes'"}
"#;

#[test]
fn javascript_actions_run_and_then_clean_up_in_reverse_order() {
    let mut discovery = discovery(&[
        (
            CI,
            &workflow(
                r#"- {id: cache, uses: ./tools/cache, with: {KEY: "${{ github.event_name }}", extra: 1}, env: {MODE: fast}, timeout-minutes: 3}
- uses: acme/tag@v1
- run: echo "${{ steps.cache.outputs.hit }}""#,
            ),
        ),
        ("tools/cache/action.yml", CACHE),
    ]);
    let tag = "runs: {using: node20, main: tag.js, post: tag.js}";
    let tag = Ok(import(1, 'a', tag));
    discovery.imports.insert("acme/tag@v1".into(), tag);
    let plan = || manual(&discovery, CI, Fields::new(), "refs/heads/main").unwrap();
    let mut job = Job::of(plan());
    let (cache, _) = job.step(0, &[("hit", "yes")]);
    assert_eq!(cache["count"], 6);
    assert_eq!(
        cache["step"]["with"],
        json!({"key": "workflow_dispatch", "token": "", "extra": "1"})
    );
    assert_eq!(cache["step"]["timeout-minutes"], 3);
    assert_eq!(
        cache["step"]["program"],
        json!({"node": 24, "file": "/tmp/job/workspace/tools/cache/dist/main.js", "env": ["MODE"]})
    );
    let labels = [
        "actions/checkout@v4",
        "./tools/cache",
        "acme/tag@v1",
        "Run shell command",
        "Post acme/tag@v1",
        "Post ./tools/cache",
    ];
    assert_eq!(cache["labels"], json!(labels));
    let file = format!("/tmp/job/actions/{}/tag.js", "a".repeat(40));
    let main = json!({"node": 20, "file": file, "env": []});
    assert_eq!(job.step(0, &[]).0["step"]["program"], main);
    assert_eq!(job.step(1, &[]).0["step"]["run"], "echo \"yes\"");
    // Without a condition, an action cleans up also after a failure.
    let (post, _) = job.step(0, &[]);
    let main = json!({"node": 20, "file": file, "main": 2});
    assert_eq!(post["step"]["program"], main);
    let kept = job.seen.clone();
    assert!(job.step(0, &[]).0["step"].is_null());
    // The end of the job sees what its steps left in the environment.
    (job.seen, job.index) = (kept, 5);
    job.seen.env.insert("KEEP".into(), "yes".into());
    let (post, _) = job.step(0, &[]);
    assert_eq!(
        post["step"]["program"],
        json!({"node": 24, "file": "/tmp/job/workspace/tools/lib/post.js", "main": 1})
    );
}

#[test]
fn a_javascript_action_reports_to_the_composite_action_around_it() {
    let setup = r#"inputs: {level: {default: high}}
outputs: {found: {value: "${{ steps.scan.outputs.found }}"}}
runs:
  using: composite
  steps:
    - {id: scan, uses: ./scan, with: {depth: "${{ inputs.level }}"}, env: {DEPTH: 1}}
"#;
    let scan = "inputs: {depth: {}}\nruns: {using: node20, main: a.js, post: b.js}";
    let steps = workflow(
        r#"- {id: setup, uses: ./setup, env: {TEAM: blue}}
- run: echo "${{ steps.setup.outputs.found }}""#,
    );
    let mut job = Job::new(&[
        (CI, &steps),
        ("setup/action.yml", setup),
        ("scan/action.yml", scan),
    ]);
    let (scan, _) = job.step(0, &[("found", "3")]);
    assert_eq!(scan["step"]["with"], json!({"depth": "high"}));
    assert_eq!(scan["step"]["program"]["env"], json!(["DEPTH", "TEAM"]));
    assert_eq!(scan["step"]["env"]["TEAM"], "blue");
    assert_eq!(job.step(0, &[]).0["step"]["run"], "echo \"3\"");
    // The action around it has ended long before.
    let (post, _) = job.step(0, &[]);
    assert_eq!(post["labels"][3], "Post ./setup / ./scan");
    assert_eq!(post["step"]["program"]["main"], 1);
    assert_eq!(post["step"]["env"], json!({}));
}

#[test]
fn a_local_javascript_action_runs_only_as_it_was_planned() {
    let files: &[(&str, &str)] = &[
        (CI, &workflow("- run: echo\n- uses: ./tools/cache")),
        ("tools/cache/action.yml", CACHE),
    ];
    let file = "tools/cache/action.yml".to_owned();
    let mut job = Job::new(files);
    // The step before the action reports the file.
    let scope = job.step(0, &[]).0["file_scope"].clone();
    assert_eq!(scope, json!([[file, ""]]));
    let seen = job.seen.clone();
    let mut error = |files: Option<BTreeMap<String, [u8; 32]>>| {
        job.seen = seen.clone();
        job.seen.files = files;
        job.index = 2;
        job.step(1, &[]).0["error"].clone()
    };
    let known = seen.files.clone().unwrap();
    let changed = known.keys().map(|name| (name.clone(), [0; 32])).collect();
    assert_eq!(error(Some(known)), Value::Null);
    for (files, reason) in [
        (Some(changed), "its file has changed since the checkout"),
        (
            Some(BTreeMap::new()),
            "its file is missing in the workspace",
        ),
        (None, "its file could not be read"),
    ] {
        let expected = format!("This action could not start: {reason}.");
        assert_eq!(error(files), expected);
    }
}
