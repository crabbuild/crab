#!/usr/bin/env python3
"""Recover private Agent state after process death or a stopped, versioned local RustFS backup.

Use the hosted HTTPS fixture with an installed Crab CLI and a built server.
Requires Python 3.11+, process-requirements.txt, RustFS, Caddy, OpenSSL 3,
Git, Node and the UI's Playwright Chromium. No provider or model key is used.
"""

import argparse
from contextlib import nullcontext
from functools import partial
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import tomllib
from urllib.parse import urlsplit
import uuid

import agent_validation as app
from agent_develop import CASE, Task, checkpoint, develop_peer
from project_root_backup import copy_root

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "crab/scripts/e2e"))
from benchmark_hosted_git import counted_storage
from hosted_git import Browser, hosted_round_trip, isolated_client
from run_serverless_git_rustfs import main as rustfs


REPO = "alice/restore"
API = "/api/repos/" + REPO + "/agents"


def private_connection(root, management):
    context = ssl.create_default_context(cafile=str(root / "peer-ca.crt"))
    context.load_cert_chain(root / "peer.crt", root / "peer.key")
    return http.client.HTTPSConnection(management, context=context, timeout=30)


def publication_metrics(root, listeners, lost=None):
    # An approval reaches one ingress. Counters reset on restart even
    # when the durable publishing hold survives on every restored peer.
    totals = dict(branch=0, draft=0, reservation=0, settlement=0)
    for address in listeners:
        connection = private_connection(root, address)
        try:
            connection.request("GET", "/metrics")
            response = connection.getresponse()
            assert response.status == 200, response.status
            report = response.read((2 << 20) + 1)
            assert len(report) <= 2 << 20
        finally:
            connection.close()
        samples = [line for line in report.decode().splitlines()
                   if line.startswith("crab_agent_unconfirmed_writes_total{")]
        assert len(samples) == len(totals)
        for operation in totals:
            prefix = f'crab_agent_unconfirmed_writes_total{{operation="{operation}"}} '
            value, = [int(line.removeprefix(prefix)) for line in samples if line.startswith(prefix)]
            assert value >= 0
            totals[operation] += value
    assert totals == {op: int(op == lost) for op in totals}, totals
    print(json.dumps(dict(phase="publication_metrics", peers=len(listeners), writes=totals)), flush=True)


def repository_state(resource, root, management, change=None, *, discover=False):
    connection = private_connection(root, management)
    try:
        path = f"/internal/repositories/{REPO}/{resource}"
        if change is None:
            # Repository creation can hit a different ingress. Only the first
            # lookup may wait for catalog refresh. Restored peers must agree immediately.
            deadline = time.monotonic() + 15
            while True:
                connection.request("GET", path)
                response = connection.getresponse()
                if not discover or response.status != 404 or time.monotonic() >= deadline:
                    break
                response.read()
                time.sleep(0.5)
        else:
            method = "PUT" if resource == "agent-admission" else "POST"
            connection.request(method, path, json.dumps(change), {"Content-Type": "application/json"})
            response = connection.getresponse()
        if change is not None and resource == "agent-admission":
            assert response.status == 204, response.status
            return
        assert response.status == 200, response.status
        return json.load(response)
    finally:
        connection.close()


admission = partial(repository_state, "agent-admission")


def prepare_discussions(root, listeners, *, restoring_original=False):
    index = partial(repository_state, "discussion-index", root)
    management = listeners[0]
    status = index(management)
    if status["state"] == "outdated":
        # The setup binary also serves writes after profile removal. Do
        # not advance its index to a format it cannot open on that return.
        if restoring_original:
            raise RuntimeError(
                f"Setup discussion index format {status['format']} is outdated. "
                "Use --binary built with the same index format as --upgrade-from-peer."
            )
        # Use the new server's private rebuild protocol. The old CLI
        # cannot deserialize preparation phases added by the new build.
        generation = str(uuid.uuid4())
        rebuilt = index(management, dict(action="begin", expected=status["generation"],
                                         generation=generation))
        deadline = time.monotonic() + 60
        version = 0
        while rebuilt["state"] == "building":
            assert rebuilt["generation"] == generation and time.monotonic() < deadline
            assert rebuilt["progress"]["version"] > version
            version = rebuilt["progress"]["version"]
            rebuilt = index(management, dict(action="step", generation=generation, version=version))
        assert rebuilt["state"] == "ready" and rebuilt["generation"] == generation
        print(json.dumps(dict(phase="discussion_index", previous_format=status["format"])), flush=True)
    else:
        assert status["state"] == "ready"
        rebuilt = status
    assert all(index(address) == rebuilt for address in listeners)


def qualify(root, env, browser, credential, restart, *, binary, traffic, folders, nodes, durability,
            initial, peer, model, interrupt, validation, expect_profile_change):
    home, client = isolated_client(root, env)

    def costs(phase, before):
        # Include retries and concurrent maintenance. Report counts only,
        # never request headers, object names or signed URLs.
        delta = traffic.counts - before
        keys = ("GET", "RANGE", "HEAD", "LIST", "PUT", "POST", "DELETE", "in_bytes", "out_bytes")
        print(json.dumps(dict(phase=phase, storage={k: delta[k] for k in keys})), flush=True)
        return delta

    def browser_costs(phase, before):
        # Include sign-in, reload and concurrent maintenance for both tree sizes.
        requests = costs(phase, before)
        assert 0 < requests["GET"] + requests["RANGE"] + requests["HEAD"] <= 1600
        assert requests["LIST"] <= 160 and requests["PUT"] <= 256 and requests["out_bytes"] <= 8 << 20

    def recovery_costs(phase, before, *, idle=None):
        requests = costs(phase, before)
        if idle is not None:
            # Only process loss includes an entire lease of background
            # maintenance. Keep both raw intervals and bound the excess.
            requests = requests - idle
        assert 0 < requests["GET"] + requests["RANGE"] + requests["HEAD"] <= 1024
        assert requests["LIST"] <= 128 and requests["PUT"] <= 128 and requests["out_bytes"] <= 8 << 20

    def run(*args, data=None, raw=False, pass_fds=()):
        try:
            output = subprocess.run(args, cwd=home, env=client, input=data, capture_output=True,
                                    pass_fds=pass_fds, check=True, timeout=120).stdout
        except subprocess.CalledProcessError as error:
            # Browser diagnostics can contain private text or signed URLs.
            # Only expose the failing assertion location from our driver.
            if args[0] == "node":
                frame = re.search(rb"agent_(?:develop|restore)\.mjs:\d+:\d+", error.stderr)
                status = re.search(rb"Publish failed \d{3} [a-z_]{1,64}", error.stderr)
                if frame:
                    error.add_note("Browser assertion at " + frame[0].decode())
                if status:
                    error.add_note(status[0].decode())
            raise
        return output if raw else output.decode().strip()

    run("crab", "auth", "login", "--hostname", browser.host, "--with-token",
        data=credential["token"].encode())
    run("crab", "auth", "setup-git")
    run("crab", "repo", "create", "restore", "--private", "--clone")
    git = partial(run, "git", "-C", "restore")
    git("branch", "-M", "main")
    writer = home / "restore"
    note = "note.txt"
    if folders:
        # Exercise the same shape as cells/checkout_tests.rs, reading a
        # nested path without enumerating the rest of the repository.
        for index in range(folders):
            package = writer / "packages" / str(index)
            package.mkdir(parents=True)
            (package / "index").write_text(f"package {index}")
            (package / "version").write_text("1")
        git("add", "packages")
        note = f"packages/{folders - 1}/note.txt"

    task = Task(note, validation)

    def publish(files):
        for name, contents in files.items():
            (writer / name).write_bytes(contents.encode())
        git("add", *files)
        git("commit", "-m", "Add the name form" if validation else "Change the release note")
        git("push", "origin", "main")
        return git("rev-parse", "HEAD")

    head = publish(task.before if model else {note: "Release notes\nBlue before maintenance\n"})
    if validation:
        app.verify({path: git("show", f"{head}:{path}", raw=True) for path in task.before}, "base")
    configs = [root / "server.toml", *sorted(root.glob("node-*.toml"))]
    assert len(configs) == nodes
    assert all(tomllib.loads(path.read_text())["cells"]["durability"] == durability for path in configs)
    settings = tomllib.loads(configs[0].read_text())
    listeners = [tomllib.loads(config.read_text())["management_listen"] for config in configs]
    management = listeners[0]
    identity = admission(root, management, discover=nodes > 1)
    repo = identity["repository"]
    assert identity["admission"]["occupied_slots"] == 0
    assert browser.request(API + "/capabilities")["disabled_reason"] == "disabled"
    # Give the second author a real write grant. A denial here must come
    # from the private author boundary, not a missing repository grant.
    bob = Browser(root, browser.host)
    bob.sign_in(settings["auth"]["issuer"], settings["auth"]["public_url"], "bob")
    members = "/api/repos/" + REPO + "/members"
    current = browser.request(members)
    writers = current["members"] + [dict(subject="bob-id", name="Bob", access="write")]
    browser.request(members, dict(expected_revision=current["revision"], groups=current["groups"],
                                  members=writers), "PUT", repository=repo)
    (root / "fixture").write_text("restore-fixture-only")
    profile = f"""
[[agent_profiles]]
id = "restore"
repository = "{repo}"
owner_epoch = {identity["owner_epoch"]}
provider = "deepseek-flash"
credential_file = "{root}/fixture"
retention = "Synthetic offline fixture"
max_input_tokens = {200000 if model else 16000}
max_output_tokens = 2048
max_spend_microusd = 1000
max_tool_calls = {16 if model else 2}
"""

    marker = root / "publication-interrupt"
    client["PLAYWRIGHT_BROWSERS_PATH"] = os.environ["PLAYWRIGHT_BROWSERS_PATH"]
    open_browser = partial(run, "node", Path(__file__).with_name("agent_develop.mjs"),
                           "https://" + browser.host)
    baseline = {config: config.read_text() for config in configs}
    crash = bool(model and model.crash)

    # Exercise the ordinary binary before introducing the fixture peer.
    # Capability and UI reads never submit work to the configured provider.
    if model and not interrupt and not crash:
        worker = Path(__file__).resolve().parents[3] / "packages/agent-worker"

        def configure_worker(node):
            execution = f"""
[agent_profiles.execution]
node = {json.dumps(node)}
worker_directory = {json.dumps(str(worker))}
rate_version = "offline"
input_microusd_per_million = 1000
output_microusd_per_million = 1000
actor_spend_microusd = 1000
repository_spend_microusd = 2000
"""
            for config, original in baseline.items():
                config.write_text(original + profile + execution)

        for node, enabled in [("/usr/bin/true", False), (run("node", "-p", "process.execPath"), True)]:
            startup = restart(binary, offline=partial(configure_worker, node))
            caps = browser.request(API + "/capabilities")
            assert caps["model_execution"] == enabled and not caps["source_preview"]
            assert bool(caps["profiles"]) == enabled
            assert git("ls-remote", "origin", "refs/heads/main").split()[0] == head
            open_browser("repository", "enabled" if enabled else "disabled")
            assert admission(root, management) == identity and model.calls == 0
            print(json.dumps(dict(phase="worker_preflight", enabled=enabled, startup_ms=startup)), flush=True)

    def enable():
        if interrupt:
            marker.write_text(interrupt)
        for config, original in baseline.items():
            config.write_text(original + profile)

    restart(initial, offline=enable)
    if expect_profile_change:
        prepare_discussions(root, listeners, restoring_original=True)
    caps = browser.request(API + "/capabilities")
    assert caps["model_execution"] == bool(model) and caps["source_preview"] != bool(model), caps["disabled_reason"]
    sessions = API + "/sessions"
    post = partial(browser.request, method="POST", repository=repo)
    body = dict(request_id=str(uuid.uuid4()), profile="restore", mode="ask",
                branch="refs/heads/main", expected_head=head, prompt="Read my release note")
    if model:
        model.task = task
        body.update(mode="develop", prompt=task.prompt)
        view = dict(issue=app.ISSUE if validation else None, prompt=task.prompt,
                    question=task.question, title=task.title, before=task.before,
                    after=task.after, attempts=len(task.tools))
    if crash:
        # Same pinned repository, profile, topology and observation period,
        # with no active turn. Exclude startup from the idle allowance.
        before = traffic.counts.copy()
        time.sleep(60)
        idle = costs("idle_lease", before)
        assert model.calls == 0
    if validation:
        post("/api/repos/" + REPO + "/issues", dict(request_id=str(uuid.uuid4()), **app.ISSUE))
        before = traffic.counts.copy()
        # Keep the provider blocked until Chromium sees the public stream and
        # its first tool. The private test socket carries two signals, no data.
        reader, sender = socket.socketpair()
        with reader, sender:
            reader.settimeout(30)
            model.progress = reader
            fd = sender.fileno()
            start = json.dumps(dict(view, progress=fd)).encode()
            started = json.loads(open_browser("repository", "start", data=start, pass_fds=(fd,)))
        print(json.dumps(dict(phase="streamed_tool", tool_ms=started["tool_ms"])), flush=True)
        body, accepted = started["request"], started["accepted"]
        assert body["expected_head"] == head and body["branch"] == "refs/heads/main"
        browser_costs("issue_to_review", before)
    else:
        accepted = post(sessions, body)
    session = sessions + "/" + accepted["session_id"]
    if crash:
        # Kill only this fixture's serving processes, with the third request
        # at the provider and both the read and edit already acknowledged.
        assert model.in_flight.wait(45) and not model.disconnected.is_set()
        stopped = time.monotonic()
        before = traffic.counts.copy()
        restart(initial, crash=True)
        assert model.disconnected.wait(5)
        # Leave the session alone for a full lease. No reconnect or write
        # may supply the wake that should be recovered from storage.
        time.sleep(max(0, stopped + 60 - time.monotonic()))
    deadline = time.monotonic() + 45
    target = "interrupted" if crash else "waiting" if model else "queued"
    while (detail := browser.request(session))["status"] != target:
        assert detail["status"] in ("starting", "queued", "running"), detail["status"]
        assert time.monotonic() < deadline, "Session did not reach its owner"
        time.sleep(2 if crash else 0.2)
    assert detail["source"]["commit"] == head
    if crash:
        recovery_costs("process_loss", before, idle=idle)
        print(json.dumps(dict(phase="recovered", seconds=round(time.monotonic() - stopped, 3),
                              calls=model.calls, status=detail["status"])), flush=True)
    tool = dict(tool="read_file", path=note, start=2, end=2)

    def read(phase):
        before = traffic.counts.copy()
        response = post(session + "/context", tool)
        requests = costs(phase, before)
        assert 0 < requests["GET"] + requests["RANGE"] + requests["HEAD"] <= 64
        assert requests["LIST"] <= 24 and requests["PUT"] <= 40
        assert requests["out_bytes"] <= 4 << 20
        return response

    chromium = partial(open_browser, accepted["session_id"])

    def approve():
        before = traffic.counts.copy()
        approval = json.loads(chromium("publish", interrupt or "", data=browser_task))
        browser_costs("resume_and_publish", before)
        return approval

    def published_tip(branch, draft):
        tip, name = git("ls-remote", "origin", "refs/heads/agents/*").split()
        assert name == "refs/heads/" + branch and tip != head
        pulls = "/api/repos/" + REPO + "/pulls"
        assert len(browser.request(pulls)["items"]) == int(draft)
        if draft:
            pull = browser.request(pulls + "/1")
            assert pull["draft"] and pull["head_oid"] == tip
            if validation:
                assert pull["body"] == "Refs #1\n\nValidate blank names and display the error."
        return tip

    if model:
        assert model.calls == task.waiting
        original = checkpoint(browser, session, 2 if crash else task.waiting, task, previous=initial != peer)
        browser_task = json.dumps(dict(view, check_reads=original[0][3]["type"] == "workspace_read")).encode()
        assert not git("ls-remote", "origin", "refs/heads/agents/*")
        if validation:
            app.verify({f["path"]: f["after"].encode() for f in original[1]["files"]}, "review")
        moved = head
    else:
        assert detail["tool_calls"] == 0
        page = read("initial_read")
        assert page["item"]["text"] == "Blue before maintenance"
        assert page["item"]["url"] == f"/{REPO}/blob/{head}/{note}#L2-L2"
        detail = dict(detail, tool_calls=1)

        # Make a read of the current tip observably wrong after restoration.
        moved = publish({note: "Release notes\nGreen after maintenance\n"})
        assert moved != head
    drain = dict(repository=repo, owner_epoch=identity["owner_epoch"],
                 version=identity["admission"]["version"], draining=True)
    admission(root, management, drain)
    if interrupt:
        approval = approve()
        assert model.calls == task.complete
        detail = browser.request(session)
        events, pending = checkpoint(browser, session, task.complete, task, previous=initial != peer)
        assert events[:len(original[0])] == original[0] and pending["files"] == original[1]["files"]
        assert {key: pending[key] for key in ("request_id", "revision", "digest")} == approval
        tip = published_tip(pending["branch"], interrupt == "draft")
        # The public owner committed the effect. The private journal must
        # be exactly one receipt behind before taking the stopped backup.
        assert pending["commit"] == (tip if interrupt == "draft" else None)
        assert pending["pull"] is None
        original = events, pending
        if initial == peer:
            publication_metrics(root, listeners, interrupt)
    saved = admission(root, management)
    assert saved["admission"]["publishing"] == int(bool(interrupt))
    assert saved["admission"]["draining"] and saved["admission"]["sessions"] == 1
    assert saved["admission"]["starting"] == 0

    if model:
        # A stopped source build can predate the public attempt count. The
        # replacement must report every attempt in this no-retry fixture.
        attempts = len(task.tools) if interrupt else 2 if crash else task.waiting
        if initial != peer:
            detail.setdefault("tool_calls", attempts)
            detail.setdefault("remaining_turns", 19)
        assert detail["tool_calls"] == attempts
        assert detail["remaining_turns"] == 19
        assert saved["admission"]["private_histories"] == saved["admission"]["source_pins"] == 1
        assert saved["admission"]["spend_epoch"] == identity["owner_epoch"]
        assert saved["admission"]["open_reservations_microusd"] == (239 if crash else 0)
        assert saved["admission"]["debited_microusd"] == (243 if crash else 2 * model.calls)

    def cold_config(config, prefix, approved):
        empty = root / (prefix + config.stem)
        assert not empty.exists()
        data = tomllib.loads(approved)["cells"]["data_dir"]
        restored = approved.replace(data, str(empty))
        assert tomllib.loads(restored)["cells"]["data_dir"] == str(empty)
        config.write_text(restored)

    def rejected(path, request, status):
        try:
            post(path, request)
        except ValueError as error:
            assert error.args == ("POST", path, status), error.args
        else:
            raise AssertionError(f"Expected HTTP {status} at {path}")

    def concealed(reader, paths):
        for path in paths:
            try:
                reader.request(path)
            except ValueError as error:
                assert error.args == ("GET", path, 404), error.args
            else:
                raise AssertionError("Private session remained visible")

    def verify_drain(version, state, *, drained):
        check = Path(__file__).resolve().parents[1] / "deploy/check_agent_drain.py"
        result = subprocess.run([
            sys.executable, check, REPO, "--repository", repo, "--owner-epoch", str(identity["owner_epoch"]),
            "--version", str(version), "--ca", root / "peer-ca.crt", "--cert", root / "peer.crt",
            "--key", root / "peer.key", *(arg for peer in listeners for arg in ("--peer", peer)),
        ], cwd=home, env=client, capture_output=True, timeout=120)
        assert result.returncode == (0 if drained else 1)
        report = json.loads(result.stdout)
        assert report["queue_drained"] is drained and set(report["peers"]) == set(listeners)
        for row in report["peers"].values():
            assert row["debited_microusd"] == state["debited_microusd"]
            assert row["status"] == ("empty" if drained else "pending")
            for key in ("sessions", "source_pins", "private_histories", "publishing", "open_reservations_microusd"):
                assert row["pending"].get(key, 0) == state[key]

    source = settings["storage"]["url"]
    approved = {config: config.read_text() for config in configs}
    # Backup reads always go through the counted fixture endpoint. The
    # server itself gets a different bucket-only proxy at every restore.
    backup_env = env.copy()

    def restore(*, rollback=False):
        if interrupt and not rollback:
            marker.unlink()
        before = traffic.counts.copy()
        # The sealed-page audit below reads the inventory of the final
        # serving copy. Keep the rejected candidate's evidence separate.
        candidate = root / "candidate-backup"
        artifacts = root
        if expect_profile_change and not rollback:
            candidate.mkdir()
            artifacts = candidate
        destination, proof, _ = copy_root(source, artifacts, backup_env, select_versions=True)
        backup = costs("rollback_backup" if rollback else "backup", before)
        # Two bodies and two tag reads per object plus versioning status.
        # Allow bounded retries and pagination, but never a per-key HEAD scan.
        count = proof["objects"]
        assert 4 * count <= backup["GET"] <= 4 * count + 10
        assert count <= backup["PUT"] <= count + 10
        assert 5 <= backup["LIST"] <= 10 and not backup["HEAD"] and not backup["DELETE"]
        # The whole RustFS instance is disposable. Never delete individual
        # objects while the replacement is still running.
        if rollback:
            # Both copies must select exactly the same object versions.
            inventory = "source-inventory.json"
            assert json.loads((root / inventory).read_text()) == json.loads((candidate / inventory).read_text())
        for config, original in approved.items():
            restored = original.replace(source, destination)
            assert tomllib.loads(restored)["storage"]["url"] == destination != source
            cold_config(config, "rollback-" if rollback else "cold-", restored)
        print(json.dumps(proof), flush=True)
        return destination

    lookup = API + "/submissions/" + body["request_id"]
    profiles = API + "/admin/profiles"
    if expect_profile_change:
        catalog = browser.request(profiles)["catalog"]
        calls = model.calls
    stopped = time.monotonic()
    # Only switch builds when all writers have stopped. The replacement
    # reads the copied root on empty disks, including subsequent restarts.
    startup_ms = restart(peer, offline=restore)
    if initial != peer:
        # Reading a saved proposal still works with an old discussion index,
        # but opening its draft requires the new build's native projections.
        before = traffic.counts.copy()
        prepare_discussions(root, listeners)
        costs("upgrade_preparation", before)
    if expect_profile_change:
        before = traffic.counts.copy()
        # A ready replacement with the same ID must not inherit a grant.
        assert browser.request(profiles)["catalog"] != catalog
        caps = browser.request(API + "/capabilities")
        assert caps["disabled_reason"] == "draining"
        assert [p["id"] for p in caps["profiles"] if p["model_execution"]] == ["restore"]
        assert browser.request(lookup)["session_id"] == accepted["session_id"]
        assert bob.request(API + "/capabilities")["profiles"]
        concealed(bob, [lookup, session])
        rejected(sessions, body, 409)
        assert browser.request(sessions) == []
        concealed(browser, [session, session + "/events", session + "/changes"])
        chromium("changed-profile", data=browser_task)
        if interrupt:
            rejected(session + "/publish/check", approval, 404)
            rejected(session + "/publish", approval, 404)
            assert published_tip(pending["branch"], interrupt == "draft") == tip
        else:
            answer = dict(request_id=str(uuid.uuid4()), revision=detail["revision"])
            if not crash:
                answer["choice"] = 0
            rejected(session + "/resume", answer, 404)
            assert not git("ls-remote", "origin", "refs/heads/agents/*")
            assert not browser.request("/api/repos/" + REPO + "/pulls")["items"]
        assert git("ls-remote", "origin", "refs/heads/main").split()[0] == moved
        for address in listeners:
            assert admission(root, address) == saved
        # The author's list is empty, but the original grant still owns
        # resources. The operator must not get clearance to retire it.
        verify_drain(saved["admission"]["version"], saved["admission"], drained=False)
        assert model.calls == calls
        recovery_costs("changed_profile_refusals", before)
        print(json.dumps(dict(phase="profile_refused", calls=calls, startup_ms=startup_ms,
                              pending_publication=bool(interrupt))), flush=True)
        # Never point the previous build at storage touched by its successor.
        stopped = time.monotonic()
        peer = initial
        startup_ms = restart(peer, offline=partial(restore, rollback=True))
        assert browser.request(profiles)["catalog"] == catalog and model.calls == calls
    for address in listeners:
        assert admission(root, address) == saved
    if interrupt:
        publication_metrics(root, listeners)
    assert browser.request(API + "/capabilities")["disabled_reason"] == "draining"
    assert browser.request(lookup)["session_id"] == accepted["session_id"]
    assert post(sessions, body) == accepted
    assert browser.request(session) == detail
    assert bob.request(API + "/capabilities")["profiles"]
    private = [lookup, session]
    if model:
        private.extend([session + "/events", session + "/changes"])

    concealed(bob, private)
    assert git("ls-remote", "origin", "refs/heads/main").split()[0] == moved
    if model:
        before = traffic.counts.copy()
        calls = task.complete if interrupt else task.waiting
        assert checkpoint(browser, session, 2 if crash else calls, task,
                          previous=expect_profile_change) == original and model.calls == calls
        requests = costs("restored_checkpoint", before)
        assert 0 < requests["GET"] + requests["RANGE"] + requests["HEAD"] <= 128
        assert requests["LIST"] <= 24 and requests["PUT"] <= 40 and requests["out_bytes"] <= 4 << 20
        bucket = urlsplit(tomllib.loads(configs[0].read_text())["storage"]["url"]).netloc
        suffix = f"/agents/private/v1/{repo}/{accepted['session_id']}/0"
        with (root / "verified-objects.jsonl").open() as objects:
            page_key, = [key for line in objects if (key := json.loads(line)["key"]).endswith(suffix)]

        def inspect(*args):
            return subprocess.run(["aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api",
                                   *args, "--bucket", bucket], cwd=root, env=env, capture_output=True,
                                  check=True, timeout=30).stdout

        # Replay above authenticated both pages. Inspect the stored copies
        # through the destination-only endpoint for plaintext disclosure.
        page_prefix = page_key.removesuffix("0")
        for start, contents, marker in [(0, task.prompt, b"Private restore history"),
                                        (1, task.before[task.primary], task.marker)]:
            inspect("get-object", "--key", page_prefix + str(start), "page.bin")
            sealed = (root / "page.bin").read_bytes()
            assert len(sealed) > len(contents.encode()) and marker not in sealed
    else:
        assert read("restored_read") == page
    recovery = time.monotonic() - stopped

    if not model:
        rejected(session + "/context", tool, 429)
        assert browser.request(session) == dict(detail, tool_calls=2)
    rejected(sessions, dict(body, prompt="Changed input"), 409)
    fresh = dict(body, request_id=str(uuid.uuid4()), expected_head=moved)
    rejected(sessions, fresh, 503)
    assert admission(root, management) == saved
    if crash:
        before = traffic.counts.copy()
        chromium("interrupted")
        rejected(session + "/resume", dict(request_id=str(uuid.uuid4()), revision=detail["revision"]), 409)
        assert post(sessions, body) == accepted and browser.request(session) == detail
        assert not git("ls-remote", "origin", "refs/heads/agents/*")
        assert not browser.request("/api/repos/" + REPO + "/pulls")["items"]
        assert admission(root, management) == saved and model.calls == 3
        recovery_costs("recover_unconfirmed_charge", before)
    elif model:
        if interrupt:
            # Neither a conflicting approval nor cancellation may consume
            # the restored hold. Checking can only repair existing receipts.
            before = traffic.counts.copy()
            rejected(session + "/cancel", {}, 409)
            rejected(session + "/publish/check", dict(approval, request_id=str(uuid.uuid4())), 409)
            assert admission(root, management) == saved
            assert published_tip(pending["branch"], interrupt == "draft") == tip
            expected = dict(approval=approval, receipt=dict(commit=tip, pull=1 if interrupt == "draft" else None))
            assert json.loads(chromium("check")) == expected
            assert published_tip(pending["branch"], interrupt == "draft") == tip
            assert admission(root, management)["admission"]["publishing"] == int(interrupt == "branch")
            recovery_costs("check_restored_approval", before)
            if interrupt == "branch":
                before = traffic.counts.copy()
                assert json.loads(chromium("retry")) == expected
                assert published_tip(pending["branch"], True) == tip
                recovery_costs("retry_draft", before)
        else:
            approval = approve()
        assert admission(root, management)["admission"]["publishing"] == 0
        if interrupt:
            publication_metrics(root, listeners)

        def forget_cache():
            for config in configs:
                cold_config(config, "published-", config.read_text())

        restart(peer, offline=forget_cache)
        before = traffic.counts.copy()
        chromium("recover", data=browser_task)
        events, published = checkpoint(browser, session, task.complete, task, previous=expect_profile_change)
        assert model.calls == task.complete and events[:len(original[0])] == original[0]
        assert published["files"] == original[1]["files"]
        assert published["pull"] == 1 and published["request_id"] == approval["request_id"]
        assert post(session + "/publish", approval) == dict(commit=published["commit"], pull=1)
        assert published_tip(published["branch"], True) == published["commit"]
        if interrupt:
            assert published["commit"] == tip
        branch = "refs/heads/" + published["branch"]
        git("fetch", "origin", branch)
        assert git("rev-list", "--parents", "-1", "FETCH_HEAD").split() == [published["commit"], head]
        tree = git("ls-tree", "FETCH_HEAD", "--", *task.after)
        assert all(line.startswith("100644 blob ") for line in tree.splitlines())
        assert git("diff", "--name-only", head, "FETCH_HEAD").splitlines() == sorted(task.after)
        fetched = {name: git("show", "FETCH_HEAD:" + name, raw=True) for name in task.after}
        assert fetched == {file["path"]: file["after"].encode() for file in published["files"]}
        recovery_costs("recover_publication", before)
    if model:
        expire = validation and not interrupt
        if expire:
            # Let the durable alarms retire the private state. Neither a
            # browser connection nor an explicit DELETE may wake this turn.
            remaining = detail["expires_ms"] / 1000 - time.time()
            assert 0 < remaining <= 600
            print(json.dumps(dict(phase="await_expiry", seconds=round(remaining, 2))), flush=True)
            before = traffic.counts.copy()
            time.sleep(remaining + 1)
            costs("idle_until_expiry", before)
        else:
            browser.request(session, {}, "DELETE", repository=repo)
        deadline = time.monotonic() + (150 if expire else 60)
        while True:
            state = admission(root, management)["admission"]
            if state["occupied_slots"] == state["source_pins"] == state["private_histories"] == 0:
                break
            assert time.monotonic() < deadline, state
            time.sleep(3 if expire else 0.5)
        if expire:
            concealed(browser, [session, session + "/events", session + "/changes"])
            print(json.dumps(dict(phase="expired", lag=round(time.time() - detail["expires_ms"] / 1000, 2))),
                  flush=True)
        pages = json.loads(inspect("list-objects-v2", "--prefix", page_prefix))
        assert not pages.get("Contents")
        assert state["open_reservations_microusd"] == 0
        assert state["debited_microusd"] == (243 if crash else 2 * task.complete)
    else:
        run("node", Path(__file__).with_name("agent_restore.mjs"), "https://" + browser.host,
            session, page["item"]["url"], note)
        post(session + "/cancel", {})
        rejected(session + "/context", tool, 404)
        assert admission(root, management)["admission"]["occupied_slots"] == 0
        admission(root, management, dict(drain, draining=False, version=saved["admission"]["version"]))
        second = post(sessions, fresh)
        assert second["session_id"] != accepted["session_id"]
        post(sessions + "/" + second["session_id"] + "/cancel", {})
    # Leave admission closed while taking the profile out of service.
    current = admission(root, management)
    assert current["admission"]["occupied_slots"] == 0
    version = current["admission"]["version"]
    if not current["admission"]["draining"]:
        admission(root, management, dict(drain, version=version))
        version += 1

    # Require the same closed generation on every restored ingress before removing the profile.
    verify_drain(version, current["admission"], drained=True)

    def disable():
        for config in configs:
            config.write_text(config.read_text().removesuffix(profile))

    restart(binary, offline=disable)
    assert browser.request(API + "/capabilities")["disabled_reason"] == "disabled"
    rejected(sessions, dict(fresh, request_id=str(uuid.uuid4())), 404)
    assert git("ls-remote", "origin", "refs/heads/main").split()[0] == moved
    if crash:
        assert admission(root, management)["admission"]["debited_microusd"] == 243
        assert model.calls == 3
    elif model:
        open_browser("repository", "disabled")
        pull = browser.request("/api/repos/" + REPO + "/pulls/1")
        assert pull.get("pull", pull)["draft"]
        assert git("ls-remote", "origin", branch).split() == [published["commit"], branch]
        assert model.calls == task.complete
        if validation:
            before = traffic.counts.copy()
            app.ready_for_review(browser, bob, repo, head, published["commit"], fetched)
            assert git("ls-remote", "origin", "refs/heads/main").split()[0] == head
            recovery_costs("required_check", before)
    print(json.dumps(dict(nodes=nodes, durability=durability, folders=folders, head=head, moved=moved,
                          cold_start_ms=startup_ms, stop_to_verified_read_seconds=recovery,
                          mode=body["mode"], interrupted_after=interrupt, process_loss=crash,
                          changed_peer=initial != peer, restored_original=expect_profile_change,
                          privacy="passed", metering="passed", admission="passed")), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--crab", type=Path, required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--fleet", action="store_true", help="Use three local processes with fleet durability")
    parser.add_argument("--develop-peer", type=Path, help="crab-server lib test executable for offline Pi")
    parser.add_argument("--upgrade-from-peer", type=Path,
                        help="Use an earlier Develop test build through the stopped backup")
    parser.add_argument("--expect-profile-change", action="store_true",
                        help="Require refusal on the new build, then recover a fresh copy with the old build")
    fault = parser.add_mutually_exclusive_group()
    fault.add_argument("--interrupt-after", choices=("branch", "draft"),
                       help="Copy the stopped root after this owner commits but before the Agent saves its receipt")
    fault.add_argument("--crash-during-model", action="store_true",
                       help="Kill the disposable server processes during inference after a private edit")
    parser.add_argument("--validation", action="store_true",
                        help="Check a Rust and React issue through expiry (or deletion with --interrupt-after)")
    args = parser.parse_args()
    if args.expect_profile_change and not args.upgrade_from_peer:
        parser.error("--expect-profile-change requires --upgrade-from-peer")
    if args.validation and (not args.develop_peer or args.crash_during_model):
        parser.error("--validation requires --develop-peer without --crash-during-model")
    if (args.interrupt_after or args.crash_during_model) and not args.develop_peer:
        parser.error("Fault injection requires --develop-peer")
    if args.upgrade_from_peer and not args.develop_peer:
        parser.error("--upgrade-from-peer requires --develop-peer")
    if not __debug__ or not os.getenv("PLAYWRIGHT_BROWSERS_PATH"):
        parser.error("Enable assertions and set PLAYWRIGHT_BROWSERS_PATH")
    binary = args.binary.resolve(strict=True)
    nodes = 3 if args.fleet else 1

    def peer_build(path):
        executable = path.resolve(strict=True)
        listing = subprocess.check_output([executable, "--list", "--ignored", "--exact", CASE],
                                          text=True, timeout=30)
        if f"{CASE}: test" not in listing.splitlines():
            parser.error("Build the crab-server library tests with the restore peer")
        return executable

    test = peer_build(args.develop_peer) if args.develop_peer else None
    previous = peer_build(args.upgrade_from_peer) if args.upgrade_from_peer else None
    # An upgrade shares the same config with the earlier peer. Only that
    # drill needs the bucket alias understood by builds before the rename.
    durability = "fleet" if args.fleet else ("object" if previous else "bucket")
    if previous:
        with previous.open("rb") as old, test.open("rb") as new:
            before = hashlib.file_digest(old, "sha256").hexdigest()
            after = hashlib.file_digest(new, "sha256").hexdigest()
        if before == after:
            parser.error("Upgrade qualification requires distinct Develop test builds")
        print(json.dumps(dict(phase="peer_builds", original_sha256=before, restored_sha256=after)), flush=True)

    def hosted(root, env, server, *, folders, **options):
        subprocess.run(["aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api",
                        "put-bucket-versioning", "--bucket", "crab-test",
                        "--versioning-configuration", "Status=Enabled"],
                       env=env, cwd=root, check=True, timeout=30)
        fixture = (develop_peer(root, test, previous=previous, crash=args.crash_during_model)
                   if test else nullcontext((binary, binary, None)))
        with counted_storage(root, env) as traffic, fixture as (initial, peer, model):
            trial = partial(qualify, binary=binary, traffic=traffic, folders=folders, nodes=nodes, durability=durability,
                            initial=initial, peer=peer, model=model, interrupt=args.interrupt_after,
                            validation=args.validation, expect_profile_change=args.expect_profile_change)
            hosted_round_trip(root, env, server, nodes=nodes, durability=durability,
                              observe=traffic.observe, benchmark=trial, **options)

    for folders in (0, 1200):
        with tempfile.TemporaryDirectory() as directory:
            print(json.dumps(dict(phase="setup", folders=folders)), flush=True)
            rustfs(Path(directory), args.crab.resolve(strict=True), binary,
                   hosted=partial(hosted, folders=folders))


if __name__ == "__main__":
    main()
