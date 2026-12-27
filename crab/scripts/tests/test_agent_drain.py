"""Run the operator's read-only check against two private TLS listeners."""

import http.server
import json
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
import uuid

from crab.scripts.e2e.hosted_git import certificates


CHECK = Path(__file__).resolve().parents[3] / "crates/crab-server/deploy/check_agent_drain.py"


class Admission(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.reads.append(self.path)
        self.send_response(self.server.status)
        self.end_headers()
        self.wfile.write(json.dumps(self.server.snapshot).encode())

    def log_message(self, *args):
        pass


class CheckDrain(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.root = Path(temp.name)

        def run(*args):
            subprocess.run(args, cwd=cls.root, capture_output=True, check=True)

        certificates(run, cls.root, "peer", "ed25519")
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cls.root / "peer.crt", cls.root / "peer.key")
        context.load_verify_locations(cls.root / "peer-ca.crt")
        context.verify_mode = ssl.CERT_REQUIRED
        cls.peers = []
        for _ in range(2):
            peer = http.server.HTTPServer(("127.0.0.1", 0), Admission)
            peer.socket = context.wrap_socket(peer.socket, server_side=True)
            cls.addClassCleanup(peer.server_close)
            thread = threading.Thread(target=peer.serve_forever, args=(0.02,))
            thread.start()
            cls.addClassCleanup(thread.join)
            cls.addClassCleanup(peer.shutdown)
            cls.peers.append(peer)

    def setUp(self):
        self.repository = str(uuid.uuid4())
        for peer in self.peers:
            peer.status = 200
            peer.reads = []
            peer.snapshot = dict(repository=self.repository, owner_epoch=2, admission=dict(
                version=3, draining=True, sessions=0, starting=0, publishing=0,
                source_pins=0, private_histories=0, occupied_slots=0, last_expiry_ms=None,
                spend_epoch=2, debited_microusd=243, open_reservations_microusd=0,
            ))

    def check(self, drained):
        result = subprocess.run([
            sys.executable, CHECK, "team/private", "--repository", self.repository,
            "--owner-epoch", "2", "--version", "3", "--ca", "peer-ca.crt",
            "--cert", "peer.crt", "--key", "peer.key",
            *(arg for peer in self.peers for arg in ("--peer", f"127.0.0.1:{peer.server_port}")),
        ], cwd=self.root, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0 if drained else 1, result.stderr)
        report = json.loads(result.stdout)
        self.assertIs(report["queue_drained"], drained)
        self.assertNotIn("private response", result.stdout + result.stderr)
        for peer in self.peers:
            self.assertEqual(peer.reads, ["/internal/repositories/team/private/agent-admission"])
            peer.reads.clear()
        return list(report["peers"].values())

    def test_retired_queue_keeps_a_debit(self):
        for result in self.check(True):
            self.assertEqual(result["debited_microusd"], 243)

    def test_one_unfinished_peer_blocks_disable(self):
        peer = self.peers[1]
        state = peer.snapshot["admission"]
        for field in ("sessions", "starting", "publishing", "source_pins", "private_histories",
                      "occupied_slots", "open_reservations_microusd"):
            with self.subTest(field=field):
                state[field] = 1
                self.assertEqual(self.check(False)[1]["pending"], {field: 1})
                state[field] = 0

    def test_changed_or_incomplete_observations_do_not_pass(self):
        peer = self.peers[0]
        state = peer.snapshot["admission"]
        for field, value in (("spend_epoch", 1), ("version", 5), ("draining", False),
                             ("sessions", False), ("debited_microusd", 242)):
            with self.subTest(field=field):
                peer.snapshot["admission"] = {**state, field: value}
                self.check(False)
        peer.snapshot["admission"] = None
        self.assertEqual(self.check(False)[0]["status"], "unprepared")
        peer.snapshot.update(repository=str(uuid.uuid4()), admission=state)
        self.assertEqual(self.check(False)[0]["status"], "identity_mismatch")
        peer.status, peer.snapshot = 503, "private response"
        self.assertEqual(self.check(False)[0]["status"], "unavailable")
