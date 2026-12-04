import importlib.util
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "crab_deploy_setup", Path(__file__).resolve().parents[1] / "deploy" / "setup.py"
)
setup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(setup)


class LocalCaTrustTest(unittest.TestCase):
    def setUp(self):
        self.ca_path = Path("local-ca.crt")
        self.origin = "https://crab.localhost:8443"
        self.context = self.enterContext(patch.object(setup.ssl, "SSLContext"))
        self.enterContext(patch.object(setup.socket, "create_connection"))
        self.command = self.enterContext(patch.object(setup.subprocess, "run"))
        self.ask = self.enterContext(patch.object(setup, "ask"))
        self.enterContext(patch.object(setup.sys, "platform", "darwin"))
        self.stdin = self.enterContext(patch.object(setup.sys, "stdin"))
        self.stdout = self.enterContext(patch.object(setup.sys, "stdout"))
        self.enterContext(patch.object(setup.sys, "stderr"))
        self.stdin.isatty.return_value = True
        self.stdout.isatty.return_value = True

    def offer_trust(self, *statuses):
        self.command.side_effect = [subprocess.CompletedProcess([], status) for status in statuses]
        setup.offer_local_ca_trust(self.ca_path, self.origin)

    def test_unattended_setup_does_not_access_keychain_or_prompt(self):
        self.stdin.isatty.return_value = False
        self.offer_trust()
        self.context.assert_not_called()
        self.command.assert_not_called()
        self.ask.assert_not_called()

    def test_mismatched_ca_does_not_offer_keychain_trust(self):
        self.context.return_value.wrap_socket.side_effect = setup.ssl.SSLCertVerificationError()
        self.offer_trust()
        self.command.assert_not_called()
        self.ask.assert_not_called()

    def test_already_trusted_deployment_does_not_prompt(self):
        self.offer_trust(0)
        self.ask.assert_not_called()
        self.command.assert_called_once()

    def test_declining_does_not_modify_keychain(self):
        self.ask.return_value = "n"
        self.offer_trust(60)
        self.command.assert_called_once()

    def test_accepting_installs_ssl_user_trust_and_rechecks_tls(self):
        self.ask.return_value = "yes"
        self.offer_trust(60, 0, 0)
        before, install, after = [call.args[0] for call in self.command.call_args_list]
        self.assertEqual(install, [
            "/usr/bin/security", "add-trusted-cert", "-r", "trustRoot", "-p", "ssl",
            "-k", str(Path.home() / "Library" / "Keychains" / "login.keychain-db"), str(self.ca_path),
        ])
        self.assertEqual(before, after)
