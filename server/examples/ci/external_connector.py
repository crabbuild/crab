#!/usr/bin/env python3
"""Serve a Crab CI provider module or run a pinned local command."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from importlib import import_module
import os
from pathlib import Path
import subprocess
import threading
from uuid import uuid4

from connector_http import Connector, INPUTS, ProviderError


class CommandProvider:
    def __init__(self, command):
        self.command = command
        self.runs = {}
        self.lock = threading.Lock()
        self.workers = ThreadPoolExecutor(max_workers=2)

    def start(self, dispatch, job, revision, inputs):
        with self.lock:
            if dispatch in self.runs:
                old_inputs, run = self.runs[dispatch]
                if old_inputs != inputs:
                    raise ProviderError(409)
                return run.copy()
            if len(self.runs) >= 1000:
                raise ProviderError(429)
            run = {
                "dispatch_id": dispatch,
                "job": job,
                "revision": revision,
                "run_id": str(uuid4()),
                "status": "queued",
                "conclusion": None,
            }
            self.runs[dispatch] = (inputs, run)
            self.workers.submit(self.execute, inputs, run)
            return run.copy()

    def find(self, dispatch):
        with self.lock:
            row = self.runs.get(dispatch)
            return row[1].copy() if row else None

    def execute(self, inputs, run):
        with self.lock:
            run["status"] = "in_progress"
        env = {name: value for name, value in os.environ.items() if name not in INPUTS}
        try:
            result = subprocess.run(self.command, env=env | inputs, timeout=1800, check=False)
            conclusion = "success" if result.returncode == 0 else "failure"
        except subprocess.TimeoutExpired:
            conclusion = "timed_out"
        except OSError:
            conclusion = "failure"
        with self.lock:
            run.update(status="completed", conclusion=conclusion)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--job", required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--token-file", type=Path, required=True)
    parser.add_argument("--provider-module", help="Installed Python module implementing start and find")
    parser.add_argument("command", nargs="*")
    options = parser.parse_args()
    if bool(options.provider_module) == bool(options.command):
        parser.error("Specify either --provider-module or a job command after --")
    if options.provider_module:
        provider = import_module(options.provider_module)
    else:
        provider = CommandProvider(options.command)
    with Connector(options, provider) as server:
        print(server.server_port, flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
