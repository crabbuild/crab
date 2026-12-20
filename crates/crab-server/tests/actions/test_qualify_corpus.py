import subprocess
import tempfile
import unittest
from pathlib import Path

from qualify_corpus import scan


class Corpus(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.repo = Path(scratch.name)
        self.workflows = self.repo / ".github/workflows"
        self.workflows.mkdir(parents=True)
        self.git("init", "--quiet", "--object-format=sha1")

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid",
             "-c", "commit.gpgSign=false", *args], cwd=self.repo, text=True,
        ).strip()

    def capture(self):
        self.git("add", ".")
        self.git("commit", "--quiet", "-m", "fixture")
        return self.git("rev-parse", "HEAD")

    def test_reads_direct_files_from_the_captured_commit(self):
        source = self.workflows / "test.yaml"
        source.write_bytes(Path(__file__).with_name("node.yml").read_bytes())
        (self.workflows / "nested").mkdir()
        (self.workflows / "nested/other.yml").write_text("invalid")
        (self.workflows / "link.yml").symlink_to("test.yaml")
        commit = self.capture()
        source.write_text("moved")
        self.capture()
        link, test = scan(self.repo, commit)["workflows"]
        self.assertIn("error", link)
        self.assertEqual(test["oid"], self.git("rev-parse", commit + ":.github/workflows/test.yaml"))
        self.assertEqual(test["events"], ["pull_request", "push"])
        self.assertEqual(test["uses"], ["actions/checkout@v4", "actions/setup-node@v4"])

    def test_keeps_rejected_inputs_and_mixed_platforms_in_report(self):
        for name, source in {
            "alias": "on: &event push\njobs: {test: *event}",
            "duplicate": "on: push\njobs: {test: {}, test: {}}",
            "multi": "on: push\njobs: {test: {}}\n---\n{}",
            "over": " " * 65537,
            "platform": """on: push
jobs:
  test:
    strategy: {matrix: {os: [ubuntu-latest, windows-2022]}}
    runs-on: ${{ matrix.os }}
""",
        }.items():
            (self.workflows / (name + ".yml")).write_text(source)
        rows = scan(self.repo, self.capture())["workflows"]
        self.assertEqual(len(rows), 5)
        self.assertTrue(all("error" in row for row in rows[:4]))
        self.assertEqual(rows[4]["outside_linux_profile"], ["windows-2022"])

    def test_nested_calls_use_the_captured_blobs_and_distinguish_step_actions(self):
        (self.workflows / "root.yml").write_text("""on: push
jobs:
  first: {uses: ./.github/workflows/middle.yml}
  second: {uses: ./.github/workflows/middle.yml}
""")
        (self.workflows / "middle.yml").write_text("""on: workflow_call
jobs:
  nested: {uses: ./.github/workflows/leaf.yml}
""")
        leaf = self.workflows / "leaf.yml"
        leaf.write_text("""on: {workflow_call: {}}
jobs:
  test:
    strategy: {matrix: {os: [ubuntu-latest, windows-2022]}}
    runs-on: ${{ matrix.os }}
    steps:
      - uses: actions/checkout@v4
      - uses: ./local-action
      - run: echo https://github.com
""")
        commit = self.capture()
        leaf.unlink()
        self.capture()
        row = scan(self.repo, commit)["workflows"][-1]
        self.assertEqual(row["local_workflows"], {
            path: self.git("rev-parse", commit + ":" + path)
            for path in [".github/workflows/middle.yml", ".github/workflows/leaf.yml"]
        })
        self.assertEqual(row["nested_uses"], ["./local-action", "actions/checkout@v4"])
        self.assertEqual(row["runner_labels"], ["ubuntu-latest", "windows-2022"])
        self.assertEqual(row["outside_linux_profile"], ["windows-2022"])
        self.assertEqual(row["review"], ["GitHub host in run", "reusable workflow"])

    def test_cycles_and_unavailable_calls_stay_visible_without_following_links(self):
        (self.workflows / "caller.yml").write_text("""on: workflow_call
jobs:
  nested: {uses: ./.github/workflows/nested.yml}
  remote: {uses: other/repo/.github/workflows/check.yml@main}
""")
        (self.workflows / "nested.yml").write_text("""on: workflow_call
jobs:
  cycle: {uses: ./.github/workflows/caller.yml}
  link: {uses: ./.github/workflows/link.yml}
  missing: {uses: ./.github/workflows/absent.yml}
  push: {uses: ./.github/workflows/push.yml}
""")
        (self.workflows / "link.yml").symlink_to("nested.yml")
        (self.workflows / "push.yml").write_text("on: push\njobs: {test: {}}")
        row, _, nested, _ = scan(self.repo, self.capture())["workflows"]
        self.assertEqual(
            [item for item in nested["review"] if item.startswith("workflow cycle:")],
            ["workflow cycle: .github/workflows/nested.yml"],
        )
        self.assertCountEqual(row["review"], [
            "reusable workflow",
            "external workflow: other/repo/.github/workflows/check.yml@main",
            "workflow cycle: .github/workflows/caller.yml",
            "missing workflow_call: .github/workflows/push.yml",
            "unavailable workflow: .github/workflows/absent.yml",
            "unavailable workflow: .github/workflows/link.yml",
        ])

    def test_excess_workflows_refuse_the_whole_tree(self):
        for count in range(33):
            (self.workflows / f"{count}.yml").touch()
        with self.assertRaisesRegex(ValueError, "workflow tree"):
            scan(self.repo, self.capture())
