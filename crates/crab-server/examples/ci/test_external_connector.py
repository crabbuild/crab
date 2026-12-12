import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4


CONNECTOR = Path(__file__).with_name("external_connector.py").resolve()

# Installed outside the Crab checkout. This provider commits a queue entry
# before losing its start reply, as can happen with a remote scheduler.
QUEUE_PROVIDER = """
import json
from pathlib import Path
import sqlite3
from connector_http import ProviderError

DB = Path(__file__).with_suffix(".db")

def start(dispatch, job, revision, inputs):
    with sqlite3.connect(DB) as db:
        db.execute("CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY, inputs TEXT, run TEXT)")
        run = dict(dispatch_id=dispatch, job=job, revision=revision,
                   run_id="queue/" + dispatch, status="queued")
        encoded = json.dumps(inputs, sort_keys=True)
        cursor = db.execute("INSERT OR IGNORE INTO jobs VALUES (?, ?, ?)",
                            (dispatch, encoded, json.dumps(run)))
        if not cursor.rowcount:
            saved, document = db.execute("SELECT inputs, run FROM jobs WHERE id=?", (dispatch,)).fetchone()
            original = json.loads(document)
            if saved != encoded or (original["job"], original["revision"]) != (job, revision):
                raise ProviderError(409)
            return original
    raise TimeoutError("submission reply lost")

def find(dispatch):
    if not DB.exists():
        return None
    with sqlite3.connect(DB) as db:
        row = db.execute("SELECT run FROM jobs WHERE id=?", (dispatch,)).fetchone()
    return json.loads(row[0]) if row else None
"""


class ConnectorTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.token = self.root / "token"
        self.token.write_text("connector-fixture")
        self.request = {
            "dispatch_id": str(uuid4()), "job": "test", "revision": "reviewed",
            "inputs": {"CRAB_RUN_URL": "https://crab.example/ci/runs/fixture",
                       "CRAB_HEAD_SHA": "a" * 40, "CRAB_BASE_SHA": "", "CRAB_REVIEW": ""},
        }
        self.lookup = "/" + self.request["dispatch_id"]

    def launch(self, *args, revision="reviewed"):
        process = subprocess.Popen(
            [sys.executable, CONNECTOR, "--port", "0", "--job", "test", "--revision", revision,
             "--token-file", self.token, *args],
            env={**os.environ, "PYTHONPATH": str(self.root)},
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
        )
        self.addCleanup(process.stdout.close)
        self.addCleanup(process.wait, 5)
        self.addCleanup(process.terminate)
        self.url = f"http://127.0.0.1:{int(process.stdout.readline())}/v1/runs"
        return process

    def http(self, path="", body=None, token="connector-fixture"):
        request = Request(self.url + path, headers={"Authorization": "Bearer " + token},
                          data=json.dumps(body).encode() if body is not None else None)
        try:
            with urlopen(request, timeout=5) as response:
                return response.status, json.load(response)
        except HTTPError as error:
            error.close()
            return error.code, None

    def test_command_receives_only_approved_dispatches(self):
        marker = self.root / "tested"
        self.launch("--", sys.executable, "-c",
                    "import os,sys; open(sys.argv[1], 'x').write(os.environ['CRAB_HEAD_SHA'])", str(marker))
        self.assertEqual(self.http(body=self.request, token="wrong")[0], 401)
        self.assertEqual(self.http(body={**self.request, "revision": "unapproved"})[0], 422)
        self.assertEqual(self.http(self.lookup)[0], 404)
        status, started = self.http(body=self.request)
        self.assertEqual(status, 200)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            _, run = self.http(self.lookup)
            if run["status"] == "completed":
                break
            time.sleep(0.02)
        self.assertEqual(run["conclusion"], "success")
        self.assertEqual(marker.read_text(), self.request["inputs"]["CRAB_HEAD_SHA"])
        self.assertEqual(self.http(body=self.request)[1]["run_id"], started["run_id"])

    def test_independent_provider_recovers_accepted_job_across_restart(self):
        (self.root / "queue_provider.py").write_text(QUEUE_PROVIDER)
        args = ("--provider-module", "queue_provider")
        process = self.launch(*args)
        self.assertEqual(self.http(body=self.request)[0], 503)
        process.terminate()
        process.wait(timeout=5)
        self.launch(*args)
        status, recovered = self.http(self.lookup)
        self.assertEqual(status, 200)
        self.assertEqual(recovered["run_id"], "queue/" + self.request["dispatch_id"])
        self.assertEqual(self.http(body=self.request), (200, recovered))
        other_inputs = {**self.request["inputs"], "CRAB_HEAD_SHA": "b" * 40}
        self.assertEqual(self.http(body={**self.request, "inputs": other_inputs})[0], 409)
        with sqlite3.connect(self.root / "queue_provider.db") as db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM jobs").fetchone(), (1,))
            completed = {**recovered, "status": "completed", "conclusion": "failure"}
            db.execute("UPDATE jobs SET run=?", (json.dumps(completed),))
        self.assertEqual(self.http(self.lookup), (200, completed))
        self.launch(*args, revision="different")
        self.assertEqual(self.http(self.lookup)[0], 404)
        self.assertEqual(self.http(body={**self.request, "revision": "different"})[0], 409)
