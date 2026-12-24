"""Replaces a server by another build on the same storage, with finished, running and waiting work."""
import argparse, hashlib, json, os, shutil, tempfile, time, uuid
from pathlib import Path
from features import CASES, FAILED, OK, Session, left_over, merge_state, open_pull, satisfied
from trial import Trial, say, tidy

CASES["upgrade"] = (None, "ci.yml", [], ("push", "pull_request"), {})
EVENTS = {"push": dict(event="push", branch="main"), "pull_request": dict(event="pull_request", base="main", activity="opened")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "media", "receipt", "next-binary", "next-media", "next-receipt"):
        parser.add_argument("--" + name, type=Path, required=True)
    for name in ("source", "next-source", "bucket"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--memory", default="6400M")
    parser.add_argument("--port", type=int)
    parser.add_argument("--base-caches", action="store_true", help="pull requests of the new build read the caches of their base branch")
    args = parser.parse_args()
    args.slots, args.image = 1, None
    os.umask(0o077)
    root = Path(tempfile.mkdtemp(prefix="upgrade-", dir=os.environ["TMPDIR"]))
    say("trial", root)
    trial = Trial(args, root)
    trial.configure()

    def install(build):
        """What an operator does with a new build, except for its approvals."""
        for name in ("binary", "media", "receipt", "source"):
            setattr(args, name, build[name])
        runtime = json.loads(trial.server("cells", "runtime"))
        assert runtime["build"]["source_revision"] == args.source, runtime["build"]
        return json.loads(args.receipt.read_text())

    old = {name: getattr(args, name) for name in ("binary", "media", "receipt", "source")}
    new = {name: getattr(args, "next_" + name) for name in old}
    # The same build on both sides only tries this script. Its next approval
    # must differ somehow, or the server takes it for a renewal.
    dry = old["source"] == new["source"]
    change = dict(network=[dict(host="registry.example.com")]) if dry else {}
    s = Session(trial, install(old), "upgrade")
    trial.server("repository", "create", "--owner", "team", "--name", s.name, "--prefix", "team/" + s.name)
    with trial.serve():
        trial.server("cells", "initialize-directory")
        s.prepare()
    tidy()

    def result(trigger, value, hit=""):
        run = s.started(trigger)
        view, _, _ = trial.follow(run)
        lines = [line for line in s.lines_of(run, "test[0]") if " is " in line]
        s.check(view["status"] == OK and lines == [f"cache hit is '{hit}'", f"value is {value}"], f"{trigger}: {view['status']} {lines}")
        return run, view

    def record(run):
        """Everything that people can see of a run."""
        view = s.view(run)
        kept = {key: view["run"].get(key) for key in ("commit", "path", "reference", "event", "queued_ms")}
        artifacts = []
        for artifact in view["artifacts"]:
            status, body = trial.request(f"{trial.actions}/runs/{run}/artifacts/{artifact['id']}", raw=True)
            artifacts.append((artifact["name"], status, hashlib.sha256(body).hexdigest()))
        jobs = [(job["id"], job["state"]) for job in view["jobs"]]
        return dict(kept, status=view["status"], jobs=jobs, log=s.lines_of(run, "test[0]"), artifacts=artifacts)

    def checks():
        return {c["id"]: c.get("actions_run_id") for c in trial.checks(head)["items"]}

    say("== the old build", old["source"][:11])
    with s.approved(log_text=True) as approval:
        s.push("one")
        pushed, _ = result("push", "one")
        number = open_pull(s, "Change", "feature")
        head = trial.git("rev-parse", "HEAD")
        tested, _ = result("pull_request", "one")
        trial.wait_check(head, tested, "success")
        before = {run: record(run) for run in (pushed, tested)}
        assert all(entry["artifacts"][0][1] == 200 for entry in before.values()), before
        trial.git("switch", "main")
        s.push("slow")
        busy = [s.started(), s.started("pull_request")]
        s.until(busy[0], lambda view: view["status"] != "pending")
        time.sleep(8)
        known = checks()
    say("== the new build", new["source"][:11])
    s.receipt = install(new)
    # The approval of the old release must not start or allow anything.
    trial.enroll(s.receipt, [approval])
    with trial.serve():
        for run in (pushed, tested):
            now = record(run)
            s.check(now == before[run], f"the old run {run[:8]} is unchanged" + ("" if now == before[run] else f": {before[run]} {now}"))
        s.check(checks() == known, f"the checks of the pull request belong to the same runs: {known} {checks()}")
        triggers = {r["id"]: r["trigger"] for r in trial.runs()}
        for run in busy:
            view, _, _ = trial.follow(run, 150)
            say("   ", run[:8], triggers[run], "ends as", view["status"], s.lines_of(run, "test[0]")[-2:])
            s.check(dry or view["status"] in ("cancelled", FAILED), f"unfinished work of the old build ends as {view['status']}")
        skipped = b"Actions approval not used" in (root / "events.log").read_bytes()
        s.check(dry or skipped, "the server log names the approval of the old release")
        plans = {name: trial.preview(**event) for name, event in EVENTS.items()}
        trial.replace([trial.approval(s.receipt, plans, [], log_text=True, **change)])
        result("pull_request", "slow")
        status, body = trial.request(f"{trial.actions}/runs/{pushed}/rerun", dict(submission_id=str(uuid.uuid4()), expected_attempt=1), raw=True)
        s.check(status == 409, f"an old run cannot run again: {status} {body[:200]!r}")
        s.push("two")
        # Another approval starts without caches. What this push saves serves the pull request.
        result("push", "two")
        result("pull_request", "two", "true" if args.base_caches else "")
        workflow = trial.request(trial.actions + "/workflows")["pull_request_workflows"][0]["id"]
        trial.request(trial.at + "/settings/branch-protections",
                      dict(expected_version=0, rules=[dict(branch="main", required_workflows=[workflow])]), "PUT")
        # A new requirement can test the pull request again.
        time.sleep(5)
        for run in [r["id"] for r in trial.runs() if r["id"] not in s.known]:
            s.known.add(run)
            trial.follow(run)
        satisfied(s, number, 60)
        status, body = trial.merge(number, trial.git("rev-parse", "main"), head)
        s.check(status == 200, f"the new check allows the merge: {status} {'' if status == 200 else merge_state(s, number)}")
        result("push", "two", "true")
        again = {run: record(run) for run in (pushed, tested)}
        s.check(again == before, "the old runs are still unchanged")
    assert not left_over(trial), "sandboxes are left"
    tidy()
    say("upgrade", "FAILED" if s.problems else "passed")
    for problem in s.problems:
        say("   ", problem)
    if not s.problems:
        shutil.rmtree(root)
    raise SystemExit(1 if s.problems else 0)


if __name__ == "__main__":
    main()
