#!/usr/bin/env python3
"""Trial: what a `git push` costs with and without Actions.

One server without Actions, then one with an approval for `main`. Both take the same commits on `main`
and on a branch that no approval names. Every job of the workflow is skipped, so no sandbox competes.
"""
import argparse, collections, json, os, shutil, statistics, tempfile, time
from pathlib import Path

from trial import Trial, say, tidy

WORKFLOW = """on: push
permissions: {}
jobs:
  never:
    if: github.ref == 'refs/heads/other'
    runs-on: ubuntu-latest
    steps:
      - run: "true"
"""


def measure(trial, label, count):
    taken = {"main": [], "side": []}
    for number in range(count + 2):
        (trial.src / "note").write_text(f"{label} {number}\n")
        trial.commit(f"{label} {number}")
        # Neither branch always goes first.
        for branch in ("main", "side") if number % 2 else ("side", "main"):
            start = time.time()
            trial.push(f"HEAD:refs/heads/{branch}")
            end = time.time()
            # The first pushes of a server fill its caches.
            if number > 1:
                taken[branch].append((start, end))
            time.sleep(trial.args.pause)
    time.sleep(2)
    trace = [line.split(" ", 2) for line in (trial.root / "trace").read_text().splitlines()]
    trace = [(float(at), method, kind) for at, method, kind in trace]
    for branch, spans in taken.items():
        seconds = sorted(end - start for start, end in spans)
        within = [sum(start <= at <= end for at, _, _ in trace) for start, end in spans]
        after = [sum(start <= at <= start + trial.args.pause for at, _, _ in trace) for start, _ in spans]
        say(f"{label:8} {branch}: median {statistics.median(seconds):.3f} s, 90% {seconds[int(len(seconds) * 0.9) - 1]:.3f} s,",
            f"requests during the push {statistics.median(within)}, within {trial.args.pause} s {statistics.median(after)}")
        kinds = collections.Counter((m, k) for start, end in spans for at, m, k in trace if start <= at <= end)
        say("        ", ", ".join(f"{n / len(spans):.1f} {m} {k}" for (m, k), n in kinds.most_common(14)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "media", "receipt"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--memory", default="6400M")
    parser.add_argument("--slots", type=int, default=1)
    parser.add_argument("--port", type=int)
    parser.add_argument("--pushes", type=int, default=15)
    parser.add_argument("--pause", type=float, default=2.0)
    parser.add_argument("--delay", type=float, default=0, help="milliseconds that every storage request takes longer")
    args = parser.parse_args()
    args.count, args.hold = True, False
    os.umask(0o077)
    root = Path(tempfile.mkdtemp(prefix="latency-", dir=os.environ["TMPDIR"]))
    say("trial", root, "delay", args.delay, "ms")
    trial = Trial(args, root)
    try:
        trial.configure()
        trial.server("repository", "create", "--owner", "team", "--name", "project", "--prefix", "team/project")
        (root / "src/.github/workflows").mkdir(parents=True)
        (root / "src/.github/workflows/ci.yml").write_text(WORKFLOW)
        trial.git("init", "--initial-branch=main", "--object-format=sha1", ".")
        with trial.serve():
            trial.server("cells", "initialize-directory")
            trial.commit("add project")
            trial.push("main")
            trial.push("HEAD:refs/heads/side")
            plan = trial.preview(event="push", branch="main")
            assert plan["matched"], plan
            measure(trial, "without", args.pushes)
            assert trial.runs() == []
        trial.approve(json.loads(args.receipt.read_text()), {"push": plan}, [])
        with trial.serve():
            measure(trial, "with", args.pushes)
            runs = trial.runs()
            assert len(runs) >= min(args.pushes, 20) and {r["status"] for r in runs} == {"skipped"}, runs[:3]
            say("every push of main recorded its run")
    finally:
        trial.counter.terminate()
        trial.refusals()
    tidy()
    shutil.rmtree(root)


if __name__ == "__main__":
    main()
