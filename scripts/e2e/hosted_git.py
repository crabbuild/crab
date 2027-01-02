"""Isolated Crab Server scenario for run_serverless_git_rustfs.py.

Serve a local test identity provider. Use the real browser APIs, Git, CLI,
server and native Cells with either RustFS or Moto backing object storage.
"""

import base64
import contextlib
import hashlib
import http.client
import http.server
import json
import os
import secrets
import shutil
import signal
import socket
import ssl
import subprocess
import tempfile
import threading
import time
import urllib.parse
import uuid
from pathlib import Path


def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def encode(data):
    return base64.urlsafe_b64encode(data).decode().rstrip("=")


def certificates(run, root, prefix, algorithm):
    def openssl(*args):
        run("openssl", *args)

    ca, leaf = f"{prefix}-ca", prefix
    openssl("req", "-x509", "-newkey", algorithm, "-nodes", "-days", "1",
            "-keyout", f"{ca}.key", "-out", f"{ca}.crt", "-subj", f"/CN={ca}",
            "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "subjectKeyIdentifier=hash",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    openssl("req", "-new", "-newkey", algorithm, "-nodes", "-subj", "/CN=localhost",
            "-keyout", f"{leaf}.key", "-out", f"{leaf}.csr")
    (root / "extensions.cnf").write_text(
        "authorityKeyIdentifier=keyid,issuer\nsubjectKeyIdentifier=hash\n"
        "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth,clientAuth\n"
    )
    openssl("x509", "-req", "-in", f"{leaf}.csr", "-CA", f"{ca}.crt",
            "-CAkey", f"{ca}.key", "-CAcreateserial", "-out", f"{leaf}.crt",
            "-days", "1", "-extfile", "extensions.cnf")


@contextlib.contextmanager
def identity_provider(run, root, origin):
    run("openssl", "genrsa", "-out", "issuer.key", "2048")
    modulus = run("openssl", "rsa", "-in", "issuer.key", "-modulus", "-noout")
    public = encode(bytes.fromhex(modulus.decode().split("=")[1]))
    pending = {}

    class Provider(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass  # Authorization codes and state stay out of test output.

        def reply(self, data):
            body = json.dumps(data).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path == "/.well-known/openid-configuration":
                return self.reply(dict(
                    issuer=issuer, authorization_endpoint=issuer + "/authorize",
                    token_endpoint=issuer + "/token", jwks_uri=issuer + "/jwks",
                    response_types_supported=["code"], subject_types_supported=["public"],
                    id_token_signing_alg_values_supported=["RS256"],
                ))
            if self.path == "/jwks":
                return self.reply(dict(keys=[dict(kty="RSA", alg="RS256", use="sig",
                                                  kid="one", n=public, e="AQAB")]))
            if not self.path.startswith("/authorize?"):
                return self.send_error(404)
            params = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
            assert params["redirect_uri"] == [origin + "/auth/callback"]
            code = secrets.token_hex(16)
            actor = self.headers.get("X-Test-Actor", "alice")
            assert actor in ("alice", "bob")
            pending[code] = (params["nonce"][0], actor)
            query = urllib.parse.urlencode(dict(code=code, state=params["state"][0]))
            self.send_response(303)
            self.send_header("Location", origin + "/auth/callback?" + query)
            self.end_headers()

        def do_POST(self):
            assert self.path == "/token"
            params = urllib.parse.parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
            now = int(time.time())
            nonce, actor = pending.pop(params["code"][0])
            claims = dict(iss=issuer, aud="crab-browser", exp=now + 3600, iat=now, sub=actor + "-id",
                          preferred_username=actor.title(), nonce=nonce)
            header = dict(alg="RS256", kid="one", typ="JWT")
            message = ".".join(encode(json.dumps(v).encode()) for v in (header, claims))
            signature = run("openssl", "dgst", "-sha256", "-sign", "issuer.key", data=message.encode())
            self.reply(dict(id_token=message + "." + encode(signature), token_type="Bearer",
                            access_token=secrets.token_hex(32), expires_in=3600))

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(root / "public.crt", root / "public.key")
        server.socket = context.wrap_socket(server.socket, server_side=True)
        issuer = f"https://127.0.0.1:{server.server_port}"
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield issuer
        finally:
            server.shutdown()


class Browser:
    def __init__(self, root, host):
        self.context = ssl.create_default_context(cafile=str(root / "public-ca.crt"))
        self.host = host
        self.cookies = {}

    def request(self, path, body=None, method="GET", *, repository=None):
        headers = {"Cookie": "; ".join(f"{k}={v}" for k, v in self.cookies.items())}
        if repository is not None:
            headers["x-crab-repository-id"] = repository
        if body is not None:
            session = self.request("/api/session")
            headers.update({"Origin": f"https://{self.host}", "x-csrf-token": session["csrf"],
                            "Content-Type": "application/json"})
        with contextlib.closing(http.client.HTTPSConnection(self.host, context=self.context, timeout=45)) as c:
            c.request(method, path, None if body is None else json.dumps(body), headers)
            response = c.getresponse()
            data = response.read()
            for key, value in response.getheaders():
                if key.lower() == "set-cookie":
                    name, value = value.split(";")[0].split("=", 1)
                    self.cookies[name] = value
            if response.status == 303:
                return response.getheader("Location")
            if not 200 <= response.status < 300:
                raise ValueError(method, path.split("?")[0], response.status)
            return json.loads(data) if data else None

    def repository_id(self, repo):
        # A replica may see the new repository only after its next catalog refresh.
        deadline = time.monotonic() + 60
        while not (identity := next((r["id"] for r in self.request("/api/repos")["repositories"]
                                     if f'{r["owner"]}/{r["name"]}' == repo), None)):
            if time.monotonic() > deadline:
                raise RuntimeError("The new repository is missing from the catalog")
            time.sleep(0.2)
        return identity

    def allow_rewrites(self, repo, patterns):
        identity = self.repository_id(repo)
        rule = dict(id=str(uuid.uuid4()), name="Disposable branches", target="branch",
                    enforcement="active", include=patterns, exclude=[], force_pushes="allow",
                    restrict_creations=False, restrict_deletions=False, require_pull_request=False,
                    required_approvals=0, required_code_owner_reviews=False, required_checks=[],
                    required_integrations=[])
        self.request(f"/api/repos/{repo}/rulesets", dict(expected_version=0, rulesets=[rule]),
                     "PUT", repository=identity)

    def sign_in(self, issuer, origin, actor="alice"):
        target = self.request("/auth/login?return_to=%2F")
        assert target.startswith(issuer + "/authorize?")
        authority = urllib.parse.urlsplit(issuer).netloc
        with contextlib.closing(http.client.HTTPSConnection(authority, context=self.context, timeout=10)) as c:
            c.request("GET", target[len(issuer):], headers={"X-Test-Actor": actor})
            callback = c.getresponse().getheader("Location")
        assert callback.startswith(origin + "/auth/callback?")
        self.request(callback[len(origin):])
        self.actor = self.request("/api/profile", dict(
            request_id=str(uuid.uuid4()), handle=actor, name=actor.title()), "POST")["id"]
        if actor == "alice":
            self.team = str(uuid.uuid4())
            self.request("/api/organizations", dict(id=self.team, handle="engineering",
                                                    name="Engineering", description=""), "POST")
        return self.issue_token("CLI test", ["repo", "read:org"])

    def issue_token(self, name, scopes):
        session = self.request("/api/session")
        result = self.request("/api/personal-access-tokens", dict(
            name=name, scopes=scopes, expires_in_days=7,
            request_id=str(uuid.uuid4()), expected_sign_in_id=session["sign_in_id"],
        ), "POST")
        return result["credential"]


def destination_proxy(recovered_endpoint, endpoint, bucket):
    """Only the replacement bucket may satisfy requests after a root copy."""
    return f"""{recovered_endpoint} {{
 bind 127.0.0.1
 @destination path /{bucket} /{bucket}/*
 handle @destination {{
  reverse_proxy {endpoint}
 }}
 handle {{
  respond 403
 }}
}}"""


def hosted_round_trip(root, env, binary, *, scenario=None, run_client=subprocess.run,
                      benchmark=None, observe=None, server_stderr=subprocess.DEVNULL, nodes=1,
                      disk_gib=32, durability=None):
    durability_setting = f'durability = "{durability}"' if durability else ""
    with contextlib.ExitStack() as stack:
        def run(*args, cwd=root, data=None):
            runner = run_client if args[0] == "crab" else subprocess.run
            return runner(args, cwd=cwd, env=env, input=data, capture_output=True,
                          timeout=120, check=True).stdout

        def start(*args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, isolate=False):
            child = subprocess.Popen(args, cwd=root, env=env, stdout=stdout, stderr=stderr,
                                     start_new_session=isolate)

            def stop():
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait()

            stack.callback(stop)
            return child

        # The private Cell peer requires Ed25519. Browser clients and Git use a separate CA.
        certificates(run, root, "peer", "ed25519")
        certificates(run, root, "public", "rsa:2048")
        public, private = port(), port()
        host = f"127.0.0.1:{port()}"
        origin = f"https://{host}"
        issuer = stack.enter_context(identity_provider(run, root, origin))
        (root / "state").write_bytes(secrets.token_bytes(48))

        transfer_setting = ""
        transfers = []
        if scenario == "direct-lfs":
            # Only clients use this origin. Server and Cellar traffic never
            # reaches it. Reject forwarded credentials and unsigned actions.
            store = f"https://127.0.0.1:{port()}"
            internal_host = f"127.0.0.1:{port()}"
            internal = f"http://{internal_host}"
            origin_reads = []
            transfer_setting = f'lfs_transfer_origin = "{store}"'
            (root / "Storefile").write_text(f"""{{
 admin off
 auto_https off
}}
{internal} {{
 bind 127.0.0.1
 log {{
  output stdout
  format json
 }}
 @other not path */lfs/objects/* */lfs/receipts/*
 log_skip @other
 reverse_proxy {env["AWS_ENDPOINT_URL"]}
}}
{store} {{
 bind 127.0.0.1
 tls "{root}/public.crt" "{root}/public.key"
 log {{
  output stdout
  format json
 }}
 @signed {{
  query X-Amz-Expires=300
  not header Authorization *
  not header Cookie *
 }}
 handle @signed {{
  reverse_proxy {env["AWS_ENDPOINT_URL"]}
 }}
 handle {{
  respond 403
 }}
}}
""")
            service = start("caddy", "run", "--config", root / "Storefile",
                            "--adapter", "caddyfile", stdout=subprocess.PIPE)

            env.update(AWS_ENDPOINT_URL=internal, AWS_ENDPOINT_URL_S3=internal)

            def observe_transfers():
                # Keep only counts and sizes. Never persist signed queries.
                first_download = False
                for line in service.stdout:
                    event = json.loads(line)
                    if "request" in event:
                        method = event["request"]["method"]
                        target = urllib.parse.urlsplit(event["request"]["uri"])
                        if event["request"]["host"] == internal_host:
                            if not first_download and method == "GET":
                                origin_reads.append(event["size"])
                            continue
                        if method == "GET":
                            first_download = True
                        if method == "PUT":
                            headers = urllib.parse.parse_qs(target.query).get("X-Amz-SignedHeaders", [""])[0]
                            if ("/.crab/http-server/v1/lfs-staging/" not in target.path or
                                    not {"if-none-match", "x-amz-checksum-sha256"} <= set(headers.split(";"))):
                                method = "invalid upload scope"
                        transfers.append((method, event["status"], event.get("bytes_read", 0), event["size"]))

            threading.Thread(target=observe_transfers, daemon=True).start()

        def configure(path, api, management, data):
            path.write_text(f'''listen = "127.0.0.1:{api}"
management_listen = "127.0.0.1:{management}"
[storage]
url = "s3://crab-test/repositories"
{transfer_setting}
[cells]
{durability_setting}
data_dir = "{data}"
local_disk_limit_bytes = {disk_gib * 1024**3}
peer_advertise = "https://127.0.0.1:{management}"
peer_certificate = "{root}/peer.crt"
peer_private_key = "{root}/peer.key"
peer_ca = "{root}/peer-ca.crt"
[auth]
provider = "oidc"
issuer = "{issuer}"
client_id = "crab-browser"
public_url = "{origin}"
state_key_file = "{root}/state"
''')

        primary = root / "server.toml"
        configure(primary, public, private, root / "cells")
        # A restarted node keeps its addresses, because they are its identity.
        peers = [(root / f"node-{number}.toml", port()) for number in range(1, nodes)]
        for config, api in peers:
            configure(config, api, port(), config.with_suffix(""))
        # Lose the success response after the real server publishes each
        # organization repository. The CLI must verify its receipt before cloning.
        drop_created = ""
        if scenario in ("collaboration", "repo-admin"):
            drop_created = f""" reverse_proxy /api/v3/orgs/engineering/repos 127.0.0.1:{public} {{
  @created status 201
  handle_response @created {{
   respond 502
  }}
 }}
"""
        upstream = f"127.0.0.1:{public}"
        if scenario == "failover":
            secondary = port()
            upstream += f""" 127.0.0.1:{secondary} {{
  lb_policy first
  fail_duration 3s
  lb_try_duration 2s
 }}"""
        elif peers:
            # Requests reach any node, as behind a Service. Nodes route them to owners.
            upstream += "".join(f" 127.0.0.1:{api}" for _, api in peers) + """ {
  fail_duration 3s
  lb_try_duration 5s
 }"""
        recovery_proxy = ""
        if scenario == "interop":
            import hosted_interop
            # A fresh clone must never satisfy a pointer from the original bucket.
            recovered_endpoint = f"http://127.0.0.1:{port()}"
            recovery_proxy = destination_proxy(recovered_endpoint, env["AWS_ENDPOINT_URL"],
                                               hosted_interop.RECOVERED_BUCKET)
        access_log = "log {\n  output stdout\n  format json\n }" if observe else ""
        (root / "Caddyfile").write_text(f'''{{
 admin off
 auto_https off
}}
{origin} {{
 bind 127.0.0.1
 tls "{root}/public.crt" "{root}/public.key"
 {access_log}
{drop_created} reverse_proxy {upstream}
}}
{recovery_proxy}
''')
        env.update(SSL_CERT_FILE=str(root / "public-ca.crt"), AWS_VIRTUAL_HOSTED_STYLE_REQUEST="false")
        server = [binary, "--config", primary]
        proxy = start("caddy", "run", "--config", root / "Caddyfile",
                      stdout=subprocess.PIPE if observe else subprocess.DEVNULL)
        if observe:
            observe(proxy.stdout)
        browser = Browser(root, host)

        def launch(config, executable):
            return start(executable, "--config", config, "serve", stderr=server_stderr, isolate=bool(benchmark))

        def serve(executable=binary):
            app = launch(primary, executable)
            deadline = time.monotonic() + 60
            while True:
                if app.poll() is not None or proxy.poll() is not None:
                    raise RuntimeError("Crab Server or Caddy exited during startup")
                try:
                    browser.request("/api/session")
                    return app
                except ssl.SSLError:
                    raise
                except (OSError, ValueError):
                    if time.monotonic() > deadline:
                        raise
                    time.sleep(0.3)

        if scenario == "interop":
            initial, original, prepared = hosted_interop.seed(root, run, server, env["AWS_ENDPOINT_URL"])

        app = serve()
        run(*server, "cells", "initialize-directory")
        run(*server, "cells", "prepare-security-audit")
        run(*server, "accounts", "prepare-security-audit")
        run(*server, "accounts", "prepare-credentials")

        def ready(peer, api):
            deadline = time.monotonic() + 60
            status = None
            while peer.poll() is None and time.monotonic() < deadline:
                try:
                    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", api, timeout=5)) as c:
                        c.request("GET", "/api/session", headers={"Host": host})
                        status = c.getresponse().status
                        if status == 200:
                            return peer
                except OSError:
                    pass
                time.sleep(0.3)
            if peer.poll() is not None:
                raise RuntimeError(f"Crab Server exited before readiness (exit {peer.returncode})")
            raise RuntimeError(f"Crab Server readiness timed out after 60s (last HTTP status {status})")

        def join(config, api, executable=binary):
            """Add a distinct Cellar node with the same public URL and isolated bucket."""
            return ready(launch(config, executable), api)

        fleet = [join(*peer) for peer in peers]

        def node(number):
            return (app, *fleet)[number]

        def rejoin(number):
            nonlocal app
            if number:
                fleet[number - 1] = join(*peers[number - 1])
            else:
                app = join(primary, public)

        def failover():
            # The first node has to own the repository before the second one starts.
            configure(root / "secondary.toml", secondary, port(), root / "secondary")
            join(root / "secondary.toml", secondary)
            if app.poll() is not None:
                raise RuntimeError("Repository owner exited before the failover probe")
            app.kill()
            app.wait(timeout=10)

        if scenario == "web-login":
            home, client = isolated_client(root, env)
            client["PLAYWRIGHT_BROWSERS_PATH"] = os.environ["PLAYWRIGHT_BROWSERS_PATH"]
            script = Path(__file__).resolve().with_name("hosted_device.mjs")
            with subprocess.Popen(["node", script, origin], cwd=home, env=client) as scenario:
                try:
                    deadline = time.monotonic() + 180
                    while not (home / "approved").exists():
                        if scenario.poll() is not None or time.monotonic() > deadline:
                            raise RuntimeError("Browser scenario did not reach approval")
                        time.sleep(0.1)
                    app.terminate()
                    app.wait(timeout=30)
                    serve()
                    (home / "restarted").touch()
                    if scenario.wait(timeout=240):
                        raise RuntimeError("Browser scenario failed after restart")
                finally:
                    if scenario.poll() is None:
                        scenario.kill()
            return
        if benchmark:
            # Each restored root gets its own bucket-only proxy. A second
            # restore must never route through the first bucket's guard.
            storage_endpoint = env["AWS_ENDPOINT_URL"]

            def restrict_storage(destination):
                address = f"127.0.0.1:{port()}"
                endpoint = "http://" + address
                route = destination_proxy(endpoint, storage_endpoint,
                                          urllib.parse.urlsplit(destination).netloc)
                proxy_file = root / "Restorefile"
                proxy_file.write_text("{\n admin off\n auto_https off\n}\n" + route)
                guard = start("caddy", "run", "--config", proxy_file, "--adapter", "caddyfile")
                deadline = time.monotonic() + 10
                while True:
                    try:
                        with contextlib.closing(http.client.HTTPConnection(address, timeout=2)) as probe:
                            probe.request("GET", "/crab-test")
                            assert probe.getresponse().status == 403
                        break
                    except OSError:
                        if guard.poll() is not None or time.monotonic() > deadline:
                            raise
                        time.sleep(0.1)
                env.update(AWS_ENDPOINT_URL=endpoint, AWS_ENDPOINT_URL_S3=endpoint)

            def restart(executable, *, offline=None, crash=False, after_crash=None, keep_disks=False):
                nonlocal app, fleet
                servers = (app, *fleet)

                def group_members():
                    # Read only process group IDs. A signal probe can report
                    # EPERM for a sandboxed child even as it is exiting.
                    groups = subprocess.check_output(["ps", "-axo", "pgid="], timeout=5)
                    owned = {node.pid for node in servers}
                    return sum(int(group) in owned for group in groups.split())

                if crash and group_members() <= len(servers):
                    raise RuntimeError("Expected a live worker before process loss")
                abrupt = crash or after_crash is not None
                for node in servers:
                    node.send_signal(signal.SIGKILL if abrupt else signal.SIGTERM)
                # A fresh process can recover even when its predecessor failed
                # to drain. Check every shutdown before accepting a restart.
                exits = [node.wait(timeout=120) for node in servers]
                expected = -signal.SIGKILL if abrupt else 0
                if crash:
                    # Only the server received SIGKILL. Probe each private
                    # process group to catch workers that ignored parent loss.
                    deadline = time.monotonic() + 10
                    while group_members():
                        if time.monotonic() >= deadline:
                            raise RuntimeError("Server process group still occupied after crash")
                        time.sleep(0.1)
                if after_crash:
                    if not keep_disks:
                        # No surviving follower disk may help a bucket-only restore.
                        lost = Path(tempfile.mkdtemp(prefix="lost-", dir=root))
                        for directory in [root / "cells", *(path.with_suffix("") for path, _ in peers)]:
                            directory.rename(lost / directory.name)
                    # Let the old serving leases expire before reusing the peer addresses.
                    expires = time.monotonic() + 10
                    after_crash()
                    time.sleep(max(0, expires - time.monotonic()))
                # A node may have already fenced itself. Collect the offline
                # evidence with all processes stopped, but never pass that run.
                if any(code != expected for code in exits):
                    raise RuntimeError(f"Crab Server shutdown failed before restart: {exits}")
                # A full-root copy needs a stopped writer set. Keep this
                # interval outside the measured time to process readiness.
                if offline and (destination := offline()):
                    restrict_storage(destination)
                started = time.perf_counter()
                if abrupt and peers:
                    # Recovery can need a peer's log before any public
                    # listener is ready. Start all peer transports first.
                    app = launch(primary, executable)
                    fleet = [launch(config, executable) for config, _ in peers]
                    ready(app, public)
                    for node, (_, api) in zip(fleet, peers, strict=True):
                        ready(node, api)
                    browser.request("/api/session")
                else:
                    app = serve(executable)
                    fleet = [join(*peer, executable) for peer in peers]
                return round((time.perf_counter() - started) * 1000, 3)

            credential = browser.sign_in(issuer, origin)
            benchmark(root, env, browser, credential, restart)
            return
        credential = browser.sign_in(issuer, origin)
        if scenario == "interop":
            def migrate(phase, generation=None):
                return hosted_interop.migrate(root, run, phase, generation)

            def restore(tips):
                assert tips[0] == initial
                app.terminate()
                assert app.wait(timeout=120) == 0
                # SIGTERM preserves ownership. Allow SERVING_LEASE in
                # cells/runtime.rs to expire before starting an offline writer.
                expires = time.monotonic() + 10
                hosted_interop.offline(root, run, tips, env["AWS_ENDPOINT_URL"], recovered_endpoint)
                time.sleep(max(0, expires - time.monotonic()))
                hosted_interop.rebuild(run, server, env["AWS_ENDPOINT_URL"], original)
                # Restore the catalog and Cells from the same object root on an empty disk.
                configure(primary, public, private, root / "replacement")
                serve()

            return exercise(root, env, browser, credential, scenario=scenario,
                            run_client=run_client, restore=restore, migration=(prepared, migrate))
        if scenario in ("collaboration", "repo-admin", "discussions", "discovery", "planning", "releases"):
            from hosted_collaboration import collaborate
            bob = Browser(root, host)
            second = bob.sign_in(issuer, origin, "bob")
            collaborate(root, env, browser, credential, bob, second, scenario=scenario, run_client=run_client)
        else:
            exercise(root, env, browser, credential, scenario=scenario, run_client=run_client,
                     failover=failover if scenario == "failover" else None, fleet=(nodes, node, rejoin))
            if scenario == "direct-lfs":
                model_size = 129 * 1024 * 1024
                # Only Git receive should GET bytes. Staging, copy and the
                # first clone use checksum HEADs without a receipt lookup.
                assert origin_reads == [model_size], origin_reads
                assert sum(m == "PUT" and status == 200 and sent == model_size
                           for m, status, sent, _ in transfers) == 1, transfers
                assert all(method in ("GET", "PUT") and status == 200
                           for method, status, _, _ in transfers), transfers
                assert sum(m == "GET" and status == 200 and received == model_size
                           for m, status, _, received in transfers) >= 3, transfers
                staged = json.loads(run("aws", "--endpoint-url", env["AWS_ENDPOINT_URL"],
                                        "s3api", "list-objects-v2", "--bucket", "crab-test",
                                        "--prefix", "repositories/.crab/http-server/v1/lfs-staging/",
                                        "--max-keys", "1", "--no-paginate"))
                assert not staged.get("Contents"), "Completed upload left staging data"
                print("Verified signed transfers without Crab credentials", transfers, flush=True)


def isolated_client(root, env):
    # The actual client gets no object-store credentials, session cookie or server configuration.
    home = root / "client"
    home.mkdir()
    (home / ".env").write_text("HTTPS_PROXY=http://127.0.0.1:1\nCRAB_LOG=trace\n")
    client = {k: v for k, v in env.items() if k.startswith("GIT_") or k in (
        "PATH", "CRAB_NO_KEYCHAIN", "SSL_CERT_FILE", "NO_PROXY",
    )}
    client.update(HOME=str(home), TMPDIR=str(home), GIT_SSL_CAINFO=env["SSL_CERT_FILE"])
    return home, client


def exercise(root, env, browser, credential, *, scenario, run_client, failover=None, restore=None, migration=None,
             fleet=None):
    token = credential["token"]
    credentials = [token.encode(), b"X-Amz-Signature="]
    home, client = isolated_client(root, env)

    def run(*args, cwd=home, data=None, fail=False):
        started = time.monotonic()
        result = run_client(args, input=data, cwd=cwd, env=client, capture_output=True, timeout=120)
        if args[:3] == ("crab", "repo", "create"):
            print(f"Create command took {time.monotonic() - started:.2f}s (exit {result.returncode})", flush=True)
        if any(secret in result.stdout or secret in result.stderr for secret in credentials):
            raise AssertionError("Credential disclosed by child process")
        if bool(result.returncode) != fail:
            raise AssertionError((args, result.returncode, result.stdout[:500], result.stderr[:500]))
        return result.stdout

    def cli(*args, fail=False, **kwargs):
        print("crab", *args, "(expect failure)" if fail else "", flush=True)
        output = run("crab", *args, "--json", fail=fail, **kwargs)
        result = json.loads(output)
        assert result["schema"] == "server." + ".".join(args[:2])
        return result["error"] if fail else result["data"]

    def login(value, fail=False):
        return cli("auth", "login", "--hostname", browser.host, "--with-token",
                   data=value.encode(), fail=fail)

    assert login(token)["login"] == "alice"
    login("invalid", fail=True)
    assert cli("auth", "status")["login"] == "alice"
    assert json.loads(run("crab", "api", "user"))["login"] == "alice"
    viewer = run("crab", "api", "graphql", "--input", "-",
                 data=b'{"query":"query { viewer { login } }"}')
    assert json.loads(viewer)["data"]["viewer"]["login"] == "alice"

    def revoke(record):
        browser.request("/api/personal-access-tokens/" + record["id"], {}, "DELETE")

    if scenario == "interop":
        from hosted_interop import exercise_interop
        return exercise_interop(home, run, cli, browser, restore, *migration)
    if scenario == "node-loss":
        from hosted_node_loss import survive_node_loss
        return survive_node_loss(home, client, cli, *fleet)
    if scenario in ("team", "failover"):
        from hosted_team import exercise_team

        def recover(writer, expected):
            failover()
            started = time.monotonic()
            # Retry only the read probe while the failed owner's leases expire.
            while time.monotonic() - started < 90:
                result = subprocess.run(["git", "ls-remote", "origin", "refs/heads/main"],
                                        cwd=writer, env=client, capture_output=True, timeout=30)
                if any(secret in result.stdout or secret in result.stderr for secret in credentials):
                    raise AssertionError("Credential disclosed by recovery probe")
                if result.returncode == 0:
                    assert result.stdout.strip() == expected + b"\trefs/heads/main"
                    print(f"Git read recovered in {time.monotonic() - started:.2f}s", flush=True)
                    return
                time.sleep(1)
            raise RuntimeError("Git access did not recover after owner loss")

        exercise_team(home, run, cli, recover if failover else None)
        return
    if scenario in ("publication", "direct-lfs"):
        from hosted_publication import publish
        publish(home, run, cli, revoke, credential, direct=scenario == "direct-lfs")
        return
    if scenario == "auth-only":
        replacement = browser.issue_token("CLI rotation", ["read:org"])
        credentials.append(replacement["token"].encode())
        login(replacement["token"])
        revoke(credential)
        assert cli("auth", "status")["scopes"] == ["read:org"]
        cli("auth", "logout")
        cli("auth", "status", fail=True)
        login(replacement["token"])
        revoke(replacement)
        cli("auth", "status", fail=True)
        run("crab", "api", "user", fail=True)
        cli("auth", "logout")
        cli("auth", "status", fail=True)
        return

    cli("repo", "create", "demo", fail=True)
    cli("repo", "create", "missing/demo", "--private", fail=True)
    assert not cli("repo", "list")["items"]
    created = cli("repo", "create", "demo", "--private", "--clone")
    assert created["nameWithOwner"] == "alice/demo" and created["visibility"] == "private"
    cli("repo", "create", "demo", "--private", fail=True)
    team = "engineering/tools"
    assert cli("repo", "create", team, "--private")["nameWithOwner"] == team
    assert [r["nameWithOwner"] for r in cli("repo", "list", "engineering")["items"]] == [team]
    assert [r["nameWithOwner"] for r in cli("repo", "list")["items"]] == ["alice/demo"]
    # An occupied local path must leave the confirmed server-side creation intact.
    (home / "docs").write_text("keep")
    partial = cli("repo", "create", "docs", "--public", "--clone", "--description",
                  "Public guide", fail=True)
    assert partial["details"]["outcome"] == "created"
    assert partial["details"]["retry"] == ["crab", "repo", "clone", f"{browser.host}/alice/docs"]
    assert (home / "docs").read_text() == "keep"
    public = cli("repo", "view", "alice/docs")
    assert public["visibility"] == "public" and public["description"] == "Public guide"
    limited = cli("repo", "list", "--limit", "1")
    assert len(limited["items"]) == 1 and limited["hasMore"]
    rest = cli("repo", "list", "--after", limited["next"])
    assert not rest["hasMore"] and len(rest["items"]) == 1
    assert {page["items"][0]["nameWithOwner"] for page in (limited, rest)} == {"alice/demo", "alice/docs"}
    private = cli("repo", "list", "--visibility", "private", "--source", "--no-archived")
    assert [row["nameWithOwner"] for row in private["items"]] == ["alice/demo"]
    clone_url = f"https://{browser.host}/alice/demo.git"
    assert cli("repo", "view", "alice/demo")["cloneUrl"] == clone_url
    key = f"credential.https://{browser.host}.helper"
    cli("auth", "setup-git")
    installed = run("git", "config", "--global", "--null", "--get-all", key)
    reset, helper, end = installed.split(b"\0")
    assert not reset and not end and helper
    # Recreate the v2.0.0-alpha.4 helper. current_exe can name the test
    # symlink on macOS and its target on Linux. Keep the installed reset.
    binary = root / "crab"
    paths = (path.as_posix().replace("'", "'\"'\"'") for path in (binary, binary.resolve()))
    quoted = next(path for path in paths if f"'{path}'".encode() in helper)
    old = f"!'{quoted}' auth git-credential --hostname '{browser.host}'"
    assert helper != old.encode()
    run("git", "config", "--global", "--fixed-value", "--replace-all", key, old, helper.decode())
    run("git", "config", "--global", "--add", key, "cache")
    cli("auth", "setup-git", fail=True)
    entries = run("git", "config", "--global", "--null", "--get-all", key)
    assert entries == b"\0" + old.encode() + b"\0cache\0"
    run("git", "config", "--global", "--fixed-value", "--unset-all", key, "cache")
    for _ in range(2):
        cli("auth", "setup-git")
        assert run("git", "config", "--global", "--null", "--get-all", key) == installed
    mismatch = b"protocol=https\nhost=other.invalid\n\n"
    assert not run("crab", "auth", "git-credential", "--hostname", browser.host,
                   "get", data=mismatch)
    writer = home / "demo"

    def git(*args, fail=False):
        return run("git", *args, cwd=writer, fail=fail)

    assert git("remote", "get-url", "origin").decode().strip() == clone_url
    lfs = shutil.which("git-lfs") is not None
    if lfs:
        print("Checking Git LFS transfer", flush=True)
        git("lfs", "install")
        git("lfs", "track", "*.bin")
        (writer / "model.bin").write_bytes(os.urandom(1024 * 1024))
        git("add", ".gitattributes", "model.bin")
    (writer / "sample").write_bytes(os.urandom(25000))
    git("add", "sample")
    git("commit", "-m", "Sample")
    git("branch", "-M", "main")
    git("push", "-u", "origin", "main")
    head = git("rev-parse", "HEAD").strip()
    assert git("ls-remote", "origin", "refs/heads/main").split() == [head, b"refs/heads/main"]
    git("remote", "add", "crab", "crab://example/other")
    assert cli("repo", "view", cwd=writer)["defaultBranch"] == "main"
    cli("repo", "clone", "alice/demo", "reader")
    reader = home / "reader"
    assert (reader / "sample").read_bytes() == (writer / "sample").read_bytes()
    if lfs:
        model = (writer / "model.bin").read_bytes()
        assert git("show", "HEAD:model.bin").decode().splitlines() == [
            "version https://git-lfs.github.com/spec/v1",
            f"oid sha256:{hashlib.sha256(model).hexdigest()}",
            f"size {len(model)}",
        ]
        assert (reader / "model.bin").read_bytes() == model
    assert run("git", "rev-parse", "HEAD", cwd=reader).strip() == head
    cli("auth", "logout")
    run("git", "config", "--global", "--get-all", key, fail=True)
    git("ls-remote", "origin", fail=True)
    cli("repo", "list", fail=True)
    login(token)
    cli("auth", "setup-git")
    git("ls-remote", "origin")
    revoke(credential)
    cli("auth", "status", fail=True)
    git("ls-remote", "origin", fail=True)
    cli("repo", "clone", "alice/demo", "denied", fail=True)
    assert not (home / "denied").exists()
    cli("auth", "logout")
