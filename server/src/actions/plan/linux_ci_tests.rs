//! Compare our own Linux CI with recorded GitHub first attempts. No network or shell.
use super::*;
use serde_json::json;

const PATH: &str = ".github/workflows/rust.yml";
pub(super) const CI: &str = include_str!("../../../../.github/workflows/rust.yml");
const GITHUB: &str = include_str!("../../../tests/actions/linux-ci.json");

#[test]
fn linux_ci_plans_with_the_builtin_catalog_on_every_trigger() {
    let events = [
        json!({"event":"workflow_dispatch"}),
        json!({"event":"push","branch":"main"}),
        json!({"event":"pull_request","base":"main","activity":"opened"}),
        json!({"event":"merge_group","base":"main"}),
    ];
    for input in events {
        let event = serde_json::from_value(input.clone()).unwrap();
        let mut plan = fixture_at(PATH, CI, event).unwrap();
        assert!(plan.supports_executor(), "{input}");
        assert!(plan.unset().is_empty(), "{input}");
        assert!(plan.imports.is_empty(), "{input}");
        assert_eq!(plan.jobs.len(), 9, "{input}");
        println!(
            "{input}: {} jobs, plan {}",
            plan.jobs.len(),
            plan.digest().unwrap()
        );
        plan.bind(&language_tests::admitted(
            input["event"].as_str().unwrap(),
            "topic",
        ));
        let admission = plan.admit(&BTreeMap::new()).unwrap();
        assert!(admission.concurrency.unwrap().cancel_in_progress);
        let ready: Vec<_> = plan
            .jobs
            .iter()
            .zip(admission.states)
            .filter(|(_, state)| *state == "queued")
            .map(|(job, _)| job.id.as_str())
            .collect();
        assert_eq!(ready, ["changes[0]"]);
    }
}

#[test]
fn only_hosted_runners_install_chromium_and_both_run_every_shard() {
    let plan = fixture(CI).unwrap();
    let first = plan.jobs.iter().position(|j| j.id == "changes[0]").unwrap();
    let changes = BTreeMap::from([(
        first,
        Change::Completed(Outcome {
            failed: false,
            outputs: Fields::from_iter([("rust".into(), "true".into())]),
        }),
    )]);
    for environment in ["self-hosted", "github-hosted"] {
        let mut observed = Observation::default();
        observed
            .runner
            .insert("environment".into(), environment.into());
        let mut shards = Vec::new();
        for (index, job) in plan.jobs.iter().enumerate() {
            let Some(shard) = job.matrix.get("shard") else {
                continue;
            };
            let prepare = |step| plan.prepare_step(&changes, index, step, &observed).unwrap();
            let mut commands = Vec::new();
            for step in 0..prepare(0).count {
                let prepared = prepare(step);
                assert_eq!(prepared.error, None);
                if let Some(run) = prepared.step.and_then(|mut fields| fields.remove("run")) {
                    commands.push(run.as_str().unwrap().to_owned());
                }
            }
            assert_eq!(
                commands.iter().any(|s| s.contains("install --with-deps")),
                environment == "github-hosted"
            );
            assert!(commands.iter().any(|s| s.contains("chromium.launch()")));
            assert!(commands.contains(&format!(
                "python3 ../../scripts/ci-test.py browser-{shard} npm run test:browser -- --fully-parallel --global-timeout=1560000"
            )));
            shards.push(shard);
        }
        assert_eq!(json!(shards), json!([1, 2, 3, 4]));
    }
}

#[test]
fn expanded_graph_preserves_all_requested_job_deadlines() {
    let (workflow, _) = source::parse(CI, &mut None).unwrap();
    let plan = fixture_at(
        PATH,
        CI,
        Event::WorkflowDispatch {
            inputs: Fields::new(),
        },
    )
    .unwrap();
    assert_eq!(plan.jobs.len(), 9);
    let mut limits = BTreeMap::new();
    let mut slot_minutes = 0;
    for job in &plan.jobs {
        let (id, _) = job.id.split_once('[').unwrap();
        let requested = workflow["jobs"][id]["timeout-minutes"].as_u64().unwrap();
        limits.insert(id, (requested, job.timeout_minutes));
        slot_minutes += job.timeout_minutes;
        let expected = match id {
            "changes" => vec![],
            "status" => plan
                .jobs
                .iter()
                .filter(|j| j.id != job.id)
                .map(|j| j.id.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            _ => vec!["changes[0]"],
        };
        assert_eq!(job.needs, expected, "{}", job.id);
        if id == "repository-ui" {
            assert!(!job.fail_fast);
        }
        println!(
            "{} needs {:?}, requested {requested}m, effective {}m",
            job.id, job.needs, job.timeout_minutes
        );
    }
    assert!(
        slot_minutes <= 6 * 60 - 15,
        "reserve time for slot transitions"
    );
    assert_eq!(
        limits,
        BTreeMap::from([
            ("changes", (5, 5)),
            ("repository-ui", (32, 32)),
            ("rust", (150, 150)),
            ("status", (5, 5)),
            ("vfs", (35, 35)),
            ("web", (20, 20)),
        ])
    );
}

#[test]
fn github_job_selection_and_final_gate_match_recorded_attempts() {
    let evidence: Value = serde_json::from_str(GITHUB).unwrap();
    // The fixture describes GitHub's original workflow. Replay its classifier
    // outputs and conclusions against the current workflow.
    let (workflow, _) = source::parse(CI, &mut None).unwrap();
    let runs = evidence["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 4);
    for run in runs {
        compare_attempt(&workflow["jobs"], run);
    }
}

fn compare_attempt(definitions: &Value, run: &Value) {
    let id = &run["run"];
    let event = match run["event"].as_str().unwrap() {
        "push" => Event::Push {
            branch: "main".into(),
            changed_paths: None,
        },
        "pull_request" => Event::PullRequest {
            base: "main".into(),
            activity: "opened".into(),
            changed_paths: None,
        },
        _ => panic!("unexpected reference event"),
    };
    let plan = fixture_at(PATH, CI, event).unwrap();
    let filter = runtime::Step {
        outcome: "success".into(),
        conclusion: "success".into(),
        outputs: serde_json::from_value(run["replayed_filter"].clone()).unwrap(),
    };
    let mut observation = Observation::default();
    observation.steps.insert("filter".into(), filter);
    let find = |key| plan.jobs.iter().position(|j| j.id == key).unwrap();
    let first = find("changes[0]");
    let status = find("status[0]");
    let outputs = plan
        .job_outputs(&BTreeMap::new(), first, &observation)
        .unwrap();
    let mut changes = BTreeMap::from([(
        first,
        Change::Completed(Outcome {
            failed: false,
            outputs,
        }),
    )]);
    let states = plan.schedule(&changes).unwrap();
    assert_eq!(states[status], "blocked");
    let mut recorded = run["jobs"].as_object().unwrap().clone();
    assert_eq!(
        recorded.remove(definitions["changes"]["name"].as_str().unwrap()),
        Some(json!("success"))
    );
    assert_eq!(
        recorded
            .remove(definitions["status"]["name"].as_str().unwrap())
            .unwrap(),
        run["conclusion"]
    );
    for (i, job) in plan.jobs.iter().enumerate() {
        if i == first || i == status {
            continue;
        }
        let key = job.id.split_once('[').unwrap().0;
        let template = definitions[key]["name"].as_str().unwrap();
        // GitHub reports a single unexpanded display name for a skipped matrix.
        let name = if let Some(shard) = job.matrix.get("shard") {
            template.replace("${{ matrix.shard }}", &shard.to_string())
        } else {
            template.to_owned()
        };
        let conclusion = if run["jobs"][template] == "skipped" {
            recorded.remove(template);
            json!("skipped")
        } else {
            recorded
                .remove(&name)
                .unwrap_or_else(|| panic!("missing {name} in run {id}"))
        };
        let expected = if conclusion == "skipped" {
            "skipped"
        } else {
            "queued"
        };
        assert_eq!(states[i], expected, "run {id}, {name}");
        if key == "web" && conclusion == "success" {
            compare_web_steps(
                &plan,
                &changes,
                i,
                &definitions[key]["steps"],
                &run["skipped_steps"][&name],
            );
        }
        if expected == "queued" {
            assert!(conclusion == "success" || conclusion == "failure");
            changes.insert(
                i,
                Change::Completed(Outcome {
                    failed: conclusion == "failure",
                    ..Outcome::default()
                }),
            );
        }
    }
    assert!(recorded.is_empty(), "unmatched jobs in {id}: {recorded:?}");
    let gate = plan
        .prepare_step(&changes, status, 0, &Observation::default())
        .unwrap();
    assert_eq!(gate.error, None);
    assert_eq!(
        gate.step.as_ref().map(|step| step["run"].as_str().unwrap()),
        (run["conclusion"] == "failure").then_some("exit 1"),
        "run {id}"
    );
    println!(
        "run {id}: {states:?}, status failure step selected = {}",
        gate.step.is_some()
    );
}

fn compare_web_steps(
    plan: &Plan,
    changes: &BTreeMap<usize, Change>,
    index: usize,
    steps: &Value,
    skipped: &Value,
) {
    for (i, step) in steps.as_array().unwrap().iter().enumerate() {
        let prepared = plan
            .prepare_step(changes, index, i, &Observation::default())
            .unwrap();
        assert_eq!(prepared.error, None);
        // The evidence upload was added after the reference runs. It must
        // follow the same content-only condition as the recorded Test step.
        let name = if step["name"] == "Retain test counts" {
            json!("Test")
        } else {
            step["name"].clone()
        };
        let expected_skip = skipped
            .as_array()
            .is_some_and(|names| names.contains(&name));
        assert_eq!(prepared.step.is_none(), expected_skip, "{}", step["name"]);
    }
}

#[test]
fn failed_shard_uploads_its_trace_and_a_selective_rerun_reuses_the_baseline() {
    let mut plan = fixture_at(
        PATH,
        CI,
        Event::PullRequest {
            base: "main".into(),
            activity: "opened".into(),
            changed_paths: None,
        },
    )
    .unwrap();
    let mut run = language_tests::admitted("pull_request", "topic");
    let base = "b".repeat(40);
    run.pull.as_mut().unwrap().base_oid.clone_from(&base);
    plan.bind(&run);
    let job = |id: &str| plan.jobs.iter().position(|j| j.id == id).unwrap();
    let first = job("changes[0]");
    let status = job("status[0]");
    let rust = job("rust[0]");
    let shard = job("repository-ui[1]");
    let mut seen = Observation::default();
    seen.runner
        .insert("temp".into(), runtime::RUNNER_TEMP.into());
    let success = |outputs| runtime::Step {
        outcome: "success".into(),
        conclusion: "success".into(),
        outputs,
    };
    seen.steps.insert(
        "filter".into(),
        success(BTreeMap::from([
            ("rust".into(), "true".into()),
            ("web".into(), "false".into()),
            ("docs".into(), "false".into()),
            ("repo_docs".into(), "true".into()),
        ])),
    );
    let inputs = plan
        .prepare_step(&BTreeMap::new(), first, 2, &seen)
        .unwrap()
        .step
        .unwrap();
    assert_eq!(inputs["env"]["BASE_SHA"], base);
    seen.steps.insert(
        "inputs".into(),
        success(BTreeMap::from([("baseline".into(), base.clone())])),
    );
    let outputs = plan.job_outputs(&BTreeMap::new(), first, &seen).unwrap();
    assert_eq!(outputs["repo_docs"], "true");
    seen.steps.clear();
    let mut changes = BTreeMap::from([(
        first,
        Change::Completed(Outcome {
            failed: false,
            outputs,
        }),
    )]);
    let instruction =
        |changes: &BTreeMap<usize, Change>, index, step, observation: &Observation| {
            plan.prepare_step(changes, index, step, observation)
                .unwrap()
        };
    let gate = |changes: &BTreeMap<usize, Change>| {
        instruction(changes, status, 0, &Observation::default()).step
    };
    let last = instruction(&changes, shard, 0, &seen).count - 1;
    assert!(instruction(&changes, shard, last - 1, &seen).step.is_none());
    seen.failed = true;
    let trace = instruction(&changes, shard, last - 1, &seen).step.unwrap();
    assert_eq!(trace["with"]["name"], "repository-browser-failures-2");
    assert_eq!(trace["with"]["include-hidden-files"], true);
    assert_eq!(trace["with"]["if-no-files-found"], "error");
    assert_eq!(
        trace["with"]["path"],
        "packages/ui/node_modules/.cache/browser-tests"
    );
    assert_eq!(
        instruction(&changes, shard, last, &seen).step.unwrap()["with"]["name"],
        "linux-ci-tests-browser-2"
    );
    changes.insert(
        shard,
        Change::Completed(Outcome {
            failed: true,
            ..Default::default()
        }),
    );
    let states = plan.schedule(&changes).unwrap();
    assert_eq!(states[status], "blocked");
    assert_eq!(states[job("repository-ui[3]")], "queued");
    for (i, state) in states.iter().enumerate() {
        if *state == "queued" {
            changes.insert(i, Change::Completed(Outcome::default()));
        }
    }
    assert_eq!(gate(&changes).unwrap()["run"], "exit 1");
    changes.insert(
        status,
        Change::Completed(Outcome {
            failed: true,
            ..Default::default()
        }),
    );
    let mut replay = plan
        .reuse_other_jobs(&changes, 1, Some("repository-ui[1]"))
        .unwrap();
    assert_eq!(plan.schedule(&replay).unwrap()[shard], "queued");
    assert!(!replay.contains_key(&status));
    replay.insert(shard, Change::Completed(Outcome::default()));
    assert!(gate(&replay).is_none());
    replay.insert(rust, Change::Skipped);
    assert!(gate(&replay).is_some());
    let replay = plan.reuse_other_jobs(&changes, 1, Some("rust[0]")).unwrap();
    let mut seen = Observation::default();
    let steps = instruction(&replay, rust, 0, &seen).count;
    // The baseline check follows the named worker step in the Rust job.
    seen.steps.insert("worker".into(), success(BTreeMap::new()));
    let check = instruction(&replay, rust, steps - 2, &seen).step.unwrap();
    assert_eq!(check["env"]["BASELINE_SHA"], base);
}
