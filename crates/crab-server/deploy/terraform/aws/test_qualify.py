from hashlib import sha256
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import qualify


INSTANCE = "i-" + "1" * 17
DIGEST = "sha256:" + "a" * 64
SOURCE = "b" * 40
CONFIG = f"""
[auth]
public_url = "https://staging.example"
issuer = "https://id.example/realms/test"
[storage]
url = "s3://test/crab"
[cells.actions_executor]
placement = "remote"
slots = 1
server_source = "{SOURCE}"
"""


class Staging(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.dict(qualify.env, {
            "CRAB_AWS_ACCOUNT": "123", "CRAB_CLUSTER": "test", "CRAB_NAMESPACE": "test",
            "CRAB_RELEASE": "crab", "CRAB_ORIGIN": "https://staging.example",
            "CRAB_ISSUER": "https://id.example/realms/test", "CRAB_STORAGE": "s3://test/crab",
            "CRAB_IMAGE_DIGEST": DIGEST, "CRAB_INSTANCE": INSTANCE, "CRAB_SOURCE": SOURCE,
            "CRAB_REPOSITORY_ID": "repository",
        }, clear=True))
        self.directory = Path(self.enterContext(TemporaryDirectory()))
        self.host = {
            "InstanceId": INSTANCE, "State": {"Name": "running"}, "PrivateIpAddress": "10.0.0.1",
            "Architecture": "arm64", "Tags": [{"Key": "CrabActionsQualification", "Value": "staging"}],
        }
        self.config = CONFIG
        self.invocation = "a" * 32
        self.sent = []
        self.enterContext(patch.object(qualify, "execute", side_effect=self.execute))
        self.enterContext(patch.object(qualify.time, "sleep"))

    def execute(self, *args):
        if args[0] == "kubectl":
            self.assertEqual(args[3:6], ("--namespace", "test", "get"))
            checksum = sha256(self.config.removesuffix("\n").encode()).hexdigest()
            metadata = {"annotations": {"checksum/managed-config": checksum}}
            return json.dumps({
                "deployment": {
                    "metadata": {"generation": 1},
                    "status": {"observedGeneration": 1, "replicas": 3, "updatedReplicas": 3,
                               "readyReplicas": 3, "availableReplicas": 3},
                    "spec": {"replicas": 3, "template": {"metadata": metadata, "spec": {
                        "containers": [{"name": "crab-server", "image": "test@" + DIGEST}],
                        "volumes": [{"name": "config", "configMap": {"name": "crab",
                                     "items": [{"key": "server.toml", "path": "server.toml"}]}}],
                    }}},
                },
                "configmap": {"data": {"server.toml": self.config}},
                "networkpolicy": {"spec": {"ingress": [{"ports": [{"port": "management"}],
                                  "from": [{"ipBlock": {"cidr": "10.0.0.1/32"}}]}]}},
            }[args[6]])
        self.assertEqual(args[0], "aws")
        if args[2] == "send-command":
            self.assertEqual(args[3:7], ("--instance-ids", INSTANCE, "--document-name",
                                         "CrabActions-" + INSTANCE))
            self.sent.append(args[10])
            return '{"Command":{"CommandId":"test"}}'
        if args[2] == "get-command-invocation":
            if len(self.sent) == 1 and not hasattr(self, "retried"):
                self.retried = True
                raise subprocess.CalledProcessError(1, args, stderr=b"InvocationDoesNotExist")
            return json.dumps({"Status": "Success", "ResponseCode": 0, "StandardOutputContent":
                               json.dumps({"source": SOURCE, "slots": 1, "storage": "s3://test/crab",
                                           "invocation": self.invocation})})
        return json.dumps({
            "get-caller-identity": {"Account": "123"},
            "update-kubeconfig": {},
            "describe-instances": {"Reservations": [{"Instances": [self.host]}]},
        }[args[2]])

    def test_seed_before_enrollment_never_calls_runner(self):
        self.config = CONFIG.split("[cells.")[0]
        qualify.qualify("seed", self.directory, {})
        self.assertFalse(self.sent)

    def test_wrong_deployment_never_contacts_runner(self):
        for value in ("remote", "s3://test/crab", SOURCE):
            with self.subTest(value=value), self.assertRaises(ValueError):
                self.config = CONFIG.replace(value, "wrong")
                qualify.qualify("check", self.directory, {})
        self.assertFalse(self.sent)

    def test_public_host_rejected_before_command(self):
        self.host["PublicIpAddress"] = "192.0.2.1"
        with self.assertRaisesRegex(ValueError, "private"):
            qualify.qualify("check", self.directory, {})
        self.assertFalse(self.sent)

    def test_restart_requires_success_and_a_new_invocation(self):
        report = {"ok": True}
        qualify.qualify("check", self.directory, report)
        (self.directory / "check.json").write_text(json.dumps(report))
        proof = {"ok": False, "repository": "repository", "origin": "https://staging.example"}
        path = self.directory / "verify.json"
        path.write_text(json.dumps(proof))
        with self.assertRaisesRegex(ValueError, "Missing verification"):
            qualify.qualify("restart", self.directory, {})
        self.assertEqual(self.sent, ["operation=check"])
        path.write_text(json.dumps(dict(proof, ok=True)))
        with self.assertRaisesRegex(ValueError, "did not restart"):
            qualify.qualify("restart", self.directory, {})
        self.invocation = "b" * 32
        qualify.qualify("restart", self.directory, {})
        self.assertEqual(self.sent[-1], "operation=restart")
