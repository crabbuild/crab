"""Evaluate this notebook's two small Safetensors checkpoints with Python 3."""

import csv
import json
from pathlib import Path
import struct

ROOT = Path(__file__).parent


def load(name):
    data = (ROOT / (name + ".safetensors")).read_bytes()
    if data.startswith(b"version https://git-lfs"):
        raise ValueError("Fetch the weights with git lfs pull first")
    size = struct.unpack_from("<Q", data)[0]
    header = json.loads(data[8:8 + size])
    if header.get("classifier.weight") != {
        "dtype": "F32", "shape": [2, 2], "data_offsets": [0, 16]
    }:
        raise ValueError("Expected the two-feature field classifier")
    return struct.unpack("<4f", data[8 + size:])


def predict(weights, shell, claw):
    a, b, c, d = weights
    return "shore" if a * shell + b * claw >= c * shell + d * claw else "fiddler"


def evaluate(name, rows):
    weights = load(name)
    correct = sum(
        predict(weights, int(row["shell_mm"]), int(row["claw_mm"])) == row["species"]
        for row in rows
    )
    return {"correct": correct, "total": len(rows), "example_40_25": predict(weights, 40, 25)}


if __name__ == "__main__":
    with (ROOT / "test.csv").open(newline="") as source:
        test = list(csv.DictReader(source))
    results = {name: evaluate(name, test) for name in ("baseline", "classifier")}
    print(json.dumps(results, indent=2))
    if results != json.loads((ROOT / "metrics.json").read_text()):
        raise SystemExit("Results differ from the recorded evaluation")
