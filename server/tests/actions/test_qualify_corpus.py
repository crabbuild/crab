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
        self.assertEqual(test["catalog_gaps"], {})

    def test_action_catalog_uses_scanner_pins_and_never_substitutes_a_tag(self):
        pinned = Path(__file__).with_name("node-pinned.yml").read_text()
        (self.workflows / "test.yml").write_text(pinned + """      - uses: actions/checkout@v7
      - uses: actions/checkout@v8
      - uses: actions/upload-artifact@0123456789abcdef0123456789abcdef01234567
      - uses: actions/download-artifact@v8
      - uses: actions/cache@v6
      - uses: actions/cache/restore@v4
      - uses: actions/cache/save@v4
      - uses: actions/cache/save@v3
      - uses: example/setup-node@v4
""")
        (self.repo / "inputs.sha256").write_text("untrusted")
        row, = scan(self.repo, self.capture())["workflows"]
        self.assertEqual(row["catalog_gaps"], {
            "actions/cache/save@v3": "action revision absent from catalog",
            "actions/checkout@v8": "action revision absent from catalog",
            "actions/upload-artifact@0123456789abcdef0123456789abcdef01234567": "action revision absent from catalog",
            "example/setup-node@v4": "action absent from catalog",
        })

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

    def test_native_artifact_fixture_reports_one_based_steps_without_findings(self):
        (self.workflows / "test.yml").write_bytes(Path(__file__).with_name("artifacts.yml").read_bytes())
        row, = scan(self.repo, self.capture())["workflows"]
        self.assertEqual(row["review"], [])
        self.assertEqual(row["artifact_steps"], {
            "build": [
                {"step": 2, "action": "actions/upload-artifact", "review": []},
                {"step": 4, "action": "actions/upload-artifact", "review": []},
            ],
            "check": [{"step": 1, "action": "actions/download-artifact", "review": []}],
        })

    def test_command_file_mentions_locate_steps_without_copying_shell_text(self):
        (self.workflows / "caller.yml").write_text("""on: push
jobs: {test: {uses: ./.github/workflows/jobs.yml}}
""")
        (self.workflows / "jobs.yml").write_text("""on: workflow_call
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo GITHUB_PATH_SUFFIX
      - run: |
          echo private-value >> "$GITHUB_PATH"
          echo private-value >> "${GITHUB_PATH}"
          echo private-value >> "$GITHUB_OUTPUT"
          echo private-value >> "$GITHUB_ENV"
      - run: echo private-value >> "$GITHUB_STEP_SUMMARY"
""")
        caller, jobs = scan(self.repo, self.capture())["workflows"]
        self.assertEqual(jobs["command_files"], {"build": [
            {"step": 2, "mentions": ["GITHUB_ENV", "GITHUB_OUTPUT", "GITHUB_PATH"]},
            {"step": 3, "mentions": ["GITHUB_STEP_SUMMARY"]},
        ]})
        self.assertEqual(caller["command_files"], {})
        self.assertIn("run mentions GITHUB_STEP_SUMMARY, which is discarded", caller["review"])
        self.assertNotIn("private-value", str((caller, jobs)))

    def test_artifact_findings_reach_callers_without_copying_inputs(self):
        (self.workflows / "caller.yml").write_text("""on: push
jobs: {test: {uses: ./.github/workflows/jobs.yml}}
""")
        (self.workflows / "jobs.yml").write_text("""on: workflow_call
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@0123456789abcdef0123456789abcdef01234567
        with:
          name: private-build-${{ github.run_id }}-${{ github.run_attempt }}
          path: |
            ${{ runner.temp }}/private-build/*.zip
            ${{ github.workspace }}/private-build/${{ github.sha }}/log
      - uses: actions/download-artifact@v4
        with: {pattern: 'private-build*', github-token: private-value}
      - uses: example/upload-artifact@v4
""")
        caller, jobs = scan(self.repo, self.capture())["workflows"]
        self.assertEqual(caller["artifact_steps"], {})
        upload, download = jobs["artifact_steps"]["build"]
        self.assertCountEqual(upload["review"], [
            "artifact revision outside supported tags", "artifact input expression",
            "artifact input mentions github.run_id", "artifact input mentions github.run_attempt",
            "artifact input mentions github.workspace", "artifact input mentions github.sha",
            "artifact input mentions runner.temp",
            "multiline artifact path", "artifact path pattern",
        ])
        self.assertCountEqual(download["review"], [
            "additional artifact inputs", "artifact download without a single name",
        ])
        self.assertCountEqual(caller["review"], ["reusable workflow", *jobs["review"]])
        self.assertNotIn("private-", str((caller, jobs)))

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
        self.assertEqual(row["catalog_gaps"], {"./local-action": "action absent from catalog"})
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
