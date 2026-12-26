"""Render the private runner profile with Helm 3 and the process test dependencies."""

import json
from pathlib import Path
import subprocess
import tomllib
import unittest

import yaml


CHART = Path(__file__).resolve().parents[1] / "deploy/helm/crab-server"
ACTIONS = dict(enabled=True, slots=2, serverSource="a" * 40, releaseKey="b" * 64, issuer="c" * 64,
               existingSecret="execution", approvalsConfigMap="plans", runnerCIDRs=["10.1.2.3/32"])


def render(provider="eks", **values):
    return subprocess.run(
        ["helm", "template", "test", CHART, "-f", CHART / "team-values.example.yaml",
         "-f", CHART / f"{provider}-values.example.yaml", "-f", "-"],
        text=True, input=json.dumps(values), capture_output=True,
    )


class RemoteActions(unittest.TestCase):
    def test_disabled_by_default(self):
        result = render()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("actions_executor", result.stdout)
        self.assertNotIn("executor.der", result.stdout)

    def test_only_remote_capacity_with_enrollment_for_both_cellar_processes(self):
        for provider in ("eks", "gke", "aks"):
            with self.subTest(provider=provider):
                result = render(provider, actions=ACTIONS, nodeSelector={"kubernetes.io/arch": "arm64"})
                self.assertEqual(result.returncode, 0, result.stderr)
                objects = {obj["kind"]: obj for obj in yaml.safe_load_all(result.stdout) if obj}
                config = tomllib.loads(objects["ConfigMap"]["data"]["server.toml"])
                executor = config["cells"]["actions_executor"]
                self.assertEqual(executor["placement"], "remote")
                self.assertEqual(executor["slots"], 2)
                self.assertEqual(executor["server_source"], ACTIONS["serverSource"])
                self.assertEqual(executor["release_key"], ACTIONS["releaseKey"])
                self.assertEqual(executor["issuer"], ACTIONS["issuer"])
                self.assertNotIn("docker.sock", result.stdout)
                for pod in (objects["Deployment"]["spec"]["template"], objects["Pod"]):
                    volumes = {v["name"]: v for v in pod["spec"]["volumes"]}
                    mounts = {m["name"]: m for m in pod["spec"]["containers"][0]["volumeMounts"]}
                    projection = volumes["secrets"]["projected"]
                    secret = next(s["secret"] for s in projection["sources"] if s["secret"]["name"] == "execution")
                    files = {e["key"]: mounts["secrets"]["mountPath"] + "/" + e["path"] for e in secret["items"]}
                    self.assertEqual(files, {"catalog.json": executor["catalog"], "catalog.sig": executor["catalog_signature"],
                                             "executor.der": executor["signing_key"]})
                    self.assertEqual(projection["defaultMode"], 0o400)
                    self.assertTrue(mounts["actions-approvals"]["readOnly"])
                    self.assertEqual(mounts["actions-approvals"]["mountPath"], executor["approvals"])
                    self.assertEqual(volumes["actions-approvals"]["configMap"]["name"], "plans")
                ports = [rule["ports"] for rule in objects["NetworkPolicy"]["spec"]["ingress"]
                         if {"ipBlock": {"cidr": "10.1.2.3/32"}} in rule.get("from", [])]
                self.assertEqual(ports, [[{"port": "management", "protocol": "TCP"}]])

    def test_reject_incomplete_or_unsafe_enrollment(self):
        for patch in (dict(slots=3), dict(releaseKey="invalid"), dict(serverSource="unknown"),
                      dict(issuer=ACTIONS["releaseKey"]), dict(existingSecret="crab-server-peer"),
                      dict(approvalsConfigMap=""), dict(runnerCIDRs=[]), dict(runnerCIDRs=["0.0.0.0/0"]),
                      dict(placement="local")):
            with self.subTest(patch=patch):
                self.assertNotEqual(render(actions=ACTIONS | patch,
                                           nodeSelector={"kubernetes.io/arch": "arm64"}).returncode, 0)
        self.assertNotEqual(render(actions=ACTIONS).returncode, 0)


if __name__ == "__main__":
    unittest.main()
