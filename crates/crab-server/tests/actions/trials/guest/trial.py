"""A real server, storage and signed approvals for the Actions trials."""
import fcntl, json, os, re, subprocess, sys, tempfile, time, urllib.error, urllib.parse, urllib.request, uuid
from contextlib import contextmanager
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "actions"))
from qualify_process import idle_networks, ports, verified_starts  # noqa: E402,F401
from qualify_pressure import inventory  # noqa: E402,F401


def say(*parts):
    print(time.strftime("%T"), *parts, flush=True)


LANE = open(Path.home() / "trials/.lane", "a")


def tidy():
    """Drop the networks of earlier trial servers unless another trial runs beside this one."""
    try:
        fcntl.flock(LANE, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        fcntl.flock(LANE, fcntl.LOCK_SH)
        return
    found = subprocess.check_output(["docker", "network", "ls", "-q", "--filter", "label=cellar.host"], text=True).split()
    for network in found:
        subprocess.run(["docker", "network", "rm", network], capture_output=True)
    fcntl.flock(LANE, fcntl.LOCK_SH)


class Trial:
    def __init__(self, args, root):
        self.args, self.root = args, root
        self.log = (root / "events.log").open("ab")
        self.local = dict(PATH=os.environ["PATH"], HOME=str(root), TMPDIR=str(root), XDG_RUNTIME_DIR=os.environ.get("XDG_RUNTIME_DIR", ""))
        endpoint = os.environ["AWS_ENDPOINT_URL_S3"]
        assert re.fullmatch(r"http://127\.0\.0\.1:\d+", endpoint)
        self.counter, self.unavailable = None, 0
        if getattr(args, "count", False):
            listen = ports()[2]
            self.counter = subprocess.Popen([sys.executable, str(HERE / "count.py"), str(listen), endpoint.rsplit(":", 1)[1], str(root / "counts.json"),
                                             str(root / "trace"), str(getattr(args, "delay", 0))],
                                            stdout=self.log, stderr=self.log)
            endpoint = f"http://127.0.0.1:{listen}"
            deadline = time.monotonic() + 20
            while not (root / "counts.json").exists():
                assert self.counter.poll() is None and time.monotonic() < deadline, "request counter"
                time.sleep(0.1)
        self.storage = dict(self.local, AWS_REGION="us-east-1", AWS_ENDPOINT_URL=endpoint, AWS_ENDPOINT_URL_S3=endpoint, AWS_ALLOW_HTTP="true",
                            AWS_VIRTUAL_HOSTED_STYLE_REQUEST="false", AWS_EC2_METADATA_DISABLED="true",
                            AWS_ACCESS_KEY_ID=os.environ["AWS_ACCESS_KEY_ID"], AWS_SECRET_ACCESS_KEY=os.environ["AWS_SECRET_ACCESS_KEY"],
                            RUST_LOG=os.environ.get("RUST_LOG", "info"))
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.focus("project", "ci.yml")

    def requests(self):
        """The storage requests so far, by kind."""
        if not self.counter:
            return None
        time.sleep(1.2)
        return json.loads((self.root / "counts.json").read_text())

    def spent(self, before, label):
        """Report the storage requests since an earlier reading."""
        if before is None:
            return
        now = self.requests()
        delta = lambda key: {k: v - before[key].get(k, 0) for k, v in now[key].items() if v != before[key].get(k, 0)}
        say(label, "storage requests in", round(now["at"] - before["at"], 1), "s:", json.dumps(delta("methods")), json.dumps(delta("bytes")))
        for kind, count in sorted(delta("requests").items(), key=lambda item: -item[1])[:40]:
            say("    ", count, kind)

    def focus(self, name, workflow):
        """Use this repository and workflow file from now on."""
        self.name, self.file, self.repo = name, workflow, None
        self.src = self.root / ("src" if name == "project" else "src-" + name)
        self.at = "/api/repos/team/" + name
        self.actions = self.at + "/actions"
        self.workflow = self.actions + "/workflows/" + workflow

    def execute(self, *cmd, env=None, cwd=None):
        return subprocess.check_output([str(c) for c in cmd], cwd=cwd or self.root, stderr=self.log, env=env or self.local, timeout=180)

    def identity(self, name):
        self.execute("openssl", "genpkey", "-algorithm", "ED25519", "-out", name)
        return self.execute("openssl", "pkey", "-in", name, "-pubout", "-outform", "DER")[-32:].hex()

    def configure(self):
        root, args = self.root, self.args
        self.issuer = self.identity("authority.pem")
        self.executor = self.identity("executor.pem")
        self.execute("openssl", "pkcs8", "-topk8", "-nocrypt", "-in", "executor.pem", "-outform", "DER", "-out", "executor.der")
        self.execute("openssl", "req", "-x509", "-nodes", "-newkey", "ed25519", "-keyout", "ca.key", "-out", "ca.crt", "-subj", "/CN=Local",
                     "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-days", "1")
        self.execute("openssl", "req", "-new", "-newkey", "ed25519", "-nodes", "-keyout", "peer.key", "-out", "peer.csr", "-subj", "/CN=localhost")
        (root / "peer.ext").write_text("subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth,clientAuth\n"
                                       "keyUsage=critical,digitalSignature\nauthorityKeyIdentifier=keyid,issuer\n")
        self.execute("openssl", "x509", "-req", "-in", "peer.csr", "-CA", "ca.crt", "-CAkey", "ca.key", "-CAcreateserial", "-out", "peer.crt",
                     "-days", "1", "-extfile", "peer.ext")
        (root / "cells").mkdir()
        public, private, _ = ports()
        public = args.port or public
        self.origin = f"http://127.0.0.1:{public}"
        self.config = root / "server.toml"
        self.base = f"""listen = "127.0.0.1:{public}"
management_listen = "127.0.0.1:{private}"
[storage]
url = "s3://{args.bucket}/flow-{uuid.uuid4().hex}"
[cells]
durability = "object"
data_dir = {json.dumps(str(root / 'cells'))}
local_disk_limit_bytes = 34359738368
peer_advertise = "https://127.0.0.1:{private}"
peer_certificate = {json.dumps(str(root / 'peer.crt'))}
peer_private_key = {json.dumps(str(root / 'peer.key'))}
peer_ca = {json.dumps(str(root / 'ca.crt'))}
"""
        self.config.write_text(self.base)

    def server(self, *command):
        return self.execute(self.args.binary, "--config", self.config, *command, env=self.storage)

    def request(self, path, data=None, method=None, *, raw=False):
        req = urllib.request.Request(self.origin + path, method=method)
        if data is not None:
            req.add_header("Content-Type", "application/json")
            req.add_header("X-Crab-Repository-Id", self.repo)
            req.data = json.dumps(data).encode()
        try:
            with self.opener.open(req, timeout=60) as response:
                body = response.read()
                status = response.status
        except urllib.error.HTTPError as error:
            body, status = error.read(), error.code
        if raw:
            return status, body
        if status >= 400:
            raise RuntimeError(f"{method or ('POST' if data is not None else 'GET')} {path}: HTTP {status} {body[:400]!r}")
        return json.loads(body) if body else None

    @contextmanager
    def serve(self, *, kill=False):
        command = [str(self.args.binary), "--config", str(self.config), "serve"]
        if self.args.memory:
            command = ["systemd-run", "--user", "--scope", "--quiet", "-p", "MemoryMax=" + self.args.memory, *command]
        # A supervisor starts a server again that could not start because its storage was too slow.
        for attempt in range(1, 4):
            process = subprocess.Popen(command, cwd=self.root, env=self.storage, stdout=self.log, stderr=self.log)
            start = time.monotonic()
            ready = False
            while not ready and process.poll() is None:
                try:
                    self.request("/api/repos")
                    ready = True
                except (urllib.error.URLError, ConnectionError):
                    if time.monotonic() - start > 120:
                        process.kill()
                        raise TimeoutError("server startup")
                    time.sleep(0.3)
            if ready:
                break
            say("server start", attempt, "FAILED with", process.returncode, "after", round(time.monotonic() - start, 1), "s")
        else:
            raise RuntimeError("the server did not start")
        try:
            self.identify()
            say("server ready after", round(time.monotonic() - start, 1), "s")
            yield process
        finally:
            if kill:
                process.kill()
            else:
                process.terminate()
            code = process.wait(timeout=160)
            if not kill and code:
                raise RuntimeError(f"server exit {code}")

    def refusals(self):
        """How often SQLite refused a request to a Cell, and how often a page saw a 503."""
        lines = (self.root / "events.log").read_bytes().split(b"\n")
        locked = [line for line in lines if b"database is locked" in line]
        ingress = [line for line in lines if b"Cell ingress unavailable" in line]
        say("refused by a database lock:", len(locked), "of them before the handler:", sum(b"request handler failed" in line for line in locked),
            "| calls to a Cell without a reply:", len(ingress), "of them second tries:",
            sum(bool(re.search(rb"replay\S{0,24}true", line)) for line in ingress), "| page answers 503:", self.unavailable)

    def identify(self):
        found = self.request("/api/repos?owner=team&name=" + self.name)["repositories"]
        self.repo = found[0]["id"] if found else None

    def git(self, *command, check=True):
        result = subprocess.run(["git", "-C", str(self.src), "-c", "user.name=dev", "-c", "user.email=dev@example.invalid", *command],
                                env=self.local, capture_output=True, text=True, timeout=180)
        if check and result.returncode:
            raise RuntimeError(f"git {command[0]}: {result.stderr[-800:]}")
        return result.stdout.strip() if check else result

    def push(self, refspec, check=True, *options):
        return self.git("push", *options, f"{self.origin}/git/team/{self.name}.git", refspec, check=check)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-m", message)
        return self.git("rev-parse", "HEAD")

    def preview(self, ref=None, **event):
        query = "?ref=" + urllib.parse.quote(ref, safe="") if ref else ""
        return self.request(self.workflow + "/plan" + query, event)

    def approve(self, receipt, plans, log_lines, minutes=120, **options):
        """Enroll the executor for this workflow alone."""
        approval = self.approval(receipt, plans, log_lines, minutes, **options)
        self.enroll(receipt, [approval])
        return approval

    def approval(self, receipt, plans, log_lines, minutes=120, *, slots=None, commit=None, log_text=False, network=None, runner_labels=None):
        """Approve the plan of each event. A commit instead approves one manual run."""
        slots = slots or self.args.slots
        base = plans.get("pull_request") or plans.get("push") or plans["workflow_dispatch"]
        approval = {k: base[k] for k in ("repository", "owner_epoch", "plan_digest")}
        approval.update({k: receipt[k] for k in ("image", "fence_image", "catalog_sha256")})
        if commit:
            approval["commit"] = commit
        else:
            branch = dict(reference="refs/heads/main", path=".github/workflows/" + self.file)
            if "push" in plans:
                branch["on_push"] = True
            if "pull_request" in plans:
                branch.update(on_pull_request=True, include_updates=True)
            if "push" in plans and "pull_request" in plans:
                branch["push_plan_digest"] = plans["push"]["plan_digest"]
            approval["trusted_branch"] = branch
        approval.update(profile="crab-steps-v6", executor=self.executor, log_lines=log_lines,
                        expires_ms=int((time.time() + minutes * 60) * 1000), slots=slots)
        if log_text:
            approval.update(log_lines=[], log_text=True)
        if network:
            approval["network"] = network
        if runner_labels:
            approval["runner_labels"] = runner_labels
        # An older server does not know actions of other repositories.
        private = {each["repository"] for plan in plans.values() for each in plan.get("shared_actions", []) if each["private"]}
        if private:
            approval["actions"] = sorted(private)
        return approval

    def sign(self, approvals):
        """Replace the approvals of the server, as an operator does while it runs."""
        folder, wanted = self.root / "approvals", set()
        folder.mkdir(exist_ok=True)
        for index, approval in enumerate(approvals):
            document, signature = f"policy-{index}.json", f"policy-{index}.sig"
            (folder / document).write_text(json.dumps(approval))
            self.execute("openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "authority.pem", "-in", folder / document, "-out", folder / signature)
            wanted |= {document, signature}
        for file in folder.iterdir():
            if file.name not in wanted:
                file.unlink()

    def replace(self, approvals, timeout=30):
        """Sign other approvals and wait until the running server uses them."""
        def changes():
            return (self.root / "events.log").read_bytes().count(b"Actions approvals changed")
        before, start = changes(), time.monotonic()
        self.sign(approvals)
        while changes() == before:
            assert time.monotonic() - start < timeout, "the server ignores the new approvals"
            time.sleep(0.2)
        say("the server uses", len(approvals), "approvals after", round(time.monotonic() - start, 1), "s")

    def enroll(self, receipt, approvals):
        """Sign every approval and give the server all of them."""
        self.sign(approvals)
        media = self.args.media.resolve()
        image = f"image = \"{receipt['image']}\"\n" if getattr(self.args, "image", None) else ""
        self.config.write_text(self.base + f"""[cells.actions_executor]
issuer = "{self.issuer}"
approvals = {json.dumps(str(self.root / 'approvals'))}
signing_key = {json.dumps(str(self.root / 'executor.der'))}
release_key = "{receipt['release_key']}"
server_source = "{self.args.source}"
catalog = {json.dumps(str(media / 'catalog.json'))}
catalog_signature = {json.dumps(str(media / 'catalog.sig'))}
slots = {approvals[0]['slots']}
{image}""")

    def runs(self):
        return self.request(self.actions + "/runs")["runs"]

    def wait_run(self, known, trigger, timeout=90):
        """The next run that an event starts, with its latency."""
        runs, latency = self.wait_runs(known, trigger, 1, timeout)
        return runs[0], latency

    def wait_runs(self, known, trigger, count, timeout=90):
        """The next runs that an event starts, one for each workflow."""
        start = time.monotonic()
        while time.monotonic() - start < timeout:
            new = [r["id"] for r in self.runs() if r["id"] not in known and r["trigger"] == trigger]
            assert len(new) <= count, new
            if len(new) == count:
                return new, time.monotonic() - start
            time.sleep(0.5)
        raise TimeoutError(f"no {trigger} run")

    def follow(self, run, timeout=420):
        """Poll as the run page does. Record the states and any partial log page."""
        detail = f"{self.actions}/runs/{run}"
        start, states, partial = time.monotonic(), [], 0
        while time.monotonic() - start < timeout:
            status, body = self.request(detail, raw=True)
            if status == 503:
                # The page keeps what it shows and asks again.
                self.unavailable += 1
                say("  ", run[:8], "page answered 503", body[:200])
                time.sleep(1.5)
                continue
            assert status == 200, (detail, status, body[:400])
            view = json.loads(body)
            jobs = [(j["id"], j["state"]) for j in view.get("jobs", [])]
            state = (view["status"], tuple(jobs), len(view.get("executor_jobs") or []))
            if not states or states[-1][1] != state:
                states.append((round(time.monotonic() - start, 1), state))
                say("  ", run[:8], *state)
            for job, value in jobs:
                if job in (view.get("executor_jobs") or []):
                    name = urllib.parse.quote(job, safe="")
                    status, body = self.request(f"{detail}/jobs/{name}/logs?cursor=0", raw=True)
                    partial += status == 200
            if view["status"] not in ("pending", "queued", "running", "cancelling") and not view.get("executor_jobs"):
                return view, states, partial
            time.sleep(1.5)
        raise TimeoutError(f"run {run} still {states[-1]}")

    def output(self, run, job="test[0]"):
        """Every line that a reader of the log sees, by step."""
        name, cursor, steps, deadline = urllib.parse.quote(job, safe=""), 0, {}, time.monotonic() + 45
        while cursor < 200:
            page = self.request(f"{self.actions}/runs/{run}/jobs/{name}/logs?cursor={cursor}")
            step = page.get("step")
            if step:
                lines = steps.setdefault(step["index"], [])
                lines += step["stdout"]["lines"] + step["stderr"]["lines"]
            if page["eof"]:
                return steps
            if page["next"] == cursor:
                assert time.monotonic() < deadline, "log never finished"
                time.sleep(1)
            cursor = page["next"]
        raise AssertionError("log pages")

    def timeline(self, run, job="test[0]"):
        """Where the time of a job went, in seconds after its run was queued."""
        view = self.request(f"{self.actions}/runs/{run}")
        queued = view["run"]["queued_ms"]
        index = [j["id"] for j in view["jobs"]].index(job)
        timing = view["timings"][str(index)]
        at = lambda ms: None if ms is None else round((ms - queued) / 1000, 1)
        name, cursor, points = urllib.parse.quote(job, safe=""), 0, []
        while cursor < 64:
            page = self.request(f"{self.actions}/runs/{run}/jobs/{name}/logs?cursor={cursor}")
            step = page.get("step")
            if step:
                times = [t for s in ("stdout", "stderr") for t in step[s]["times_ms"] or []]
                points.append(f"step {step['index']}.{step['part']} printed until {at(max(times)) if times else '-'} recorded {at(step['recorded_ms'])}")
            if page["eof"] or not step:
                break
            cursor = page["next"]
        return [f"started {at(timing['started_ms'])}", *points, f"job ended {at(timing['finished_ms'])}", f"run ended {at(view['finished_ms'])}"]

    def checks(self, commit):
        return self.request(f"{self.at}/commits/{commit}/check-runs")

    def wait_check(self, commit, run, conclusion, timeout=60):
        start = time.monotonic()
        while time.monotonic() - start < timeout:
            listing = self.checks(commit)
            found = [c for c in listing["items"] if c.get("actions_run_id") == run]
            if found and found[0]["status"] == "completed":
                assert found[0]["conclusion"] == conclusion, found[0]
                return found[0], time.monotonic() - start
            time.sleep(0.5)
        raise TimeoutError(f"check of {run}: {listing}")

    def merge(self, number, base, head, message="Merge pull request"):
        detail = self.request(f"{self.at}/pulls/{number}")
        return self.request(f"{self.at}/pulls/{number}/merge", dict(request_id=str(uuid.uuid4()), version=detail["version"], method="merge_commit",
                                                                base_oid=base, head_oid=head, message=message), raw=True)

    def pause(self, name):
        if self.args.hold:
            marker = self.root / name
            marker.touch()
            say("holding at", marker, "until it is removed")
            while marker.exists():
                time.sleep(1)
