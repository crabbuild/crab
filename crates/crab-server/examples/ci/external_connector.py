#!/usr/bin/env python3
"""Run one operator-pinned CI job through the Crab external connector API."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from hmac import compare_digest
import json
import os
from pathlib import Path
import subprocess
import threading
from uuid import UUID, uuid4


RUNS = "/v1/runs"
INPUTS = {"CRAB_RUN_URL", "CRAB_HEAD_SHA", "CRAB_BASE_SHA", "CRAB_REVIEW"}


class Connector(ThreadingHTTPServer):
    def __init__(self, options):
        super().__init__(("127.0.0.1", options.port), Handler)
        self.options = options
        self.token = options.token_file.read_bytes().strip()
        if not self.token or not all(33 <= byte <= 126 for byte in self.token):
            raise ValueError("Connector token must contain visible ASCII characters")
        self.runs = {}
        self.lock = threading.Lock()
        self.workers = ThreadPoolExecutor(max_workers=2)

    def start(self, dispatch, inputs):
        with self.lock:
            if dispatch in self.runs:
                old_inputs, run = self.runs[dispatch]
                return (200, run.copy()) if old_inputs == inputs else (409, None)
            if len(self.runs) >= 1000:
                return 429, None
            run = {
                "dispatch_id": dispatch,
                "job": self.options.job,
                "revision": self.options.revision,
                "run_id": str(uuid4()),
                "status": "queued",
                "conclusion": None,
            }
            self.runs[dispatch] = (inputs, run)
            self.workers.submit(self.execute, inputs, run)
            return 201, run.copy()

    def execute(self, inputs, run):
        with self.lock:
            run["status"] = "in_progress"
        env = {name: value for name, value in os.environ.items() if name not in INPUTS}
        try:
            result = subprocess.run(self.options.command, env=env | inputs, timeout=1800, check=False)
            conclusion = "success" if result.returncode == 0 else "failure"
        except subprocess.TimeoutExpired:
            conclusion = "timed_out"
        except OSError:
            conclusion = "failure"
        with self.lock:
            run.update(status="completed", conclusion=conclusion)


class Handler(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(10)
        super().setup()

    def authorized(self):
        header = self.headers.get("Authorization", "").encode("latin1")
        if compare_digest(header, b"Bearer " + self.server.token):
            return True
        self.reply(401)
        return False

    def reply(self, status, document=None):
        body = json.dumps(document).encode() if document is not None else b""
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if not self.authorized():
            return
        if self.path != RUNS:
            return self.reply(404)
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 8192:
                return self.reply(400)
            request = json.loads(self.rfile.read(size))
            dispatch = str(UUID(request["dispatch_id"]))
            inputs = request["inputs"]
            if set(inputs) != INPUTS or not all(
                isinstance(value, str) and len(value) <= 2048 and "\0" not in value
                for value in inputs.values()
            ):
                return self.reply(400)
            if (request["job"], request["revision"]) != (self.server.options.job, self.server.options.revision):
                return self.reply(422)
        except (ValueError, TypeError, KeyError, AttributeError):
            return self.reply(400)
        self.reply(*self.server.start(dispatch, inputs))

    def do_GET(self):
        if not self.authorized():
            return
        prefix = f"{RUNS}/"
        if not self.path.startswith(prefix):
            return self.reply(404)
        with self.server.lock:
            row = self.server.runs.get(self.path.removeprefix(prefix))
            run = row[1].copy() if row else None
        self.reply(200 if run else 404, run)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--job", required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--token-file", type=Path, required=True)
    parser.add_argument("command", nargs="+")
    options = parser.parse_args()
    with Connector(options) as server:
        print(server.server_port, flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
