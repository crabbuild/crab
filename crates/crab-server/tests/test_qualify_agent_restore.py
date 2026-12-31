"""Check Develop fixture boundaries without a storage service or model call."""

from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import agent_validation as app
from agent_develop import CASE, develop_peer
from qualify_agent_restore import main, prepare_discussions


class ValidationFixture(unittest.TestCase):
    def test_only_fixed_files_can_reach_the_local_toolchain(self):
        files = {key: value.encode() for key, value in app.AFTER.items()}
        with patch("agent_validation.subprocess.check_output") as toolchain:
            for change in ({"form.jsx": b"changed"}, {"unexpected": b""}, {"validation_tests.rs": b""}):
                with self.subTest(change=change), self.assertRaises(ValueError):
                    app.verify(files | change, "review")
            with self.assertRaises(ValueError):
                app.verify(files, "base")
            toolchain.assert_not_called()


class DiscussionPreparation(unittest.TestCase):
    def test_outdated_setup_index_stops_rollback_drill_before_rebuild(self):
        old = dict(state="outdated", generation="old", format=18)
        with (patch("qualify_agent_restore.repository_state", return_value=old) as request,
              self.assertRaisesRegex(RuntimeError, "Use --binary")):
            prepare_discussions(None, ["first"], restoring_original=True)
        request.assert_called_once_with("discussion-index", None, "first")

    def test_ready_index_is_read_only_and_must_agree_on_every_listener(self):
        ready = dict(state="ready", generation="current", revision=5)
        peers = {"first": ready, "second": ready}

        def read_only(resource, root, listener):
            return peers[listener]

        with patch("qualify_agent_restore.repository_state", side_effect=read_only):
            prepare_discussions(None, ["first", "second"])
            peers["second"] = dict(ready, generation="other")
            with self.assertRaises(AssertionError):
                prepare_discussions(None, ["first", "second"])

    def test_stalled_preparation_does_not_reissue_an_unchanged_cursor(self):
        old = dict(state="outdated", generation="old", format=18)
        pending = dict(state="building", generation="new", progress=dict(version=1))
        with (patch("qualify_agent_restore.uuid.uuid4", return_value="new"),
              patch("qualify_agent_restore.repository_state", side_effect=[old, pending, pending]) as request,
              self.assertRaises(AssertionError)):
            prepare_discussions(None, ["first"])
        self.assertEqual(request.call_args.args[-1], dict(action="step", generation="new", version=1))


class PeerBuilds(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.before = self.build("old peer", "old")
        self.after = self.build("new peer", "new")

    def build(self, name, version):
        path = self.root / name
        path.write_text(f"""#!/bin/sh
set -eu
if [ "$1" = --list ]; then echo '{CASE}: test'; exit; fi
[ "$1" = --exact ] && [ "$2" = '{CASE}' ] || exit 3
echo "{version} $CRAB_RESTORE_MODEL_PORT $CRAB_RESTORE_CONFIG"
""")
        path.chmod(0o700)
        return path

    def test_distinct_builds_share_one_model_and_config(self):
        with develop_peer(self.root, self.after, previous=self.before) as (initial, current, model):
            for executable, version in [(initial, "old"), (current, "new")]:
                result = subprocess.check_output([executable, "--config", "peer config", "serve"],
                                                 text=True, timeout=5)
                self.assertEqual(result.strip(), f"{version} {model.server_port} peer config")

    def test_copied_executable_does_not_count_as_an_upgrade(self):
        copy = self.build("other path", "old")
        args = ["qualify", "--binary", str(self.after), "--crab", str(self.after),
                "--develop-peer", str(copy), "--upgrade-from-peer", str(self.before)]
        with (patch("sys.argv", args), patch.dict("os.environ", PLAYWRIGHT_BROWSERS_PATH="unused"),
              redirect_stderr(StringIO()) as errors, self.assertRaises(SystemExit)):
            main()
        self.assertIn("requires distinct Develop test builds", errors.getvalue())

    def test_restore_drill_selects_an_explicit_shared_durability_mode(self):
        def setup(root, crab, binary, *, hosted):
            hosted(root, {"AWS_ENDPOINT_URL": "http://127.0.0.1"}, binary)

        args = ["qualify", "--binary", str(self.after), "--crab", str(self.after)]
        upgrade = ["--develop-peer", str(self.after), "--upgrade-from-peer", str(self.before)]
        for options, expected in [([], "bucket"), (["--fleet"], "fleet"), (upgrade, "object")]:
            with (self.subTest(mode=expected), patch("sys.argv", args + options),
                  patch.dict("os.environ", PLAYWRIGHT_BROWSERS_PATH="unused"),
                  patch("qualify_agent_restore.rustfs", side_effect=setup),
                  patch("qualify_agent_restore.subprocess.run"),
                  patch("qualify_agent_restore.subprocess.check_output", return_value=f"{CASE}: test"),
                  patch("qualify_agent_restore.counted_storage"),
                  patch("qualify_agent_restore.hosted_round_trip") as run):
                main()
                self.assertEqual(run.call_args.kwargs["durability"], expected)
                self.assertEqual(run.call_args.kwargs["benchmark"].keywords["durability"], expected)

    def test_profile_change_requires_a_previous_build(self):
        args = ["qualify", "--binary", str(self.after), "--crab", str(self.after),
                "--develop-peer", str(self.after), "--expect-profile-change"]
        with (patch("sys.argv", args), redirect_stderr(StringIO()) as errors, self.assertRaises(SystemExit)):
            main()
        self.assertIn("--expect-profile-change requires --upgrade-from-peer", errors.getvalue())


if __name__ == "__main__":
    unittest.main()
