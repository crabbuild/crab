"""Count morning sightings in a field notebook."""

import csv
from pathlib import Path


def total(records):
    counts = [int(row["count"]) for row in records]
    if any(count < 0 for count in counts):
        raise ValueError("Sightings must be non-negative")
    return sum(counts)


if __name__ == "__main__":
    with Path(__file__).with_name("observations.csv").open(newline="") as source:
        print(total(csv.DictReader(source)))
