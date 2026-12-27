"""Check independent workflow evidence without Docker or a model."""
import unittest
from unittest.mock import patch

from qualify_agent_session import CASES, lifecycle


class RequiredWorkflow(unittest.TestCase):
    events = """a start 1 ActionSandbox
a destroy 2 ActionSandbox
b start 3 ActionSandbox
b destroy 4 ActionSandbox
c start 5 ActionSandbox
c destroy 6 ActionSandbox
"""

    def measure(self, events, guests="abc"):
        _, guest_class, count = CASES["required"]
        peaks = {guest: (1, 2, 3) for guest in guests}
        with patch("subprocess.check_output", return_value=events), patch("builtins.print"):
            lifecycle("0", peaks, guest_class, count)

    def test_requires_advisory_and_both_independent_required_guests(self):
        self.measure(self.events)
        for invalid in (
            self.events.replace("ActionSandbox", "AgentSandbox", 1),
            self.events.replace("destroy 2", "destroy 4"),
            self.events.replace("b start", "a start"),
            self.events.split("c destroy")[0],
            self.events.split("c start")[0],
        ):
            with self.subTest(events=invalid), self.assertRaises(SystemExit):
                self.measure(invalid)

    def test_missing_resource_sample_fails_the_trial(self):
        with self.assertRaises(SystemExit):
            self.measure(self.events, guests="a")


if __name__ == "__main__":
    unittest.main()
