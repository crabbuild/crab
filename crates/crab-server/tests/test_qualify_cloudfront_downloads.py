"""Protect cleanup after provider failures without creating AWS resources."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import qualify_cloudfront_downloads as qualification


class CleanupTests(unittest.TestCase):
    def test_replica_delay_retries_stack_deletion_before_removing_owned_data(self):
        calls = []
        descriptions = iter([
            {"Stacks": [{"StackStatus": "DELETE_FAILED"}]},
            subprocess.CalledProcessError(255, [], stderr="Stack with id owned does not exist"),
        ])

        def aws(_profile, *arguments):
            calls.append(arguments)
            if arguments[:2] == ("cloudformation", "describe-stacks"):
                result = next(descriptions)
                if isinstance(result, Exception):
                    raise result
                return result
            if arguments[:2] == ("cloudformation", "describe-stack-events"):
                return {"StackEvents": [{"LogicalResourceId": "EdgeVersion", "ResourceStatus": "DELETE_FAILED"}]}
            if arguments[:2] == ("ec2", "describe-instances"):
                return {"Reservations": [{"Instances": [{"State": {"Name": "terminated"}}]}]}
            return {}

        state = {"profile": "fixture", "stack": "owned", "bucket": "owned-data",
                 "instance": "owned-instance", "group": "owned-group", "key": "owned-key"}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "ssh").write_text("fixture-only")
            with patch.object(qualification, "aws", side_effect=aws), \
                 patch.object(qualification.time, "sleep"), \
                 patch.object(qualification.subprocess, "run") as command:
                qualification.cleanup(root, state)
            self.assertTrue(json.loads((root / "resources.json").read_text())["cleaned_up"])
            self.assertFalse((root / "ssh").exists())
            self.assertEqual(sum(c[:2] == ("cloudformation", "delete-stack") for c in calls), 2)
            self.assertIn("s3://owned-data", command.call_args.args[0])

    def test_unrelated_cleanup_failure_surfaces_without_unbounded_retry(self):
        def aws(_profile, *arguments):
            if arguments[:2] == ("cloudformation", "describe-stacks"):
                return {"Stacks": [{"StackStatus": "DELETE_FAILED"}]}
            if arguments[:2] == ("cloudformation", "describe-stack-events"):
                return {"StackEvents": [{"LogicalResourceId": "Distribution", "ResourceStatus": "DELETE_FAILED"}]}
            return {}

        with tempfile.TemporaryDirectory() as directory, \
             patch.object(qualification, "aws", side_effect=aws):
            with self.assertRaisesRegex(RuntimeError, "outside Lambda replica release"):
                qualification.cleanup(Path(directory), {"profile": "fixture", "stack": "owned"})

    def test_completed_cleanup_does_not_touch_aws_again(self):
        with patch.object(qualification, "aws") as aws:
            qualification.cleanup(Path("unused"), {"cleaned_up": True})
        aws.assert_not_called()


if __name__ == "__main__":
    unittest.main()
