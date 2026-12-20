"""Check the public summary of private process evidence."""

import io
import unittest

from qualify_process import ingress_failures


class ProcessEvidence(unittest.TestCase):
    def test_summary_retains_only_known_counts(self):
        events = io.BytesIO(
            b'event="cell_ingress_unavailable" class="Repository" replay=false retry_after=true\n'
            b'\x1b[2mevent\x1b[0m="cell_ingress_unavailable" class="ActionRun" replay=true\n'
            b'event="cell_ingress_unavailable" class="unknown" overloaded=true detail=private\n'
            b'event="other" message="cell_ingress_unavailable" replay=true\n'
        )
        self.assertEqual(ingress_failures(events), {
            "total": 3, "Repository": 1, "ActionRun": 1,
            "retry_after": 1, "replay": 1, "overloaded": 1,
        })
