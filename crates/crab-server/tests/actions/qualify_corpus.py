#!/usr/bin/env python3
"""Inventory immutable workflow inputs offline. Never evaluate or execute repository code."""

import argparse
import json
from pathlib import Path
import re
import subprocess

import yaml

LINUX_LABELS = {"ubuntu-latest", "ubuntu-24.04"}
ARTIFACT_INPUTS = {
    "actions/upload-artifact": {"name", "path", "if-no-files-found", "include-hidden-files", "retention-days"},
    "actions/download-artifact": {"name", "path"},
}


# The newest major tag that Crab implements, as in src/actions/plan/catalog.rs.
MAJORS = {
    "actions/cache": 6, "actions/cache/restore": 6, "actions/cache/save": 6,
    "actions/checkout": 7, "actions/setup-node": 7,
    "actions/upload-artifact": 7, "actions/download-artifact": 8,
}


class Source(yaml.BaseLoader):
    """Preserve scalar spelling (including 'on') and reject ambiguous input."""

    def compose_node(self, parent, index):
        if self.check_event(yaml.AliasEvent):
            raise ValueError(f"line {self.peek_event().start_mark.line + 1}: YAML alias")
        return super().compose_node(parent, index)

    def construct_mapping(self, node, deep=False):
        seen = set()
        for key, _ in node.value:
            if not isinstance(key, yaml.ScalarNode) or key.value in seen:
                raise ValueError(f"line {key.start_mark.line + 1}: complex or duplicate key")
            seen.add(key.value)
        return super().construct_mapping(node, deep)


def catalog_revisions():
    # Use this scanner's qualification media, never a scanned repository's
    # manifest. Native implementations cover tags only, never upstream SHAs.
    catalog = {name: {f"v{major}" for major in range(4, last + 1)} for name, last in MAJORS.items()}
    lines = Path(__file__).with_name("inputs.sha256").read_text().splitlines()
    for name in ("checkout", "setup-node"):
        pins = [line for line in lines if line.partition("  ")[2].startswith(name + "-")]
        if len(pins) != 1 or not (pin := re.fullmatch(
            rf"[0-9a-f]{{64}}  {name}-([0-9a-f]{{40}})\.tar\.gz", pins[0]
        )):
            raise ValueError(f"expected one pinned {name} archive")
        catalog["actions/" + name].add(pin[1])
    return catalog


def artifact_review(action, revision, args):
    # Report shapes only. Input values may contain private paths or credentials.
    if not isinstance(args, dict) or not all(isinstance(v, str) for v in args.values()):
        return ["invalid artifact inputs"]
    review = []
    if not re.fullmatch(rf"v[4-{MAJORS[action]}]", revision):
        review.append("artifact revision outside supported tags")
    if args.keys() - ARTIFACT_INPUTS[action]:
        review.append("additional artifact inputs")
    if action == "actions/download-artifact" and not args.get("name"):
        review.append("artifact download without a single name")
    path = args.get("path", "")
    if action == "actions/upload-artifact" and not path:
        review.append("missing artifact upload path")
    expressions = [value for value in args.values() if "${{" in value]
    if expressions:
        review.append("artifact input expression")
        # Limit the report to known context names. Do not echo expression text.
        for field in ("github.run_id", "github.run_attempt", "github.sha", "github.workspace", "runner.temp"):
            if any(re.search(rf"\b{re.escape(field)}\b", value, re.I) for value in expressions):
                review.append(f"artifact input mentions {field}")
    if "\n" in path.strip():
        review.append("multiline artifact path")
    if any(c in path for c in "*?[]"):
        review.append("artifact path pattern")
    if path.startswith(("/", "~", "!")) or ".." in path.split("/"):
        review.append("artifact path requires workspace review")
    return review


def inventory(data):
    workflow = yaml.load(data.decode("utf-8"), Loader=Source)
    if not isinstance(workflow, dict) or "on" not in workflow or not workflow.get("jobs"):
        raise ValueError("missing on or jobs")
    events = workflow["on"]
    if isinstance(events, str):
        events = [events]
    if not isinstance(events, (dict, list)) or not isinstance(workflow["jobs"], dict):
        raise ValueError("invalid on or jobs")
    uses, calls, labels, signals = set(), set(), set(), set()
    artifacts = {}
    commands = {}
    for job_id, job in workflow["jobs"].items():
        if not isinstance(job, dict):
            raise ValueError("invalid job")
        if "uses" in job:
            calls.add(job["uses"])
            signals.add("reusable workflow")
            continue
        if "container" in job or "services" in job:
            signals.add("job or service container")
        platform = job.get("runs-on")
        if not isinstance(platform, str):
            signals.add("non-scalar or absent runs-on")
        elif match := re.fullmatch(r"\$\{\{\s*matrix\.([\w-]+)\s*\}\}", platform):
            # Inventory declared targets only. Exclusions and expressions need a real planner.
            strategy = job.get("strategy")
            matrix = strategy.get("matrix") if isinstance(strategy, dict) else None
            if not isinstance(matrix, dict):
                matrix = {}
            axis = matrix.get(match[1])
            if isinstance(axis, list) and axis and all(isinstance(v, str) for v in axis):
                labels.update(axis)
            else:
                signals.add("matrix requires resolution")
            if "include" in matrix or "exclude" in matrix:
                signals.add("matrix requires resolution")
                for item in matrix.get("include", []):
                    if isinstance(item, dict) and isinstance(item.get(match[1]), str):
                        labels.add(item[match[1]])
        elif "${{" in platform:
            signals.add("expression in runs-on")
        else:
            labels.add(platform)
        for index, step in enumerate(job.get("steps", []), 1):
            if not isinstance(step, dict):
                raise ValueError("invalid step")
            if "uses" in step:
                if not isinstance(step["uses"], str):
                    raise ValueError("invalid uses")
                uses.add(step["uses"])
                action, _, revision = step["uses"].partition("@")
                if action in ARTIFACT_INPUTS:
                    review = artifact_review(action, revision, step.get("with", {}))
                    artifacts.setdefault(job_id, []).append({
                        "step": index, "action": action, "review": review,
                    })
                    signals.update(review)
            script = step.get("run", "")
            # Report mentions only. Shell syntax, comments and generated file
            # contents are not execution evidence and can include credentials.
            files = set(re.findall(r"\bGITHUB_(?:ENV|OUTPUT|PATH|STATE|STEP_SUMMARY)\b", script))
            if files:
                commands.setdefault(job_id, []).append({"step": index, "mentions": sorted(files)})
                for name in files & {"GITHUB_STATE", "GITHUB_STEP_SUMMARY"}:
                    signals.add(f"run mentions {name}, which is discarded")
            if re.search(r"\b(?:github\.com|githubusercontent\.com|ghcr\.io)\b", script, re.I):
                signals.add("GitHub host in run")
    if not all(isinstance(name, str) for name in calls):
        raise ValueError("invalid uses")
    return {
        "events": sorted(events),
        "uses": sorted(uses),
        "artifact_steps": artifacts,
        "command_files": commands,
        "calls": sorted(calls),
        "runner_labels": sorted(labels),
        "outside_linux_profile": sorted(labels - LINUX_LABELS),
        "review": sorted(signals),
    }


def dependencies(root, files):
    # Only the bounded, already inspected Git tree can supply workflow bytes.
    # Visit each file once per root even when several jobs share a callee.
    active = set()
    resolved = {}
    nested = set()
    review = set(root["review"])
    labels = set(root["runner_labels"])

    def visit(row):
        active.add(row["path"])
        for call in row["calls"]:
            if not call.startswith("./"):
                review.add(f"external workflow: {call}")
                continue
            path = call[2:]
            target = files.get(path)
            if path in active:
                review.add(f"workflow cycle: {path}")
            elif not target or "error" in target:
                review.add(f"unavailable workflow: {path}")
            elif "workflow_call" not in target["events"]:
                review.add(f"missing workflow_call: {path}")
            elif path not in resolved:
                resolved[path] = target["oid"]
                nested.update(target["uses"])
                labels.update(target["runner_labels"])
                review.update(target["review"])
                visit(target)
        active.remove(row["path"])

    visit(root)
    root.update(
        local_workflows=resolved,
        nested_uses=sorted(nested),
        runner_labels=sorted(labels),
        outside_linux_profile=sorted(labels - LINUX_LABELS),
        review=sorted(review),
    )


def scan(repo, commit):
    def git(*args):
        return subprocess.check_output(["git", "--no-lazy-fetch", "--no-replace-objects", "-C", repo, *args])

    if not re.fullmatch("[0-9a-f]{40}", commit) or git("cat-file", "-t", commit) != b"commit\n":
        raise ValueError("expected a complete commit SHA")
    tree = git("ls-tree", "-zl", commit, "--", ".github/workflows/")
    files = []
    total = 0
    for entry in tree.split(b"\0"):
        if not entry:
            continue
        fields, path = entry.split(b"\t", 1)
        if not path.endswith((b".yml", b".yaml")):
            continue
        mode, _, oid, size = fields.split()
        row = {"path": path.decode("utf-8"), "oid": oid.decode("ascii")}
        files.append(row)
        if mode not in (b"100644", b"100755"):
            row["error"] = "not a regular Git file"
        else:
            total += int(size)
            if int(size) > 64 * 1024:
                row["error"] = "exceeds 64 KiB"
    if len(files) > 32 or total > 1024 * 1024:
        raise ValueError("workflow tree exceeds 32 files or 1 MiB")
    for row in files:
        if "error" in row:
            continue
        data = git("cat-file", "blob", row["oid"])
        try:
            row.update(inventory(data))
        except yaml.MarkedYAMLError as error:
            mark = error.problem_mark
            row["error"] = f"invalid YAML at line {mark.line + 1}" if mark else "invalid YAML"
        except (yaml.YAMLError, UnicodeError, RecursionError, TypeError):
            row["error"] = "unsupported YAML or field type"
        except ValueError as error:
            row["error"] = str(error)
    # Only inherit direct findings. A cycle is reported relative to its
    # caller, so following a previously expanded row would depend on file order.
    by_path = {row["path"]: row.copy() for row in files}
    catalog = catalog_revisions()
    for row in files:
        if "error" in row:
            continue
        if row.get("calls"):
            dependencies(row, by_path)
        gaps = {}
        for ref in sorted(set(row["uses"]).union(row.get("nested_uses", []))):
            action, _, revision = ref.partition("@")
            if action not in catalog:
                gaps[ref] = "action absent from catalog"
            elif revision not in catalog[action]:
                gaps[ref] = "action revision absent from catalog"
        row["catalog_gaps"] = gaps
    return {"commit": commit, "workflows": files}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path)
    parser.add_argument("commit")
    args = parser.parse_args()
    print(json.dumps(scan(args.repo, args.commit), sort_keys=True, indent=2))
