#!/usr/bin/env python3
"""Trial: drive the unchanged section 4 workflow through a real server.

push -> check, pull request with a failing test -> blocked merge, fix -> merge -> push run.
"""
import argparse, json, os, shutil, tempfile, time, uuid
from pathlib import Path

from trial import HERE, Trial, idle_networks, inventory, say, tidy, verified_starts


def qualify(trial):
    args, root = trial.args, trial.root
    containers, networks, volumes = inventory()
    assert not containers, "the Docker daemon must be idle"
    since = int(time.time())
    receipt = json.loads(args.receipt.read_text())
    trial.configure()
    runtime = json.loads(trial.server("cells", "runtime"))
    assert runtime["build"]["source_revision"] == args.source, runtime["build"]
    trial.server("repository", "create", "--owner", "team", "--name", "project", "--prefix", "team/project")
    shutil.copytree(HERE / args.project, root / "src")
    trial.git("init", "--initial-branch=main", "--object-format=sha1", ".")
    with trial.serve():
        # The packaged entry point prepares accounts the same way.
        trial.server("cells", "initialize-directory")
        first = trial.commit("add project")
        trial.push("main")
        events = {"push": {"event": "push", "branch": "main"}, "pull_request": {"event": "pull_request", "base": "main", "activity": "opened"}}
        plans = {name: trial.preview(**event) for name, event in events.items()}
        for name, plan in plans.items():
            assert plan["matched"] and plan["commit"] == first, plan
            say("previewed", name, "jobs", [j["id"] for j in plan["jobs"]])
        assert trial.runs() == [], "a server without an executor must start nothing"
    trial.approve(receipt, plans, ["# pass 2", "# fail 0", "# pass 1", "# fail 1"])
    result = {}
    with trial.serve():
        known = set()
        (root / "src/README.md").write_text("Fixture\n")
        pushed = trial.commit("describe project")
        if args.count:
            # What the same time costs without a run.
            before = trial.requests()
            time.sleep(30)
            trial.spent(before, "idle server")
        before = trial.requests()
        trial.push("main")
        run, latency = trial.wait_run(known, "push")
        known.add(run)
        say("push run", run[:8], "listed after", round(latency, 1), "s")
        view, states, partial = trial.follow(run)
        assert view["status"] == "success", view
        assert view["run"]["commit"] == pushed
        check, latency = trial.wait_check(pushed, run, "success")
        lines = trial.output(run)
        for point in trial.timeline(run):
            say("  ", point)
        trial.spent(before, "push run")
        if args.stop_after == "push":
            say("stopped after the push run")
            return
        say("push check", check["name"], check["conclusion"], "after", round(latency, 1), "s; partial log reads", partial)
        assert "# pass 2" in lines[3] and "# fail 0" in lines[3], lines
        result["push"] = states

        # The change breaks one of the two tests.
        trial.git("switch", "-c", "feature")
        source = root / "src/packages/greeting/index.js"
        original = source.read_text()
        source.write_text(original.replace("Hello", "Goodbye"))
        broken = trial.commit("reword greeting")
        trial.push("feature")
        opened = trial.request(trial.at + "/pulls", dict(request_id=str(uuid.uuid4()), title="Reword greeting", body="",
                                                    base_ref="refs/heads/main", head_ref="refs/heads/feature"))
        number = opened["number"] if "number" in opened else opened["pull"]["number"]
        run, latency = trial.wait_run(known, "pull_request")
        known.add(run)
        say("pull request", number, "run", run[:8], "listed after", round(latency, 1), "s")
        view, states, partial = trial.follow(run)
        assert view["status"] == "failure", view
        pull = view["run"]["pull"]
        assert pull["base_oid"] == pushed and pull["head_oid"] == broken
        check, latency = trial.wait_check(broken, run, "failure")
        lines = trial.output(run)
        assert "# pass 1" in lines[3] and "# fail 1" in lines[3], lines
        say("failing test reported", check["conclusion"], "after", round(latency, 1), "s")

        # Require the workflow. The failed result must block the merge.
        listing = trial.request(trial.actions + "/workflows")
        workflow = listing["pull_request_workflows"][0]["id"]
        saved = trial.request(trial.at + "/settings/branch-protections", dict(expected_version=0, rules=[
            dict(branch="main", required_workflows=[workflow])]), "PUT")
        say("workflow required, settings version", saved.get("version"))
        status, body = trial.merge(number, pushed, broken)
        assert status == 409 and json.loads(body)["error"]["code"] == "merge_blocked", (status, body)
        say("merge of the failing change refused:", status, json.loads(body)["error"]["code"])
        # A new requirement schedules one more test of the same comparison.
        run, latency = trial.wait_run(known, "pull_request")
        known.add(run)
        view, _, _ = trial.follow(run)
        assert view["status"] == "failure", view
        status, body = trial.merge(number, pushed, broken)
        assert status == 409 and json.loads(body)["error"]["code"] == "merge_blocked", (status, body)
        requirements = trial.request(f"{trial.at}/pulls/{number}")["merge_requirements"]
        assert requirements["checks_satisfied"] is False
        say("required workflow failed, merge still refused")

        # Fix the change. The new test merge must pass and unlock the merge.
        source.write_text(original)
        (root / "src/CHANGES.md").write_text("Keep the greeting\n")
        fixed = trial.commit("restore greeting")
        trial.push("feature")
        run, latency = trial.wait_run(known, "pull_request")
        known.add(run)
        trial.pause("hold-pull")
        view, states, partial = trial.follow(run)
        assert view["status"] == "success", view
        tested = view["run"]["commit"]
        assert view["run"]["pull"]["head_oid"] == fixed and tested not in (pushed, fixed)
        trial.wait_check(fixed, run, "success")
        deadline = time.monotonic() + 30
        while not (requirements := trial.request(f"{trial.at}/pulls/{number}")["merge_requirements"])["checks_satisfied"]:
            assert time.monotonic() < deadline, requirements
            time.sleep(0.5)
        assert requirements["checks"][0]["tested_sha"] == tested and requirements["checks"][0]["actions_run_id"] == run, requirements
        say("fixed change passed at test merge", tested[:8])
        trial.pause("hold-merge")
        status, body = trial.merge(number, pushed, fixed)
        assert status == 200, (status, body)
        merged = trial.request(f"{trial.at}/pulls/{number}")["merge"]["commit_oid"]
        trial.git("fetch", trial.origin + "/git/team/project.git", "main")
        assert trial.git("rev-parse", "FETCH_HEAD") == merged
        parents = trial.git("rev-list", "--parents", "-n", "1", merged).split()
        assert parents == [merged, pushed, fixed], parents
        say("merged as", merged[:8], "with both parents")
        run, latency = trial.wait_run(known, "push")
        known.add(run)
        view, _, _ = trial.follow(run)
        assert view["status"] == "success" and view["run"]["commit"] == merged, view
        trial.wait_check(merged, run, "success")
        say("push run of the merge", run[:8], "passed")
        history = trial.runs()
        assert {r["id"] for r in history} == known and len(known) == 5, history
        logs = {r: trial.output(r) for r in known}
        views = {r: trial.request(f"{trial.actions}/runs/{r}") for r in known}
        trial.pause("hold-end")

    with trial.serve():
        assert {r["id"]: r["status"] for r in trial.runs()} == {r["id"]: r["status"] for r in history}
        for r in known:
            again = trial.request(f"{trial.actions}/runs/{r}")
            assert again["status"] == views[r]["status"] and again["jobs"] == views[r]["jobs"], again
            assert trial.output(r) == logs[r]
        assert trial.request(f"{trial.at}/pulls/{number}")["merge"]["commit_oid"] == merged
        time.sleep(8)
        assert len(trial.runs()) == 5, "a restart must start nothing"
        say("restart kept", len(known), "runs, logs and the merge")
        refs = trial.git("ls-remote", trial.origin + "/git/team/project.git").splitlines()
        say("public refs", sorted(line.split()[1] for line in refs))
    idle_networks(volumes)
    starts = verified_starts(since)
    assert len(starts) == len(set(starts)) == 5, starts
    say("five sandboxes for five jobs, all removed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "media", "receipt"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--project", default="project")
    parser.add_argument("--memory", default="6400M")
    parser.add_argument("--slots", type=int, default=1)
    parser.add_argument("--port", type=int)
    parser.add_argument("--count", action="store_true", help="count the requests to object storage")
    parser.add_argument("--stop-after", choices=["push"])
    parser.add_argument("--hold", action="store_true", help="wait at named points so that a person can look at the page")
    args = parser.parse_args()
    os.umask(0o077)
    root = Path(tempfile.mkdtemp(prefix="flow-", dir=os.environ["TMPDIR"]))
    say("trial", root)
    trial = Trial(args, root)
    try:
        qualify(trial)
    finally:
        if trial.counter:
            trial.counter.terminate()
        trial.refusals()
    tidy()
    shutil.rmtree(root)


if __name__ == "__main__":
    main()
