#!/usr/bin/env python3
"""Exercise a restored Stripe event through native Crab, Prometheus and Alertmanager."""

import argparse
from contextlib import ExitStack
import hashlib
import hmac
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import queue
import secrets
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid


def address():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return f"127.0.0.1:{listener.getsockname()[1]}"


def wait_for(description, check, seconds=90):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except (urllib.error.URLError, TimeoutError, ConnectionError):
            pass
        time.sleep(0.5)
    raise RuntimeError(f"Timed out waiting for {description}")


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def certificates(run):
    run("openssl", "req", "-x509", "-newkey", "ed25519", "-nodes", "-keyout", "ca.key",
        "-out", "ca.crt", "-subj", "/CN=Crab qualification CA", "-days", "1",
        "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    for name, usage in [("peer", "serverAuth,clientAuth"), ("scraper", "clientAuth")]:
        run("openssl", "req", "-new", "-newkey", "ed25519", "-nodes", "-keyout", name + ".key",
            "-out", name + ".csr", "-subj", f"/CN={name}")
        run("openssl", "x509", "-req", "-in", name + ".csr", "-CA", "ca.crt", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", name + ".crt", "-days", "1", "-extfile", "/dev/stdin",
            input=f"subjectAltName=DNS:crab-server-peer,IP:127.0.0.1\nextendedKeyUsage={usage}\n"
                  "keyUsage=critical,digitalSignature\nauthorityKeyIdentifier=keyid,issuer\n")


def receiver(stack):
    messages = queue.Queue()

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            messages.put(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.end_headers()

    sink = stack.enter_context(HTTPServer(("127.0.0.1", 0), Handler))
    threading.Thread(target=sink.serve_forever, daemon=True).start()
    stack.callback(sink.shutdown)
    return messages, f"http://127.0.0.1:{sink.server_port}/billing"


def notification(messages, status, timeout):
    try:
        message = messages.get(timeout=timeout)
    except queue.Empty as error:
        raise RuntimeError(f"No {status} notification, inspect process.log") from error
    alert, = message["alerts"]
    expected = {"alertname": "CrabBillingWebhookBacklog", "release": "billing",
                "namespace": "billing-test", "severity": "warning"}
    if (message["receiver"] != "billing" or message["truncatedAlerts"] or alert["labels"] != expected
            or message["status"] != status or alert["status"] != status or not alert["fingerprint"]):
        raise RuntimeError(f"Expected one release-scoped {status} notification")
    print(f"Alertmanager delivered {status}", flush=True)
    return alert["fingerprint"]


def monitoring(start, stack, rules, private, directory):
    messages, url = receiver(stack)
    manager = address()
    prometheus = address()
    (directory / "manager.yml").write_text(f"""
route:
  receiver: billing
  group_wait: 1s
  group_interval: 5s
receivers:
- name: billing
  webhook_configs:
  - url: {url}
    send_resolved: true
""")
    (directory / "prometheus.yml").write_text(f"""
global:
  scrape_interval: 5s
  evaluation_interval: 5s
rule_files: [{json.dumps(str(rules))}]
alerting:
  alertmanagers:
  - static_configs:
    - targets: ['{manager}']
scrape_configs:
- job_name: crab
  scheme: https
  tls_config:
    ca_file: ca.crt
    cert_file: scraper.crt
    key_file: scraper.key
    server_name: crab-server-peer
  static_configs:
  - targets: ['{private}']
    labels: {{namespace: billing-test, pod: billing-crab-server-a}}
  relabel_configs:
  - target_label: crab_release
    replacement: billing
""")
    start("alertmanager", "--config.file=manager.yml", "--storage.path=alertdata",
          "--cluster.listen-address=", f"--web.listen-address={manager}")
    start("prometheus", "--config.file=prometheus.yml", "--storage.tsdb.path=promdata",
          f"--web.listen-address={prometheus}")

    def age():
        path = f"http://{prometheus}/api/v1/query?query=crab_server_billing_pending_webhook_age_seconds"
        with urllib.request.urlopen(path, timeout=3) as reply:
            samples = json.load(reply)["data"]["result"]
        return float(samples[0]["value"][1]) if len(samples) == 1 else None

    wait_for("mTLS scrape of the restored webhook", lambda: (age() or 0) > 900)
    print("Prometheus scraped the backlog, waiting for the chart's five-minute hold", flush=True)
    return messages, age


def drill(args, work, stack):
    log = stack.enter_context((args.artifacts / "process.log").open("xb"))
    env = {k: v for k, v in os.environ.items() if not k.startswith(("AWS_", "RUSTFS_", "STRIPE_"))}
    env["TMPDIR"] = str(work)

    def run(*command, input=None):
        return subprocess.check_output(command, cwd=work, env=env, text=True, stderr=log, input=input, timeout=90).strip()

    def start(*command, environment=None):
        process = subprocess.Popen(command, cwd=work, env=environment or env, stdout=log, stderr=log)
        stack.callback(stop, process)
        return process

    certificates(run)
    storage, database, public, private = (address() for _ in range(4))
    endpoint = "http://" + storage
    access, secret = secrets.token_hex(8), secrets.token_hex(16)
    (work / "bucket").mkdir()
    start("rustfs", "server", "--address", storage, work / "bucket",
          environment=env | dict(RUSTFS_ACCESS_KEY=access, RUSTFS_SECRET_KEY=secret, RUSTFS_CONSOLE_ENABLE="false"))
    env.update(AWS_ACCESS_KEY_ID=access, AWS_SECRET_ACCESS_KEY=secret, AWS_REGION="us-east-1",
               AWS_ENDPOINT_URL_S3=endpoint, AWS_ALLOW_HTTP="true", AWS_VIRTUAL_HOSTED_STYLE_REQUEST="false",
               AWS_EC2_METADATA_DISABLED="true", AWS_PAGER="")
    aws = ("aws", "--endpoint-url", endpoint, "s3api")

    def ready():
        try:
            run(*aws, "list-buckets")
            return True
        except subprocess.CalledProcessError:
            return False

    wait_for("isolated RustFS", ready)
    run(*aws, "create-bucket", "--bucket", "billing")
    run(*aws, "put-bucket-versioning", "--bucket", "billing", "--versioning-configuration", "Status=Enabled")
    password = secrets.token_hex(24)
    (work / "db.env").write_text(f"POSTGRES_PASSWORD={password}\n")
    container = run("docker", "run", "--rm", "-d", "--env-file", "db.env",
                    "-p", f"{database}:5432", "postgres:17-alpine")
    stack.callback(subprocess.run, ["docker", "stop", container], stdout=log, stderr=log, check=True)
    pg = ("docker", "exec", container)

    def connected():
        if subprocess.run([*pg, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                          stdout=log, stderr=log, timeout=10).returncode:
            return False
        with socket.create_connection(("127.0.0.1", int(database.split(":")[1])), timeout=2):
            return True

    wait_for("PostgreSQL port", connected)

    def sql(statement, db="postgres"):
        return run(*pg, "psql", "-U", "postgres", "-d", db, "-v", "ON_ERROR_STOP=1", "-Atc", statement)

    key = (Path(os.environ["CRAB_BILLING_TEST_SECRETS"]) / "stripe-key").resolve()
    signing = "whsec_" + secrets.token_hex(32)
    (work / "webhook-secret").write_text(signing)
    (work / "cells").mkdir()
    (work / "server.toml").write_text(f"""
listen = "{public}"
management_listen = "{private}"
[storage]
url = "s3://billing/qualification"
[cells]
durability = "bucket"
data_dir = "{work}/cells"
local_disk_limit_bytes = 34359738368
peer_advertise = "https://{private}"
peer_tls_server_name = "crab-server-peer"
peer_certificate = "{work}/peer.crt"
peer_private_key = "{work}/peer.key"
peer_ca = "{work}/ca.crt"
[billing]
database_url_file = "{work}/database-url"
stripe_key_file = "{key}"
stripe_webhook_secret_file = "{work}/webhook-secret"
stripe_account = "{os.environ['CRAB_BILLING_TEST_ACCOUNT']}"
public_url = "http://{public}"
""")
    cli = (args.server, "--config", work / "server.toml")
    build = json.loads(run(*cli, "cells", "runtime"))["build"]
    if build["source_revision"] != args.source_revision:
        raise RuntimeError("Server build revision differs from the requested revision")

    def launch(db):
        (work / "database-url").write_text(f"postgresql://postgres:{password}@{database}/{db}")
        server = start(*cli, "serve")

        def live():
            if server.poll() is not None:
                raise RuntimeError("crab-server exited during startup, inspect process.log")
            with urllib.request.urlopen(f"http://{public}/livez", timeout=3) as response:
                return response.status == 200
        wait_for("native listener", live)
        return server

    # Provision a verified merchant on a separate root, then simulate a
    # pre-cutover backlog. The new root must import it exactly once.
    stop(launch("postgres"))
    config = work / "server.toml"
    (work / "recovery").mkdir()
    config.write_text(config.read_text().replace("s3://billing/qualification", "s3://billing/recovery")
                      .replace(str(work / "cells"), str(work / "recovery")))
    sql("""INSERT INTO crab_billing_webhooks(event,kind,stripe_object,retry_after,received_at)
           VALUES('evt_historical','checkout.session.completed','cs_test_historical',
                  NOW()+interval '7 minutes',NOW()-interval '20 minutes')""")
    server = launch("postgres")
    if not json.loads(run(*cli, "billing", "collection", "pause"))["paused"]:
        raise RuntimeError("Collection did not pause")
    event = {"id": "evt_" + uuid.uuid4().hex, "livemode": False, "created": int(time.time()),
             "type": "checkout.session.completed", "data": {"object": {"id": "cs_test_" + uuid.uuid4().hex}}}
    def deliver(payload):
        body = json.dumps(payload).encode()
        timestamp = str(int(time.time()))
        digest = hmac.digest(signing.encode(), timestamp.encode() + b"." + body, "sha256").hex()
        request = urllib.request.Request(f"http://{public}/api/billing/stripe/webhook", data=body,
                                         headers={"Stripe-Signature": f"t={timestamp},v1={digest}",
                                                  "Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=10) as response:
            if response.status != 204:
                raise RuntimeError("Webhook was not acknowledged")

    deliver(event)
    server.kill()
    server.wait(timeout=10)
    run(*pg, "pg_dump", "-U", "postgres", "-Fc", "-f", "/ledger.dump", "postgres")
    sql("CREATE DATABASE restored")
    run(*pg, "pg_restore", "--exit-on-error", "-U", "postgres", "-d", "restored", "/ledger.dump")
    # Prove both deliveries survive independently of the database backup.
    sql("TRUNCATE crab_billing_webhooks", "restored")
    launch("restored")
    if not json.loads(run(*cli, "billing", "collection", "status"))["paused"]:
        raise RuntimeError("Collection hold lost on restore")
    try:
        deliver(event | {"data": {"object": {"id": "cs_test_conflicting"}}})
    except urllib.error.HTTPError as error:
        if error.code != 400:
            raise
    else:
        raise RuntimeError("Cellar lost the signed receipt across SIGKILL")
    deliver(event)
    if sql("SELECT count(*) FROM crab_billing_webhooks", "restored") != "0":
        raise RuntimeError("Redelivery wrote to the retired queue")
    print("Recovered Cellar receipt and collection hold after SIGKILL", flush=True)
    messages, age = monitoring(start, stack, args.rules, private, work)
    fingerprint = notification(messages, "firing", 390)
    # A vanished scrape target can also resolve an alert. Require a fresh zero.
    wait_for("scraped empty queue", lambda: age() == 0, seconds=210)
    if notification(messages, "resolved", 130) != fingerprint:
        raise RuntimeError("Alert resolution does not match the firing notification")
    if json.loads(run(*cli, "billing", "collection", "resume"))["paused"]:
        raise RuntimeError("Collection did not resume")
    return {"build": build, "rules_sha256": hashlib.sha256(args.rules.read_bytes()).hexdigest(),
            "alert": "CrabBillingWebhookBacklog", "fingerprint": fingerprint,
            "notifications": ["firing", "resolved"], "event": "local signed Checkout fixture"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--source-revision", required=True)
    parser.add_argument("--rules", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path, required=True)
    args = parser.parse_args()
    args.server = args.server.resolve(strict=True)
    args.rules = args.rules.resolve(strict=True)
    os.umask(0o077)
    args.artifacts = args.artifacts.resolve()
    args.artifacts.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=args.artifacts) as directory, ExitStack() as stack:
        result = drill(args, Path(directory), stack)
    (args.artifacts / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    print("Billing alert drill passed")


if __name__ == "__main__":
    main()
