#!/usr/bin/env python3
"""Trial: run workflows that cover one kind of behavior each through a real server."""
import argparse, hashlib, json, os, re, shutil, subprocess, sys, tempfile, time, traceback, urllib.parse, uuid
from contextlib import contextmanager
from pathlib import Path

from trial import HERE, Trial, say, tidy

CASES = {}
FAILED = "failure"
OK = "success"


def case(workflow, lines=(), events=("push",), **options):
    def register(function):
        CASES[function.__name__] = (function, workflow, list(lines), events, options)
        return function
    return register


class Session:
    """One repository with its previewed plans."""

    def __init__(self, trial, receipt, case, name=None):
        self.trial, self.receipt, self.case, self.name = trial, receipt, case, name or case
        self.run_case, self.file, self.lines, self.events, self.options = CASES[case]
        self.known, self.problems = set(), []

    def prepare(self):
        trial = self.trial
        trial.focus(self.name, self.file)
        trial.identify()
        shutil.copytree(HERE / "features" / self.case, trial.src, symlinks=True)
        trial.git("init", "--initial-branch=main", "--object-format=sha1", ".")
        self.first = trial.commit("add project")
        trial.push("main")
        self.plans = {}
        for event in self.events:
            body = {"event": event}
            if event == "push":
                body.update(branch="main", changed_paths=["src/value"] if self.case == "language" else [])
                if not body["changed_paths"]:
                    del body["changed_paths"]
            elif event == "pull_request":
                body.update(base="main", activity="opened")
            else:
                body.update(inputs=self.options.get("inputs", {}))
            plan = self.plans[event] = trial.preview(**body)
            assert plan["matched"], plan
            say(self.name, "previewed", event, [job["id"] for job in plan["jobs"]])

    @contextmanager
    def approved(self, minutes=150, **options):
        trial = self.trial
        trial.focus(self.name, self.file)
        commit = self.first if self.events == ("workflow_dispatch",) else None
        policy = trial.approve(self.receipt, self.plans, self.lines, minutes, commit=commit, **options)
        with trial.serve():
            yield policy

    def push(self, content=None, path="src/value", branch="main"):
        trial = self.trial
        file = trial.src / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(content or uuid.uuid4().hex)
        commit = trial.commit("change " + path)
        trial.push(branch)
        return commit

    def started(self, trigger="push"):
        run, latency = self.trial.wait_run(self.known, trigger)
        self.known.add(run)
        say(self.name, trigger, "run", run[:8], "listed after", round(latency, 1), "s")
        return run

    def dispatch(self, inputs=None):
        body = dict(expected_commit=self.first, submission_id=str(uuid.uuid4()), inputs=inputs or {})
        accepted = self.trial.request(self.trial.workflow + "/dispatch", body)
        run = accepted["run"]["key"]["run"]
        self.known.add(run)
        return run, accepted

    def view(self, run):
        return self.trial.request(f"{self.trial.actions}/runs/{run}")

    def until(self, run, wanted, timeout=60):
        deadline = time.monotonic() + timeout
        while True:
            view = self.view(run)
            if wanted(view):
                return view
            assert time.monotonic() < deadline, view
            time.sleep(0.5)

    def running(self, run, timeout=60):
        """A job stays "queued" until it ends. Its start time says that it runs."""
        def active(view):
            assert view["status"] in ("pending", "queued"), view["status"]
            return any(not timing.get("finished_ms") for timing in (view.get("timings") or {}).values())
        return self.until(run, active, timeout)

    def lines_of(self, run, job):
        """Every line of a job that is not redacted, with the exit code of each step."""
        try:
            steps = self.trial.output(run, job)
        except Exception as error:  # noqa: BLE001 - a job without a log is a result too
            return ["<no log: " + str(error)[-140:] + ">"]
        return [line for step in sorted(steps) for line in steps[step] if line != "[redacted]"]

    def expect(self, run, view, expected):
        """Compare every job at once so that one trial shows all differences."""
        states = {job["id"]: job["state"] for job in view["jobs"]}
        for job in sorted(set(states) | set(expected)):
            state, wanted = expected.get(job, ("<unexpected>", []))
            lines = self.lines_of(run, job)
            good = states.get(job) == state and all(any(w in line for line in lines) for w in wanted)
            say("  ", "ok " if good else "BAD", job, states.get(job), lines[:8])
            if not good:
                self.problems.append((job, states.get(job), lines, (state, wanted)))

    def durations(self, view):
        """How long each job took, by name."""
        timings, seconds = view.get("timings") or {}, {}
        for index, job in enumerate(view["jobs"]):
            timing = timings.get(str(index))
            if timing and timing["finished_ms"]:
                seconds[job["id"]] = round((timing["finished_ms"] - timing["started_ms"]) / 1000, 1)
        say("  ", "seconds:", seconds)

    def check(self, condition, message):
        say("  ", "ok " if condition else "BAD", message)
        if not condition:
            self.problems.append(message)


@case("steps.yml", ["links ok", "linked directory ok", "noisy start", "noisy ok", "flood cleanup", "slow cleanup", "server said hello",
                    "killed ok", "commands cleanup", "directory cleanup", "hash ok", "digest ok", "state ok"])
def steps(s):
    with s.approved():
        s.push()
        run = s.started()
        view, _, _ = s.trial.follow(run, 900)
        s.check(view["status"] == FAILED, "a run with failing jobs fails: " + view["status"])
        s.expect(run, view, {
            "links[0]": (OK, ["links ok", "linked directory ok"]),
            "noisy[0]": (OK, ["noisy start", "lines not recorded]", "noisy ok"]),
            "flood[0]": (FAILED, ["Error: The step stopped because its output exceeds", "flood cleanup"]),
            "slow[0]": (FAILED, ["Error: The step reached its time limit.", "slow cleanup"]),
            "server[0]": (OK, ["server said hello"]),
            "killed[0]": (OK, ["killed ok"]),
            "commands[0]": (FAILED, ["Error: GITHUB_OUTPUT", "commands cleanup"]),
            "directory[0]": (FAILED, ["Error: The working directory does not exist", "directory cleanup"]),
            "hash[0]": (OK, ["hash ok"]),
            "digest[0]": (OK, ["digest ok"]),
            "state[0]": (OK, ["state ok"]),
        })


@case("crash.yml", ["unreachable", "disk cleanup", "forked", "forks cleanup", "still working"])
def crash(s):
    with s.approved():
        s.push()
        run = s.started()
        view, states, _ = s.trial.follow(run, 1200)
        s.expect(run, view, {
            "parent[0]": (FAILED, ["Error:"]),
            "everything[0]": (FAILED, ["Error:"]),
            "memory[0]": (FAILED, ["Error: The sandbox stopped because the job used all of its memory."]),
            "disk[0]": (FAILED, ["disk cleanup"]),
            "forks[0]": (FAILED, []),
            "expired[0]": ("cancelled", ["Error:"]),
            "after[0]": (OK, ["still working"]),
        })
        # The shell that gave up leaves one process free, so the next step may still start.
        last = s.lines_of(run, "forks[0]")[-1:]
        s.check(last in (["forks cleanup"], ["Error: The command could not start."]), f"the step after too many processes: {last}")
        s.durations(view)


@case("language.yaml", ["failed c", "done a success", "done c failure", "unreachable", "hello crab!"])
def language(s):
    with s.approved():
        s.push("value", "src/other")
        run = s.started()
        view, _, _ = s.trial.follow(run, 600)
        s.check(view["status"] == FAILED, "a failing matrix leg fails the run: " + view["status"])
        s.expect(run, view, {
            "prepare[0]": (OK, []),
            "build[0]": (OK, ["done a success"]),
            "build[1]": (FAILED, ["failed c", "done c failure"]),
            "call[0]/greet[0]": (OK, []),
            "skipped[0]": ("skipped", []),
            "report[0]": (OK, ["hello crab!"]),
        })
        s.push(path="README.md")
        time.sleep(20)
        s.check({r["id"] for r in s.trial.runs()} == s.known, "a push outside the path filter starts no run")
        skipped = s.trial.request(s.trial.actions + "/skipped")
        say(json.dumps(skipped)[:600])


INPUTS = {"target": "release", "count": 3, "dry": False, "note": "it's ok"}


@case("inputs.yml", ["inputs ok"], events=("workflow_dispatch",), inputs=INPUTS)
def inputs(s):
    with s.approved():
        run, accepted = s.dispatch(INPUTS)
        s.check(accepted["execution_enabled"], "the approved inputs can run")
        view, _, _ = s.trial.follow(run)
        s.expect(run, view, {"use[0]": (OK, ["inputs ok"])})
        run, accepted = s.dispatch(dict(INPUTS, count=4))
        s.check(not accepted["execution_enabled"], "other inputs need their own approval")
        time.sleep(5)
        say("unapproved run:", s.view(run)["status"], [j["state"] for j in s.view(run)["jobs"]])
        status, _ = s.trial.request(f"{s.trial.actions}/runs/{run}/cancel?attempt=1", {}, raw=True)
        view = s.until(run, lambda v: v["status"] == "cancelled")
        s.check(status == 202 and view["status"] == "cancelled", "a writer can cancel it")


@case("concurrency.yml", ["work done"])
def concurrency(s):
    with s.approved():
        s.push()
        first = s.started()
        s.running(first)
        s.push()
        second = s.started()
        s.push()
        third = s.started()
        view, _, _ = s.trial.follow(third)
        s.check(view["status"] == OK, "the newest push succeeds")
        for run in (first, second):
            old = s.view(run)
            s.check(old["status"] == "cancelled" and old.get("superseded_by"), f"an older push is replaced: {old['status']}")
        ended = s.view(first)["timings"]["0"]["finished_ms"]
        s.check(ended and ended <= view["timings"]["0"]["started_ms"], "its sandbox ended before the next one started")


def merge_state(s, number):
    detail = s.trial.request(f"{s.trial.at}/pulls/{number}")
    requirements = detail["merge_requirements"]
    return requirements["checks_satisfied"], [{k: c.get(k) for k in ("conclusion", "status", "description", "detail", "reason", "actions_run_id")}
                                              for c in requirements["checks"]]


def satisfied(s, number, timeout=30):
    deadline = time.monotonic() + timeout
    while not merge_state(s, number)[0]:
        assert time.monotonic() < deadline, merge_state(s, number)
        time.sleep(0.5)


@case("gate.yml", ["gate ok"], events=("push", "pull_request"))
def gate(s):
    trial = s.trial
    with s.approved(150):
        base = s.push("good", "value2")
        trial.follow(s.started())
        trial.git("switch", "-c", "feature")
        head = s.push("one", "note", "feature")
        opened = trial.request(trial.at + "/pulls", dict(request_id=str(uuid.uuid4()), title="Change", body="", base_ref="refs/heads/main",
                                                         head_ref="refs/heads/feature"))
        number = opened["number"] if "number" in opened else opened["pull"]["number"]
        workflow = trial.request(trial.actions + "/workflows")["pull_request_workflows"][0]["id"]
        first = s.started("pull_request")
        trial.follow(first)
        trial.request(trial.at + "/settings/branch-protections",
                      dict(expected_version=0, rules=[dict(branch="main", required_workflows=[workflow])]), "PUT")
        run = s.started("pull_request")
        s.running(run)
        status, _ = trial.request(f"{trial.actions}/runs/{run}/cancel?attempt=1", {}, raw=True)
        view, _, _ = trial.follow(run)
        s.check(status == 202 and view["status"] == "cancelled", "a running check can be cancelled")
        status, body = trial.merge(number, base, head)
        s.check(status == 409 and json.loads(body)["error"]["code"] == "merge_blocked", f"a cancelled run cannot authorize a merge: {status}")
        say(merge_state(s, number))
        again = trial.request(f"{trial.actions}/runs/{run}/rerun", dict(submission_id=str(uuid.uuid4()), expected_attempt=1))
        say("rerun", again["run"]["key"]["attempt"])
        view, _, _ = trial.follow(run)
        s.check(view["status"] == OK and view["run"]["key"]["attempt"] == 2, "its rerun passes")
        satisfied(s, number)
        s.check(True, "the rerun satisfies the requirement")
    # Same terms, another end: what an operator does before an approval expires.
    with s.approved(1.5) as policy:
        time.sleep(15)
        new = [r["id"] for r in trial.runs() if r["id"] not in s.known]
        s.check(not new, f"a renewed approval keeps the result of the open pull request: {new}")
        satisfied(s, number)
        time.sleep(max(0, policy["expires_ms"] / 1000 - time.time()) + 1)
        status, body = trial.merge(number, base, head)
        s.check(status == 409 and json.loads(body)["error"]["code"] == "merge_blocked", f"an expired approval cannot authorize a merge: {status}")
        say("after the approval expired:", merge_state(s, number))
    # The host can restart at any time. That must not take Git down.
    with trial.serve():
        s.check(trial.git("ls-remote", f"{trial.origin}/git/team/{trial.name}.git"), "the server starts and serves Git with an expired approval")
    with s.approved(150):
        trial.follow(s.started("pull_request"))
        head = s.push("two", "note", "feature")
        trial.follow(s.started("pull_request"))
        satisfied(s, number)
        status, body = trial.merge(number, base, head)
        s.check(status == 200, f"a fresh approval and check allow the merge: {status}")
        trial.follow(s.started())


def open_pull(s, title, branch):
    s.trial.git("switch", "-c", branch, "main")
    s.push(title, "note-" + branch, branch)
    opened = s.trial.request(s.trial.at + "/pulls", dict(request_id=str(uuid.uuid4()), title=title, body="", base_ref="refs/heads/main",
                                                         head_ref="refs/heads/" + branch))
    return opened["number"] if "number" in opened else opened["pull"]["number"]


@case("context.yml", ["context ok on push", "context ok on pull_request", "replaced ok"], events=("push", "pull_request"))
def context(s):
    trial = s.trial
    with s.approved():
        s.push()
        run = s.started()
        view, _, _ = trial.follow(run)
        s.expect(run, view, {"elsewhere[0]": ("skipped", []), "values[0]": (OK, ["context ok on push", "replaced ok"])})
        # One group for each pull request. A new commit replaces only its own run.
        numbers = [open_pull(s, "First", "one")]
        first = s.started("pull_request")
        s.running(first)
        numbers.append(open_pull(s, "Second", "two"))
        second = s.started("pull_request")
        trial.git("switch", "one")
        s.push("again", "note-one", "one")
        third = s.started("pull_request")
        view, _, _ = trial.follow(third)
        s.expect(third, view, {"elsewhere[0]": ("skipped", []), "values[0]": (OK, ["context ok on pull_request", "replaced ok"])})
        old = s.view(first)
        s.check(old["status"] == "cancelled" and old.get("superseded_by") == third, f"the older run of the same pull request: {old['status']}")
        view, _, _ = trial.follow(second)
        s.check(view["status"] == OK and not view.get("superseded_by"), f"the run of the other pull request: {view['status']}")
        for number in numbers:
            version = trial.request(f"{trial.at}/pulls/{number}")["version"]
            trial.request(f"{trial.at}/pulls/{number}", dict(version=version, state="closed"), "PATCH")
        # A condition on a run value can leave nothing to do.
        number = open_pull(s, "Third", "skip")
        run = s.started("pull_request")
        view, _, _ = trial.follow(run)
        s.expect(run, view, {"elsewhere[0]": ("skipped", []), "values[0]": ("skipped", [])})
        s.check(view["status"] == "skipped", "a run without work ends as " + view["status"])
        head = trial.git("rev-parse", "HEAD")
        trial.wait_check(head, run, "skipped")
        workflow = trial.request(trial.actions + "/workflows")["pull_request_workflows"][0]["id"]
        trial.request(trial.at + "/settings/branch-protections",
                      dict(expected_version=0, rules=[dict(branch="main", required_workflows=[workflow])]), "PUT")
        base = trial.git("rev-parse", "main")
        status, body = trial.merge(number, base, head)
        s.check(status == 409 and json.loads(body)["error"]["code"] == "merge_blocked", f"a skipped run cannot authorize a merge: {status}")


@case("ci.yml", ["ci ok"], events=("push", "pull_request"))
def several(s):
    """Two workflows of one branch, each with an approval, a check and a requirement of its own."""
    trial = s.trial
    events = {"push": dict(event="push", branch="main"), "pull_request": dict(event="pull_request", base="main", activity="opened")}
    with s.approved():
        trial.focus(s.name, "lint.yml")
        trial.identify()
        lint = {name: trial.preview(**event) for name, event in events.items()}
        trial.focus(s.name, s.file)
        trial.identify()
    approvals = [trial.approval(s.receipt, s.plans, s.lines)]
    trial.focus(s.name, "lint.yml")
    approvals.append(trial.approval(s.receipt, lint, ["lint ok", "lint found bad"]))
    trial.focus(s.name, s.file)
    trial.enroll(s.receipt, approvals)

    def finished(trigger, wanted):
        """One event starts both workflows. Each ends with its own result."""
        runs, latency = trial.wait_runs(s.known, trigger, 2)
        s.known.update(runs)
        say(s.name, trigger, "runs listed after", round(latency, 1), "s")
        views = {}
        for run in runs:
            view, _, _ = trial.follow(run)
            views[view["run"]["path"].rsplit("/", 1)[1]] = view
        s.check({name: view["status"] for name, view in views.items()} == wanted, f"{trigger}: {wanted}")
        for field in ("commit", "event"):
            s.check(len({view["run"][field] for view in views.values()}) == 1, f"both runs share one {field}")
        return views

    with trial.serve():
        base = s.push("good")
        finished("push", {"ci.yml": OK, "lint.yml": OK})
        # A repository knows the identities of its workflows after its first event.
        workflows = trial.request(trial.actions + "/workflows")["pull_request_workflows"]
        s.check([w["path"].rsplit("/", 1)[1] for w in workflows] == ["ci.yml", "lint.yml"], f"both can be required: {workflows}")
        trial.git("switch", "-c", "feature")
        head = s.push("bad", branch="feature")
        opened = trial.request(trial.at + "/pulls", dict(request_id=str(uuid.uuid4()), title="Change", body="", base_ref="refs/heads/main",
                                                         head_ref="refs/heads/feature"))
        number = opened["number"] if "number" in opened else opened["pull"]["number"]
        views = finished("pull_request", {"ci.yml": OK, "lint.yml": FAILED})
        lines = s.lines_of(views["lint.yml"]["id"] if "id" in views["lint.yml"] else views["lint.yml"]["run"]["key"]["run"], "lint[0]")
        s.check(any("lint found bad" in line for line in lines), lines)
        trial.request(trial.at + "/settings/branch-protections",
                      dict(expected_version=0, rules=[dict(branch="main", required_workflows=[w["id"] for w in workflows])]), "PUT")
        finished("pull_request", {"ci.yml": OK, "lint.yml": FAILED})
        ready, checks = merge_state(s, number)
        s.check(not ready and len(checks) == 2, f"one requirement is met and one is not: {checks}")
        status, body = trial.merge(number, base, head)
        s.check(status == 409 and json.loads(body)["error"]["code"] == "merge_blocked", f"the failed workflow blocks the merge: {status}")
        head = s.push("fine", branch="feature")
        finished("pull_request", {"ci.yml": OK, "lint.yml": OK})
        satisfied(s, number)
        status, body = trial.merge(number, base, head)
        s.check(status == 200, f"both checks allow the merge: {status}")
        finished("push", {"ci.yml": OK, "lint.yml": OK})
    # A new approval of one workflow leaves the runs of the other alone.
    approvals[1]["expires_ms"] += 60_000
    trial.enroll(s.receipt, approvals)
    with trial.serve():
        trial.git("fetch", trial.origin + f"/git/team/{s.name}.git", "main")
        trial.git("switch", "main")
        trial.git("reset", "--hard", "FETCH_HEAD")
        # The rule allows no direct push.
        trial.request(trial.at + "/settings/branch-protections", dict(expected_version=1, rules=[]), "PUT")
        s.push("good again")
        finished("push", {"ci.yml": OK, "lint.yml": OK})


def create(trial, name):
    """The catalog can still belong to the server that has just stopped."""
    for attempt in range(4):
        try:
            return trial.server("repository", "create", "--owner", "team", "--name", name, "--prefix", "team/" + name)
        except subprocess.CalledProcessError:
            if attempt == 3:
                raise
            time.sleep(5)


@case("ci.yml", events=())
def shared(s):
    """Jobs use the actions of another repository on this server."""
    trial, push = s.trial, dict(event="push", branch="main")

    def use(name):
        trial.focus(name, s.file)
        trial.identify()

    def problem():
        status, body = trial.request(trial.workflow + "/plan", push, raw=True)
        body = json.loads(body)
        return status, body["reason"], body["line"]

    def release(version):
        use("shared-tools")
        (trial.src / "version").write_text(version + "\n")
        commit = trial.commit(version)
        trial.push("main")
        # The server refuses to move a tag, but it can be deleted and pushed again.
        if trial.git("tag", "--list", "v1"):
            trial.push(":refs/tags/v1")
        trial.git("tag", "--force", "v1")
        trial.push("refs/tags/v1")
        use(s.name)
        return commit

    def result(run, version):
        view, _, _ = trial.follow(run)
        s.expect(run, view, {
            "alone[0]": (OK, [f"hello sandbox from {version}", f"output is hello sandbox from {version}", "the workspace is empty"]),
            "beside[0]": (OK, ["node v22 beside greet.sh", "workspace file has", f"hello action from {version}",
                               f"nested output is hello action from {version}", "about to fail", "the action saw its failure",
                               "broken is failure, job is success", "changed files 0"]),
        })
        s.durations(view)
        for job in ("alone[0]", "beside[0]"):
            say("  ", job, "; ".join(trial.timeline(run, job)))

    with trial.serve():
        found = problem()
        s.check(found[:2] == (422, "unavailable action repository"), f"planning names a missing repository: {found}")
    create(trial, "shared-tools")
    with trial.serve():
        use("shared-tools")
        shutil.copytree(HERE / "tools", trial.src)
        trial.git("init", "--initial-branch=main", "--object-format=sha1", ".")
        first = release("version one")
        plan = trial.preview(**push)
        used = {each["uses"]: each["commit"] for each in plan["shared_actions"]}
        wanted = dict.fromkeys(["team/shared-tools/broken@v1", "team/shared-tools/greet@v1", "team/shared-tools@main"], first)
        s.check(used == wanted, f"the preview names each action and its commit: {plan['shared_actions']}")
        s.plans = {"push": plan}
    with s.approved(log_text=True) as approval:
        before = trial.requests()
        s.push()
        old = s.started()
        result(old, "version one")
        trial.spent(before, "a push with shared actions")
        release("version two")
        s.push()
        deadline = time.monotonic() + 60
        while not (events := trial.request(trial.actions + "/skipped")["events"]):
            assert time.monotonic() < deadline, "no skipped push"
            time.sleep(0.5)
        s.check(events[0]["code"] == "unapproved", f"a moved tag needs another approval: {events[0]['code']}")
        s.plans = {"push": trial.preview(**push)}
        trial.replace([approval, trial.approval(s.receipt, s.plans, [], log_text=True)])
        result(s.started(), "version two")
        trial.request(f"{trial.actions}/runs/{old}/rerun", dict(submission_id=str(uuid.uuid4()), expected_attempt=1))
        result(old, "version one")


@case("ci.yml", events=())
def scripts(s):
    """Jobs run JavaScript actions: the released setup-node from another repository, and small ones."""
    trial, push = s.trial, dict(event="push", branch="main")

    def publish(name, tag, fill):
        create(trial, name)
        with trial.serve():
            trial.focus(name, s.file)
            trial.identify()
            fill(trial.src)
            trial.git("init", "--initial-branch=main", "--object-format=sha1", ".")
            trial.commit(name)
            trial.git("tag", tag)
            trial.push("main")
            trial.push("refs/tags/" + tag)
            trial.focus(s.name, s.file)

    def released(src):
        archive, = Path(trial.args.media).expanduser().glob("setup-node-*.tar.gz")
        src.mkdir()
        subprocess.run(["tar", "--extract", "--gzip", "--strip-components=1", "--file", archive, "--directory", src], check=True)

    publish("shared-node", "v4", released)
    publish("shared-scripts", "v1", lambda src: shutil.copytree(HERE / "scripts", src))
    with trial.serve():
        trial.identify()
        s.plans = {"push": trial.preview(**push)}
        say("shared actions", s.plans["push"]["shared_actions"])
    with s.approved(log_text=True):
        before = trial.requests()
        s.push()
        run = s.started()
        view, _, _ = trial.follow(run)
        s.check(view["status"] == FAILED, "a missing program fails the run: " + view["status"])
        token = "with token [] unknown"
        s.expect(run, view, {
            "original[0]": (OK, ["node v22 npm", "output v22.24.0"]),
            "own[0]": (OK, [
                f"main first on node 20 in red {token} [undefined]", f"main second on node 24 in grey {token} [1]",
                f"main third on node 20 in grey {token} [undefined]", "outputs 20 24 failure", "tools first second"]),
            "inside[0]": (FAILED, [f"main inner on node 20 in green {token} [undefined]", "composite 20 failure"]),
            "broken[0]": (FAILED, ["main before", "Error: The program of this action does not exist.", "saw the missing program"]),
        })
        cleaned = {job: [line for line in s.lines_of(run, job) if line.startswith("post ")] for job in ("own[0]", "inside[0]", "broken[0]")}
        s.check(cleaned == {
            "own[0]": ["post third on node 20 in blue later [yes] input third", "post second on node 24 in blue later [yes] input second",
                       "post first on node 20 in red later [yes] input first"],
            "inside[0]": ["post inner on node 20 in green later [undefined] input inner"],
            "broken[0]": ["post before on node 20 in grey later [undefined] input before"],
        }, f"actions clean up in reverse order with their own settings: {cleaned}")
        for job in ("original[0]", "own[0]"):
            page = trial.request(f"{trial.actions}/runs/{run}/jobs/{urllib.parse.quote(job, safe='')}/logs?cursor=0")
            say("  ", job, "steps:", page["labels"])
            say("  ", job, "; ".join(trial.timeline(run, job)))
        say("   released action:", s.lines_of(run, "original[0]"))
        s.durations(view)
        trial.spent(before, "a push whose jobs use JavaScript actions")


@case("ci.yml", ["version one", "version two", "version three", "version four", "finished"], events=("push", "pull_request"))
def operator(s):
    """An operator changes the approvals of a running server."""
    trial = s.trial
    events = {"push": dict(event="push", branch="main"), "pull_request": dict(event="pull_request", base="main", activity="opened")}
    first = trial.approval(s.receipt, s.plans, s.lines)
    trial.enroll(s.receipt, [first])

    def finished(trigger, line, status=OK):
        run = s.started(trigger)
        view, _, _ = trial.follow(run)
        lines = s.lines_of(run, "test[0]")
        s.check(view["status"] == status and lines[:1] == [line], f"{trigger}: {view['status']} {lines}")
        return view["run"]["enrollment"]

    def quiet(seconds, reason):
        time.sleep(seconds)
        new = [r["id"] for r in trial.runs() if r["id"] not in s.known]
        s.check(not new, f"{reason}: {new}")

    def working(runs):
        """The run that got the only sandbox first."""
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            for run in runs:
                timings = (s.view(run).get("timings") or {}).values()
                if any(not timing.get("finished_ms") for timing in timings):
                    return run
            time.sleep(0.5)
        raise TimeoutError("no job started")

    def edit(old, new, branch):
        file = trial.src / ".github/workflows/ci.yml"
        text = file.read_text()
        assert old in text
        return s.push(text.replace(old, new), ".github/workflows/ci.yml", branch)

    with trial.serve():
        s.push("one")
        one = finished("push", "version one")
        number = open_pull(s, "Change", "feature")
        s.check(finished("pull_request", "version one") == one, "one approval covers both events")
        # The next version of the workflow, on a branch of its own.
        trial.git("switch", "-c", "next", "main")
        edit("version one", "version two", "next")
        plans = {name: trial.preview("refs/heads/next", **event) for name, event in events.items()}
        s.check(all(plans[name]["plan_digest"] != s.plans[name]["plan_digest"] for name in events), "the next version has other plans")
        second = trial.approval(s.receipt, plans, s.lines)
        trial.replace([first, second])
        s.check(finished("pull_request", "version one") == one, "another approval tests the open pull request again")
        trial.git("switch", "main")
        trial.git("merge", "--ff-only", "next")
        trial.push("main")
        two = finished("push", "version two")
        s.check(two != one, "the merged version has its own approval")
        s.check(finished("pull_request", "version two") == two, "the open pull request follows its base")
        trial.replace([second])
        s.check(finished("pull_request", "version two") == two, "the remaining approval tests the open pull request")
        # A renewal must not disturb a job that runs.
        s.push("25", "pause")
        runs = [s.started(), s.started("pull_request")]
        working(runs)
        second["expires_ms"] += 3_600_000
        trial.replace([second])
        for run in runs:
            view, _, _ = trial.follow(run)
            s.check(view["status"] == OK and view["run"]["enrollment"] == two, f"a renewed approval keeps running and waiting jobs: {view['status']}")
        quiet(15, "a renewed approval tests nothing again")
        # Without its approval a job must stop.
        s.push("200", "pause")
        runs = [s.started(), s.started("pull_request")]
        first_job = working(runs)
        start = time.monotonic()
        trial.replace([])
        for run in sorted(runs, key=lambda run: run != first_job):
            view, _, _ = trial.follow(run, 150)
            kind = "running" if run == first_job else "waiting"
            s.check(view["status"] == "cancelled", f"a {kind} run without an approval ends as {view['status']} after {time.monotonic() - start:.0f} s")
        s.push("0", "pause")
        quiet(10, "a push without an approval starts nothing")
        trial.replace([second])
        s.check(finished("pull_request", "version two") == two, "a returned approval tests the open pull request")
        quiet(5, "but repeats no push")
        # An operator can leave the version to those who can push to the branch.
        every = trial.approval(s.receipt, {"push": s.plans["push"]}, s.lines)
        every["plan_digest"] = "any"
        trial.replace([second, every])
        quiet(10, "an approval of pushes alone tests no pull request")
        edit("version two", "version three", "main")
        s.check(finished("push", "version three") not in (one, two), "every version of the workflow can run")
        quiet(5, "the pull request waits for an approval of its plan")
        skipped = trial.request(trial.actions + "/skipped")["events"]
        found = [(event["trigger"], event["code"]) for event in skipped if event["pull"] == number]
        s.check(found[:1] == [("pull_request", "unapproved")], found)
        # A version that nobody approved in advance runs once it is approved.
        trial.replace([second])
        pushed = edit("version three", "version four", "main")
        quiet(8, "a version without an approval starts nothing")
        def waiting():
            events = trial.request(trial.actions + "/skipped")["events"]
            return [event["code"] for event in events if event["trigger"] == "push" and event["commit"] == pushed]
        s.check(waiting() == ["unapproved"], f"the push waits for an approval: {waiting()}")
        plans = {name: trial.preview(**event) for name, event in events.items()}
        fourth = trial.approval(s.receipt, plans, s.lines)
        trial.replace([second, fourth])
        run = s.started("push")
        view, _, _ = trial.follow(run)
        lines = s.lines_of(run, "test[0]")
        s.check(view["status"] == OK and view["run"]["commit"] == pushed and lines[:1] == ["version four"], f"the approved push runs by itself: {view['status']} {lines}")
        s.check(finished("pull_request", "version four") == view["run"]["enrollment"], "and so does the open pull request")
        s.check(waiting() == [], f"no push waits any more: {waiting()}")
        fourth["expires_ms"] += 3_600_000
        trial.replace([second, fourth])
        quiet(10, "a renewed approval repeats no push")
        trial.replace([fourth])
        finished("pull_request", "version four")
        quiet(5, "other approvals repeat no push that has run")


@case("repositories.yml", ["turn taken"])
def repositories(s):
    """Three repositories share the sandboxes of one server in the order of their pushes."""
    trial = s.trial
    sessions = [s] + [Session(trial, s.receipt, s.case, s.name + suffix) for suffix in ("-b", "-c")]
    for other in sessions[1:]:
        create(trial, other.name)
    with trial.serve():
        for other in sessions[1:]:
            other.prepare()
    approvals = []
    for each in sessions:
        trial.focus(each.name, each.file)
        approvals.append(trial.approval(each.receipt, each.plans, each.lines))
    trial.enroll(s.receipt, approvals)

    def use(each):
        trial.focus(each.name, each.file)
        trial.identify()

    def in_turn(cancelled=None):
        """One push to each repository. Every job runs, but never more at once than the server has slots."""
        runs = []
        for each in sessions:
            use(each)
            each.push()
            runs.append(each.started())
        if cancelled:
            use(cancelled)
            run = runs[sessions.index(cancelled)]
            status, _ = trial.request(f"{trial.actions}/runs/{run}/cancel?attempt=1", {}, raw=True)
            s.check(status < 300, f"a waiting run can be cancelled: {status}")
        spans = []
        for each, run in zip(sessions, runs):
            use(each)
            view, _, _ = trial.follow(run)
            if each is cancelled:
                s.check(view["status"] == "cancelled" and not view.get("timings"), f"{each.name} ended before its turn: {view['status']}")
                continue
            each.expect(run, view, {"work[0]": (OK, ["turn taken"])})
            timing = view["timings"]["0"]
            spans.append((timing["started_ms"], timing["finished_ms"], each.name))
        s.check(spans == sorted(spans), f"jobs start in the order of the pushes: {[name for _, _, name in sorted(spans)]}")
        slots = trial.args.slots
        gaps = [round((later[0] - earlier) / 1000, 1) for later, earlier in
                zip(spans[slots:], sorted(end for _, end, _ in spans))]
        s.check(all(0 <= gap < 20 for gap in gaps), f"seconds from the end of a job to the start of the next: {gaps}")

    with trial.serve():
        in_turn()
        in_turn(cancelled=sessions[1])
        for each in sessions:
            use(each)
            s.check(len(trial.runs()) == 2, f"{each.name} has only the runs of its own pushes")
            s.problems += [problem for problem in each.problems if each is not s]


@case("rotate.yml", ["rotated"])
def rotate(s):
    trial = s.trial

    def two_runs():
        s.push()
        running = s.started()
        s.running(running)
        s.push()
        waiting = s.started()
        time.sleep(3)
        return running, waiting

    with s.approved():
        running, waiting = two_runs()
    # Only the end of this approval differs. The restart costs the running job
    # its sandbox, but the other run still waits for one.
    with s.approved():
        view, _, _ = trial.follow(running, 150)
        s.check(view["status"] == FAILED, f"the restart ends the running run as {view['status']}")
        view, _, _ = trial.follow(waiting, 150)
        s.check(view["status"] == OK, f"the waiting run of the renewed approval ends as {view['status']}")
        running, waiting = two_runs()
    # This one allows something else, so it covers none of these runs.
    with s.approved(log_text=True):
        start = time.monotonic()
        for run, name in ((running, "running"), (waiting, "waiting")):
            view, _, _ = trial.follow(run, 150)
            s.check(view["status"] == "cancelled", f"the {name} run of the old approval ends as {view['status']}")
        say("both ended after", round(time.monotonic() - start), "s")
        s.push()
        view, _, _ = trial.follow(s.started())
        s.check(view["status"] == OK, "work under the new approval runs")


@case("boundaries.yml", ["isolated", "no metadata", "no EAI_AGAIN", "no ENOTFOUND", "no ECONNREFUSED", "no ENETUNREACH"])
def boundaries(s):
    with s.approved():
        s.push()
        run = s.started()
        view, _, _ = s.trial.follow(run, 900)
        s.expect(run, view, {
            "registry[0]": (FAILED, []),
            "github[0]": (FAILED, ["no E"]),
            "metadata[0]": (FAILED, ["no metadata"]),
            "secrets[0]": (OK, ["isolated"]),
            "tool[0]": (FAILED, []),
        })


@case("transfers.yml", events=("workflow_dispatch",))
def transfers(s):
    with s.approved():
        run, _ = s.dispatch()
        for attempt in (1, 2):
            view, _, _ = s.trial.follow(run, 600)
            s.check(view["status"] == OK, f"attempt {attempt} ends as {view['status']}")
            for job in view["jobs"]:
                say("  ", job["id"], job["state"], s.lines_of(run, job["id"])[:6])
            say("caches", json.dumps(s.trial.request(s.trial.actions + "/caches"))[:500])
            if attempt == 1:
                s.trial.request(f"{s.trial.actions}/runs/{run}/rerun", dict(submission_id=str(uuid.uuid4()), expected_attempt=1))


def pages_of(s, run, job):
    """Every page of a log, with the lines of a page that is not complete last."""
    name, cursor, pages = urllib.parse.quote(job, safe=""), 0, []
    while cursor < 80:
        status, page = s.trial.request(f"{s.trial.actions}/runs/{run}/jobs/{name}/logs?cursor={cursor}", raw=True)
        if status != 200:
            break
        page = json.loads(page)
        pages.append(page)
        if page["eof"] or not page["step"]:
            break
        cursor = page["next"]
    return pages


def text_of(pages, stream="stdout"):
    steps = {}
    for page in pages:
        shown = page.get("step") or page.get("open")
        if shown:
            steps.setdefault(shown["index"], []).extend(shown[stream]["lines"])
    return steps


@case("logs.yml")
def logs(s):
    """An approval that lets a log show all output."""
    printed = ["compiling", "green text", "progress 100%", "::add-mask::***", "password *** is hidden"]
    with s.approved(log_text=True):
        s.push()
        run = s.started()
        s.running(run)
        start = time.monotonic()
        while not (live := text_of(pages_of(s, run, "live[0]"))) and time.monotonic() - start < 20:
            time.sleep(0.3)
        page = pages_of(s, run, "live[0]")[-1]
        s.check(live == {0: printed} and page["step"] is None and not page["eof"],
                f"a reader follows a step that still runs after {time.monotonic() - start:.1f} s: {live}")
        s.check(page["open"]["label"] == "Build slowly", "the unfinished page names its step")
        view, _, _ = s.trial.follow(run, 600)
        states = {job["id"]: job["state"] for job in view["jobs"]}
        s.check(states == {"live[0]": OK, "noisy[0]": OK, "full[0]": OK, "failing[0]": FAILED, "endless[0]": "cancelled"}, states)
        live = pages_of(s, run, "live[0]")
        s.check(text_of(live) == {0: printed, 1: ["still ***"]} and text_of(live, "stderr")[0] == ["linked"], "a mask holds for later steps")
        s.check(live[-1]["eof"] and live[-1]["complete"], "a complete log ends")
        noisy = pages_of(s, run, "noisy[0]")
        s.check(text_of(noisy)[0] == [str(n) for n in range(1, 5001)], f"all 5,000 lines are readable on {len(noisy)} pages")
        s.check(text_of(noisy)[1] == ["x" * 4096 + " [cut]"], "a long line is cut")
        full = text_of(pages_of(s, run, "full[0]"))
        # Half of the pages that later steps leave: 28 at the start and the last one.
        start = 28 * 256
        s.check(full[0][:start] == [str(n) for n in range(1, start + 1)] and full[0][-1] == "9000", "a full log keeps its start and its end")
        said = full[0][start]
        missing = 9000 - start - (len(full[0]) - start - 1)
        s.check(said == f"[{missing} lines not recorded]" and full[7] == ["last step"], f"it says what is missing: {said}")
        failing = pages_of(s, run, "failing[0]")
        s.check(text_of(failing, "stderr")[0] == ["Error: boom"], f"a failed job shows its error: {text_of(failing, 'stderr')}")
        s.check(failing[0]["annotations"] == {"::error file=src/value,line=1::Broken value": 0}, failing[0]["annotations"])
        endless = pages_of(s, run, "endless[0]")
        s.check(text_of(endless)[0] == ["before the limit"], "a job over its limit keeps its last lines")
        s.check(text_of(endless, "stderr")[0] == ["Error: The job reached its time limit."], text_of(endless, "stderr"))
        s.push()
        run = s.started()
        s.running(run)
        while not text_of(pages_of(s, run, "live[0]")):
            time.sleep(0.3)
        s.trial.request(f"{s.trial.actions}/runs/{run}/cancel?attempt=1", {}, raw=True)
        view, _, _ = s.trial.follow(run, 120)
        live = pages_of(s, run, "live[0]")
        s.check(view["status"] == "cancelled" and text_of(live) == {0: printed}, f"a cancelled job keeps its last lines: {text_of(live)}")


@case("lasting.yml", ["lasted"])
def lasting(s):
    with s.approved():
        s.push()
        run = s.started()
        view, _, _ = s.trial.follow(run, 600)
        s.expect(run, view, {"work[0]": (OK, ["lasted"])})


@case("restart.yml", ["survived", "worked"])
def restart(s):
    """An operator restarts the server while a job runs."""
    with s.approved():
        s.push()
        run = s.started()
        s.running(run)
        time.sleep(4)
        start = time.monotonic()
    say("the server stopped after", round(time.monotonic() - start, 1), "s")
    with s.trial.serve():
        start = time.monotonic()
        view, _, _ = s.trial.follow(run, 150)
        say("the run ended after", round(time.monotonic() - start, 1), "s")
        s.expect(run, view, {"work[0]": (FAILED, ["Error:"])})
        s.push("short")
        run = s.started()
        view, _, _ = s.trial.follow(run)
        s.expect(run, view, {"work[0]": (OK, ["worked"])})


@case("long.yml", ["first done", "second done"])
def long(s):
    with s.approved(300):
        s.push()
        run = s.started()
        view, _, _ = s.trial.follow(run, 5400)
        s.check(view["status"] == OK, "a run longer than one hour ends as " + view["status"])
        s.expect(run, view, {"first[0]": (OK, ["first done"]), "second[0]": (OK, ["second done"])})


LOCAL = ["works ok", "SHOUT hello blue with 5 bytes", "got hello blue with 5 bytes", "about to fail", "unreachable", "action saw failure",
         "action cleanup", "job saw failure late", "job continued after failure as success", "call was skipped", "changed cleanup",
         "counted 30", "called passed with 5 bytes"]


@case("locals.yml", LOCAL, events=("push", "pull_request"))
def locals(s):
    """Composite actions of the repository itself."""
    trial = s.trial
    broken = ["about to fail", "action saw failure", "action cleanup"]
    wanted = {
        "works[0]": (OK, ["works ok"]),
        "uses-output[0]": (OK, ["got hello blue with 5 bytes"]),
        "fails[0]": (FAILED, broken + ["job saw failure late"]),
        "tolerated[0]": (OK, broken + ["job continued after failure as success"]),
        "skipped-call[0]": (OK, ["call was skipped"]),
        "changed[0]": (FAILED, ["its file has changed since the checkout", "changed cleanup"]),
        "many[0]": (OK, ["counted 30"]),
        "called[0]/inner[0]": (OK, ["called passed with 5 bytes"]),
    }
    with s.approved():
        s.push("again", "note")
        run = s.started()
        view, _, _ = trial.follow(run, 900)
        s.check(view["status"] == FAILED, "a run with failing jobs fails: " + view["status"])
        s.expect(run, view, dict(wanted, **{"works[0]": (OK, ["SHOUT hello blue with 5 bytes", "works ok"])}))
        s.check("unreachable" not in s.lines_of(run, "fails[0]"), "no step runs after a failed one without a condition")
        labels = pages_of(s, run, "works[0]")[0]["labels"]
        s.check(any(str(label).endswith(" / Pick a lane") for label in (labels.values() if isinstance(labels, dict) else labels)), f"labels: {labels}")
        s.durations(view)
        number = open_pull(s, "Another note", "one")
        run = s.started("pull_request")
        view, _, _ = trial.follow(run, 900)
        s.expect(run, view, wanted)
        s.check("SHOUT hello blue with 5 bytes" not in s.lines_of(run, "works[0]"), "an input decides about a step of the action")
        # A changed action is a changed workflow.
        trial.git("switch", "-c", "two", "main")
        action = trial.src / ".github/actions/one/action.yml"
        action.write_text(action.read_text().replace("Three steps", "Three changed steps"))
        trial.commit("change an action")
        trial.push("two")
        opened = trial.request(trial.at + "/pulls", dict(request_id=str(uuid.uuid4()), title="Action", body="", base_ref="refs/heads/main",
                                                         head_ref="refs/heads/two"))
        time.sleep(15)
        trial.git("switch", "main")
        trial.git("merge", "--ff-only", "two")
        trial.push("main")
        time.sleep(15)
        s.check({r["id"] for r in trial.runs()} == s.known, "neither the pull request nor the push starts a run")
        events = trial.request(trial.actions + "/skipped")["events"]
        found = [(event["trigger"], event["code"]) for event in events]
        # The new base also tests the first pull request again.
        wanted = [("pull_request", "definition"), ("pull_request", "unapproved"), ("push", "unapproved")]
        s.check(sorted(found[:3]) == wanted, f"the reasons: {found}")
        say("  ", number, opened.get("number"), [event["remediation"] for event in events][:2])


@case("history.yml", ["on main", "history intact", "one has 1"], events=("push", "pull_request"))
def history(s):
    """Checkouts with more than the commit itself."""
    trial = s.trial
    expected = {"push": ["described v1", "branches origin/feature origin/main ", "commits 5", "remote ''", "on main", "two: 1 changed"],
                "pull": ["branches origin/feature origin/main ", "changed note-feature ", "two: 1 changed"]}
    s.lines.extend(line for lines in expected.values() for line in lines)
    with trial.serve():
        trial.git("tag", "-a", "v1", "-m", "first")
        trial.push("refs/tags/v1")
        trial.git("switch", "-c", "feature")
        s.push("feature", "note-feature", "feature")
        trial.git("switch", "main")
        for n in range(3):
            s.push(f"main {n}", "note")
    with s.approved():
        s.push("last", "note")
        run = s.started()
        view, _, _ = trial.follow(run, 600)
        s.expect(run, view, {"all[0]": (OK, expected["push"][:5] + ["history intact"]), "two[0]": (OK, ["two: 1 changed"]), "one[0]": (OK, ["one has 1"])})
        s.durations(view)
        trial.request(trial.at + "/pulls", dict(request_id=str(uuid.uuid4()), title="Change", body="", base_ref="refs/heads/main",
                                                head_ref="refs/heads/feature"))
        run = s.started("pull_request")
        view, _, _ = trial.follow(run, 600)
        s.expect(run, view, {"all[0]": (OK, expected["pull"][:2] + ["history intact"]), "two[0]": (OK, ["two: 1 changed"]), "one[0]": (OK, ["one has 1"])})


def skipped(s, code, timeout=60):
    """Waits until the newest skipped event has this code."""
    deadline = time.monotonic() + timeout
    while True:
        events = s.trial.request(s.trial.actions + "/skipped")["events"]
        if events and events[0]["code"] == code:
            return events[0]
        assert time.monotonic() < deadline, f"no skipped event with {code}: {events[:1]}"
        time.sleep(0.5)


@case("ci.yml", events=("push", "pull_request"))
def wide(s):
    """Expressions, runner labels, original Node.js setup and the caches of a base branch, without a network."""
    trial = s.trial
    labels = sorted({label for plan in s.plans.values() for label in plan["runner_labels"]})
    s.check(labels == ["big", "self-hosted", "ubuntu-22.04"], f"the preview names the runner labels: {labels}")

    def result(trigger, same, own):
        run = s.started(trigger)
        view, _, _ = trial.follow(run, 300)
        event = "push ok" if trigger == "push" else "pull request ok"
        versions = ["22", "22.x"] if trigger == "push" else [">=20"]
        s.expect(run, view, {
            **{f"node[{n}]": (OK, [f"{version} is v22 with npm 1"]) for n, version in enumerate(versions)},
            "file[0]": (OK, ["the file selects 22.24.0", "registry https://registry.example.com"]),
            "missing[0]": (OK, ["version 20 is a failure", "Node.js could not be set up"]),
            "labels[0]": (OK, ["runs on Linux with other labels"]),
            "facts[0]": (OK, ["detached ok", "commit ok", "repository ok", event]),
            "many[0]": (OK, ["steps before this one 47"]),
            "cache[0]": (OK, [f"same {same}", f"own {own}"]),
        })
        s.durations(view)

    with s.approved(log_text=True):
        s.push()
        event = skipped(s, "unapproved")
        s.check(True, f"no approval names the labels yet: {event['code']}")
        trial.replace([trial.approval(s.receipt, s.plans, [], log_text=True, runner_labels=labels)])
        result("push", "'' from ''", "'' from ''")
        open_pull(s, "Change", "feature")
        result("pull_request", "'true' from 'push'", "'false' from 'push'")
        s.push(branch="feature")
        result("pull_request", "'true' from 'push'", "'false' from 'push'")
        trial.git("switch", "main")
        s.push()
        result("push", "'true' from 'push'", "'true' from 'push'")


@case("ci.yml")
def versions(s):
    """Gets another version of Node.js from a mirror on this host. Needs a runsc registration with a larger overlay."""
    trial, net = s.trial, Path.home() / "net"
    address = subprocess.check_output(["hostname", "-I"], text=True).split()[0]
    mirror = subprocess.Popen([sys.executable, str(net / "mirror.py"), "8443", str(net / "ca/tls.crt"), str(net / "ca/tls.key"), str(net / "www")],
                              stdout=trial.log, stderr=trial.log)
    try:
        with trial.serve():
            (trial.src / "ca.crt").write_text((net / "ca/ca.crt").read_text())
            trial.commit("add the certificate")
            trial.push("main")
        with s.approved(log_text=True, network=[dict(host="npm.mirror.test", port=8443, address=address)]):
            s.push()
            run = s.started()
            view, _, _ = trial.follow(run, 600)
            s.expect(run, view, {"node[0]": (OK, ["20 is v20 with npm 10"]), "node[1]": (OK, ["22 is v22 with npm 1"])})
            say("   ", s.lines_of(run, "node[0]")[-3:])
            s.durations(view)
    finally:
        mirror.terminate()


@case("network.yml", ["tiny works", "large file ok", "many connections ok", "nothing else is reachable", "local server ok"])
def network(s):
    """Downloads from the one server that the approval names. A mirror on this host stands in for it."""
    trial, net = s.trial, Path.home() / "net"
    address = subprocess.check_output(["hostname", "-I"], text=True).split()[0]
    forty = net / "www/forty"
    if not forty.exists():
        forty.write_bytes(os.urandom(40 << 20))
    tiny = json.loads((net / "www/tiny/index.html").read_text())["versions"]["1.0.0"]["dist"]
    package = dict(name="app", version="1.0.0", dependencies=dict(tiny="1.0.0"))
    lock = dict(name="app", version="1.0.0", lockfileVersion=3, requires=True, packages={
        "": package, "node_modules/tiny": dict(version="1.0.0", resolved=tiny["tarball"], integrity=tiny["integrity"])})
    files = {"ca.crt": (net / "ca/ca.crt").read_text(), "package.json": json.dumps(package), "package-lock.json": json.dumps(lock),
             ".npmrc": "registry=https://npm.mirror.test:8443/\n", "address": address,
             "forty.sha256": hashlib.sha256(forty.read_bytes()).hexdigest()}
    mirror = subprocess.Popen([sys.executable, str(net / "mirror.py"), "8443", str(net / "ca/tls.crt"), str(net / "ca/tls.key"), str(net / "www")],
                              stdout=trial.log, stderr=trial.log)
    try:
        with trial.serve():
            for path, content in files.items():
                (trial.src / path).write_text(content)
            trial.commit("add dependencies")
            trial.push("main")
        with s.approved(network=[dict(host="npm.mirror.test", port=8443, address=address)]):
            s.push()
            run = s.started()
            view, _, _ = trial.follow(run, 600)
            s.expect(run, view, {
                "install[0]": (OK, ["tiny works", "large file ok", "many connections ok", "nothing else is reachable"]),
                "local[0]": (OK, ["local server ok"]),
            })
            s.durations(view)
        # The same workflow without the server in its approval.
        with s.approved():
            s.push()
            run = s.started()
            view, _, _ = trial.follow(run, 600)
            s.expect(run, view, {"install[0]": (FAILED, []), "local[0]": (OK, ["local server ok"])})
    finally:
        mirror.terminate()
    refused = [line for line in (trial.root / "events.log").read_text(errors="replace").splitlines() if "not approved" in line]
    s.check(any("other.mirror.test" in line for line in refused), f"the server log names refused servers: {refused[-1:] and refused[-1][-200:]}")


@case("tools.yml", ["own tool works"])
def tools(s):
    """Needs --image with an image built from the runner image."""
    trial = s.trial
    assert trial.args.image, "this case needs an image of its own"
    with s.approved():
        s.push()
        run = s.started()
        view, _, _ = trial.follow(run)
        s.expect(run, view, {"own[0]": (OK, ["own tool works"])})
    if trial.args.root_image:
        trial.approve(dict(s.receipt, image=trial.args.root_image), s.plans, s.lines)
        try:
            with trial.serve():
                s.check(False, "the server starts with an image that runs jobs as root")
        except RuntimeError as error:
            reason = [line for line in (trial.root / "events.log").read_text(errors="replace").splitlines() if "65534" in line]
            s.check(bool(reason), f"the server refuses an image that runs jobs as root: {error}; {reason[-1:] and reason[-1][-300:]}")


@case("disk.yml", ["wrote 1.5 GiB", "wrote it again", "it is still there", "cleanup after a full disk"])
def disk(s):
    """Needs a runsc registration with an overlay of 2 GiB."""
    with s.approved():
        s.push()
        run = s.started()
        view, _, _ = s.trial.follow(run, 600)
        s.expect(run, view, {"large[0]": (FAILED, ["wrote 1.5 GiB", "wrote it again", "it is still there", "cleanup after a full disk"])})
        s.durations(view)


@case("caches.yml", ["found 0", "found 10"])
def caches(s):
    """A job with more caches than a job once had steps."""
    with s.approved():
        for found in ("found 0", "found 10"):
            s.push()
            run = s.started()
            view, _, _ = s.trial.follow(run)
            s.expect(run, view, {"caches[0]": (OK, [found])})


REFUSED = [
    ("actions/checkout@11d5960a326750d5838078e36cf38b85af677262", "actions/checkout@" + "ab" * 20, 7, "action revision absent from catalog"),
    ("actions/checkout@11d5960a326750d5838078e36cf38b85af677262", "someone/unknown-action@v1", 7, "unavailable action repository"),
    ("actions/checkout@11d5960a326750d5838078e36cf38b85af677262", "docker://alpine:3", 7, "expected a pinned action"),
    ("node-version: 22", "cache: npm", 9, "missing node-version"),
    ("runs-on: ubuntu-24.04", "runs-on: windows-latest", 5, "unsupported runner label"),
    ("runs-on: ubuntu-24.04", "runs-on: ubuntu-24.04\n    container: node:22", 6, None),
    ("runs-on: ubuntu-24.04", "runs-on: ubuntu-24.04\n    environment: production", 6, None),
    ("runs-on: ubuntu-24.04", "runs-on: ubuntu-24.04\n    permissions: {packages: write}", 6, "unsupported or elevated workflow permissions"),
    ("test -f src/value", "echo ${{ github.run_number }}", 10, "unknown condition variable"),
]


@case("pins.yml", ["node 22"])
def pins(s):
    """Actions pinned to a full commit, and definitions that no job must start for."""
    trial = s.trial
    with s.approved():
        s.push()
        run = s.started()
        view, _, _ = trial.follow(run)
        s.expect(run, view, {"pinned[0]": (OK, ["node 22"])})
        file = trial.src / ".github/workflows" / s.file
        original = file.read_text()
        trial.git("checkout", "-q", "-b", "next")
        for old, new, line, reason in REFUSED:
            assert old in original, old
            file.write_text(original.replace(old, new))
            trial.commit("try " + new.splitlines()[-1].strip()[:60])
            trial.push("next", True, "--force")
            status, body = trial.request(trial.workflow + "/plan?ref=refs%2Fheads%2Fnext", {"event": "push", "branch": "main"}, raw=True)
            answer = json.loads(body)
            found = answer.get("diagnostic", answer)
            good = status == 422 and found.get("line") and found.get("remediation") and reason in (None, found.get("reason")) and line in (None, found.get("line"))
            s.check(good, f"{new.splitlines()[-1].strip()[:60]}: {status} {json.dumps(found)[:300]}")


def nodes(trial):
    """The nodes of the server of this trial. Another trial can run beside it."""
    found = set(re.findall(rb"crab-[0-9a-f]{64}", (trial.root / "events.log").read_bytes()))
    assert found, "the log names the node of its server"
    return ["label=cellar.node=" + node.decode() for node in found]


def left_over(trial):
    """The sandboxes that the server of this trial left."""
    return [found for node in nodes(trial) for found in subprocess.check_output(
        ["docker", "ps", "-aq", "--filter", node], text=True).split()]


def starts(trial, since):
    """The sandboxes that the server of this trial started. It must have started all that it created."""
    lines = [line for node in nodes(trial) for line in subprocess.check_output(
        ["docker", "events", "--since", str(since), "--until", str(int(time.time()) + 1), "--filter", "type=container",
         "--filter", node, "--filter", "label=cellar.class=ActionSandbox", "--filter", "event=create",
         "--filter", "event=start", "--format", "{{.Action}} {{.Actor.ID}}"], text=True, timeout=10).splitlines()]
    created, started = ([line.split()[1] for line in lines if line.startswith(event + " ")] for event in ("create", "start"))
    assert sorted(created) == sorted(started), "unmatched sandbox create or start"
    return started


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "media", "receipt"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--memory", default="6400M")
    parser.add_argument("--slots", type=int, default=1)
    parser.add_argument("--port", type=int)
    parser.add_argument("--image", help="the runner image of the approvals instead of that of the receipt")
    parser.add_argument("--root-image", help="an image that the server must refuse, for the case tools")
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--count", action="store_true")
    parser.add_argument("cases", nargs="*", default=[name for name in CASES if name != "long"])
    args = parser.parse_args()
    os.umask(0o077)
    root = Path(tempfile.mkdtemp(prefix="features-", dir=os.environ["TMPDIR"]))
    say("trial", root)
    trial = Trial(args, root)
    receipt = json.loads(args.receipt.read_text())
    receipt["image"] = args.image or receipt["image"]
    trial.configure()
    runtime = json.loads(trial.server("cells", "runtime"))
    assert runtime["build"]["source_revision"] == args.source, runtime["build"]
    sessions = [Session(trial, receipt, name) for name in args.cases]
    for s in sessions:
        trial.server("repository", "create", "--owner", "team", "--name", s.name, "--prefix", "team/" + s.name)
    with trial.serve():
        trial.server("cells", "initialize-directory")
        for s in sessions:
            s.prepare()
    failed = 0
    tidy()
    for s in sessions:
        since, start = int(time.time()), time.monotonic()
        say("==", s.name)
        try:
            # Preparing the other cases left the last one selected.
            trial.focus(s.name, s.file)
            s.run_case(s)
            assert not left_over(trial), "sandboxes are left"
            say("sandboxes", len(starts(trial, since)), "all removed")
        except Exception:  # noqa: BLE001 - later cases still give evidence
            traceback.print_exc()
            s.problems.append("exception")
        failed += bool(s.problems)
        say("==", s.name, "FAILED" if s.problems else "passed", "in", round(time.monotonic() - start), "s")
        for problem in s.problems:
            say("   ", problem)
    trial.refusals()
    tidy()
    if not (failed or args.keep):
        shutil.rmtree(root)
    raise SystemExit(1 if failed else 0)


if __name__ == "__main__":
    main()
