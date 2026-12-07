#!/usr/bin/env python3
"""Write and read an Iceberg table on a Crab branch with PyIceberg.

Needs a crab-server that serves `[s3]`, a repository with the branch already
pushed, and an S3 access key from the account's settings. Install the client
with `pip install "pyiceberg[pyarrow,rest-sigv4]>=0.12"`, then run:

    export AWS_ACCESS_KEY_ID=CRAB... AWS_SECRET_ACCESS_KEY=...
    python3 crates/crab-server/tests/demo_iceberg.py \
        --server http://127.0.0.1:8080 --s3 http://127.0.0.1:9000 \
        --warehouse acme/datasets/iceberg-demo

To try it without a deployment, build `packages/ui`, then serve a catalog
from memory in another terminal:

    export CRAB_ICEBERG_DEMO_DIR="$(mktemp -d)"
    RUST_MIN_STACK=8388608 cargo test -p crab-server --lib -- \
        --ignored --exact iceberg::tests::demo_server --nocapture

Once it prints its settings file, export it here with
`set -a; . "$CRAB_ICEBERG_DEMO_DIR/server.env"; set +a` and run this script
with `--server "$SERVER" --s3 "$S3" --warehouse team/private/iceberg-demo`.
Interrupt the server to list the branch's commits.

Every catalog change below is one Git commit on the branch. Table pointers
are files under `.iceberg/`, and table files live in the repository's table
storage bucket, `s3://<repository id>--tables/`.
"""

import argparse
import logging
import os

import pyarrow as pa
from pyiceberg.catalog import load_catalog
from pyiceberg.exceptions import CommitFailedException

SCHEMA = pa.schema([("id", pa.int64()), ("event", pa.string())])


def catalog(args, warehouse):
    return load_catalog(
        "crab",
        **{
            "type": "rest",
            "uri": f"{args.server.rstrip('/')}/api/iceberg",
            "warehouse": warehouse,
            "rest.sigv4-enabled": "true",
            "rest.signing-name": "execute-api",
            "rest.signing-region": "us-east-1",
            "client.access-key-id": os.environ["AWS_ACCESS_KEY_ID"],
            "client.secret-access-key": os.environ["AWS_SECRET_ACCESS_KEY"],
            "client.region": "us-east-1",
            "s3.endpoint": args.s3.rstrip("/"),
            "s3.path-style-access": "true",
        },
    )


def rows(*events):
    ids, names = zip(*events)
    return pa.table({"id": list(ids), "event": list(names)}, schema=SCHEMA)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--server", required=True, help="crab-server public URL")
    parser.add_argument("--s3", required=True, help="crab-server S3 listener URL")
    parser.add_argument("--warehouse", required=True, help="<owner>/<repository>/<branch>")
    parser.add_argument("--base", default="main", help="branch the demo branch will merge into")
    args = parser.parse_args()
    owner, repository, branch = args.warehouse.split("/", 2)

    tables = catalog(args, args.warehouse)
    tables.create_namespace_if_not_exists("demo")
    table = tables.create_table_if_not_exists("demo.events", schema=SCHEMA)
    print(f"Table demo.events on {branch}: {table.location()}")

    table.append(rows((1, "signup"), (2, "login")))
    first = table.current_snapshot().snapshot_id
    table.append(rows((3, "purchase")))
    print(f"Rows now: {table.scan().to_arrow().num_rows}")
    print(f"Rows at snapshot {first}: {table.scan(snapshot_id=first).to_arrow().num_rows}")

    # A writer holding an older version cannot replace the newer one: Crab
    # answers 409, and PyIceberg reloads the table and retries. PyIceberg
    # then deletes the files of the refused attempt, which table storage
    # refuses, so they stay until cleanup exists.
    logging.getLogger("pyiceberg.table.update.snapshot").setLevel(logging.ERROR)
    stale = tables.load_table("demo.events")
    table.append(rows((4, "refund")))
    try:
        stale.append(rows((5, "late")))
        rows_now = stale.scan().to_arrow().num_rows
        print(f"The stale append was refused, then retried on the new version: {rows_now} rows")
    except CommitFailedException as error:
        print(f"The stale append was refused: {error}")

    base = catalog(args, f"{owner}/{repository}/{args.base}")
    visible = base.table_exists("demo.events")
    print(f"demo.events on {args.base} before a pull request merges {branch}: {visible}")
    print(f"Metadata: {tables.load_table('demo.events').metadata_location}")
    print(f"Pointer: .iceberg/demo/events.json on {branch}; its history is the table's")


if __name__ == "__main__":
    main()
