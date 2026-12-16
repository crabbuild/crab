"""Run trusted Spark jobs and Spark or Trino quality checks against Crab tables."""

import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import re
import time
from urllib.parse import urlsplit


def configure(builder, server, warehouse, storage):
    options = {
        "type": "rest", "uri": f"{server.rstrip('/')}/api/iceberg", "warehouse": warehouse,
        "rest.auth.type": "sigv4", "rest.auth.sigv4.delegate-auth-type": "none",
        "rest.signing-name": "execute-api", "rest.signing-region": "us-east-1",
        "io-impl": "org.apache.iceberg.aws.s3.S3FileIO",
        "client.region": "us-east-1", "s3.endpoint": storage, "s3.path-style-access": "true",
    }
    builder = (builder.config("spark.sql.extensions", "org.apache.iceberg.spark.extensions.IcebergSparkSessionExtensions")
               .config("spark.sql.catalog.crab", "org.apache.iceberg.spark.SparkCatalog"))
    for name, value in options.items():
        builder = builder.config(f"spark.sql.catalog.crab.{name}", value)
    return builder


def compact(spark, table, target_mib, sort_columns, rewrite_all=False):
    if not re.fullmatch(r"[a-z0-9_]+(?:[.][a-z0-9_]+){1,16}", table):
        raise ValueError("Choose a namespace and table under the configured warehouse")
    if not 64 <= target_mib <= 512:
        raise ValueError("Target file size must be between 64 and 512 MiB")
    if any(not re.fullmatch(r"[a-zA-Z_][a-zA-Z0-9_]*", column) for column in sort_columns):
        raise ValueError("Choose top-level sort columns")
    strategy = "strategy => 'binpack'"
    if sort_columns:
        ordering = ", ".join(f"`{name}` ASC NULLS FIRST" for name in sort_columns)
        strategy = f"strategy => 'sort', sort_order => '{ordering}'"
    # Iceberg groups files by partition and commits the rewrite in one
    # transaction. Avoid partial progress and a second delete cleanup commit.
    return spark.sql(
        f"CALL crab.system.rewrite_data_files(table => '{table}', {strategy}, "
        f"options => map('target-file-size-bytes','{target_mib * 1024**2}',"
        f"'rewrite-all','{str(rewrite_all).lower()}','partial-progress.enabled','false'))"
    ).first()


def check(statement, engine, first):
    """An operator check returns one row per violation. Never log row values."""
    started = time.monotonic()
    sql = statement.strip().removesuffix(";")
    if not sql:
        raise ValueError("A check requires a query")
    report = {"engine": engine, "sql_sha256": hashlib.sha256(sql.encode()).hexdigest(), "status": "error"}
    try:
        failed = first(f"SELECT 1 FROM ({sql}) AS violations LIMIT 1") is not None
        report["status"] = "failed" if failed else "passed"
    finally:
        report["elapsed_ms"] = round((time.monotonic() - started) * 1000)
        print(json.dumps(report), flush=True)
    return 2 if failed else 0


def check_cursor(statement, cursor):
    def first(query):
        cursor.execute(query)
        return cursor.fetchone()

    return check(statement, "trino", first)


def trino_check(statement, origin, user, catalog):
    from trino.auth import JWTAuthentication
    from trino.dbapi import connect

    url = urlsplit(origin)
    if (url.scheme != "https" or not url.hostname or url.username is not None
            or url.path not in ("", "/") or url.query or url.fragment):
        raise ValueError("Choose the HTTPS origin of a configured Trino coordinator")
    auth = JWTAuthentication(os.environ["TRINO_JWT"])
    with closing(connect(host=url.hostname, port=url.port or 443, http_scheme="https",
                         user=user, auth=auth, catalog=catalog, source="crab-quality")) as client:
        with closing(client.cursor()) as cursor:
            return check_cursor(statement, cursor)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", help="Crab public origin")
    parser.add_argument("--storage", help="Crab S3 endpoint")
    parser.add_argument("--warehouse", help="owner/repository/ref")
    jobs = parser.add_subparsers(dest="job", required=True)
    query = jobs.add_parser("sql", help="Run an operator-owned Spark SQL file")
    query.add_argument("statement", type=Path)
    query.add_argument("--explain", action="store_true")
    for name in ("check", "trino-check"):
        gate = jobs.add_parser(name, help="Exit 2 if the SQL query returns violations")
        gate.add_argument("statement", type=Path)
        if name == "trino-check":
            gate.add_argument("--coordinator", required=True)
            gate.add_argument("--user", required=True)
            gate.add_argument("--catalog", default="crab")
    rewrite = jobs.add_parser("compact")
    rewrite.add_argument("table", help="namespace.table")
    rewrite.add_argument("--target-mib", type=int, default=512)
    rewrite.add_argument("--sort", action="append", default=[], help="Ascending column, repeat for multiple keys")
    rewrite.add_argument("--rewrite-all", action="store_true")
    args = parser.parse_args()
    if args.job == "trino-check":
        if args.server or args.storage or args.warehouse:
            parser.error("Trino uses its configured catalog. Omit Spark warehouse options.")
        return trino_check(args.statement.read_text(encoding="utf-8"), args.coordinator,
                           args.user, args.catalog)
    if not (args.server and args.storage and args.warehouse):
        parser.error("Spark jobs require --server, --storage and --warehouse")
    from pyspark.sql import SparkSession

    builder = SparkSession.builder.appName(f"Crab Tables {args.job}")
    spark = configure(builder, args.server, args.warehouse, args.storage).getOrCreate()
    try:
        if args.job == "compact":
            print(compact(spark, args.table, args.target_mib, args.sort, args.rewrite_all))
        else:
            sql = args.statement.read_text(encoding="utf-8")
            if args.job == "check":
                return check(sql, "spark", lambda query: spark.sql(query).first())
            if args.explain:
                spark.sql("EXPLAIN FORMATTED " + sql).show(truncate=False)
            else:
                spark.sql(sql).show(1000, truncate=False)
    finally:
        spark.stop()


if __name__ == "__main__":
    raise SystemExit(main())
