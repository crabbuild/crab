"""Pinned real-engine qualification for the Crab Server Iceberg catalog."""

import concurrent.futures
import hashlib
import json
import os
import re
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from contextlib import closing
from pathlib import Path
from urllib.parse import urlsplit

import boto3
import pyarrow as pa
import requests
from botocore.config import Config
from botocore.exceptions import ClientError
from pyiceberg.catalog import load_catalog
from pyiceberg.exceptions import CommitFailedException, CommitStateUnknownException, ServiceUnavailableError

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "deploy"))
from iceberg_append import TableAppender, during_handoff
from iceberg_journal import new_request_id

SERVER, S3 = os.environ["CRAB_ICEBERG_SERVER"], os.environ["CRAB_ICEBERG_S3"]
PUBLIC_HOST = os.environ.get("CRAB_ICEBERG_PUBLIC_HOST", urlsplit(SERVER).netloc)
WAREHOUSE = "team/private/"
KEY = os.environ["AWS_ACCESS_KEY_ID"]
SECRET = os.environ["AWS_SECRET_ACCESS_KEY"]
SCHEMA = pa.schema([("id", pa.int64())])


def catalog(ref, server=SERVER, s3=S3):
    return load_catalog("crab", **{
        "type": "rest", "uri": f"{server}/api/iceberg", "warehouse": WAREHOUSE + ref,
        "client.region": "us-east-1", "s3.endpoint": s3, "s3.path-style-access": "true",
        "client.access-key-id": KEY, "client.secret-access-key": SECRET,
        "rest.sigv4-enabled": "true", "rest.signing-name": "execute-api",
        "rest.signing-region": "us-east-1",
        "header.Host": PUBLIC_HOST,
    })


def rows(*ids):
    return pa.table({"id": list(ids)}, schema=SCHEMA)


def assert_ids(table, expected):
    assert sorted(table.scan().to_arrow()["id"].to_pylist()) == list(expected)


def s3_client(endpoint):
    return boto3.client(
        "s3", endpoint_url=endpoint, region_name="us-east-1",
        config=Config(read_timeout=300, s3={"addressing_style": "path"}),
    )


def large_objects(location):
    bucket, prefix = urlsplit(location).netloc, urlsplit(location).path.strip("/")
    part = bytes(range(256)) * (8 * 1024 * 1024 // 256)

    def contents(number):
        return number.to_bytes(4, "big") + part[4:]

    def multipart(job):
        suffix, endpoint = job
        client = s3_client(endpoint)
        key = f"{prefix}/qualification/{suffix}"
        upload = client.create_multipart_upload(Bucket=bucket, Key=key)["UploadId"]
        parts = []
        for number in range(1, 65):
            result = client.upload_part(
                Bucket=bucket, Key=key, UploadId=upload, PartNumber=number, Body=contents(number),
            )
            parts.append({"PartNumber": number, "ETag": result["ETag"]})
        payload = dict(Bucket=bucket, Key=key, UploadId=upload, MultipartUpload={"Parts": parts})
        first = client.complete_multipart_upload(**payload)["ETag"]
        assert client.complete_multipart_upload(**payload)["ETag"] == first
        return key

    peer_endpoint = os.environ["CRAB_ICEBERG_PEER_S3"]
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        keys = list(pool.map(multipart, (("one", S3), ("two", peer_endpoint))))
        peer = s3_client(peer_endpoint)

        def read_range(job):
            key, offset = job
            start = offset * len(part)
            end = start + len(part) - 1
            with peer.get_object(Bucket=bucket, Key=key, Range=f"bytes={start}-{end}")["Body"] as body:
                assert hashlib.sha256(body.read()).digest() == hashlib.sha256(contents(offset + 1)).digest()

        list(pool.map(read_range, ((key, offset) for key in keys for offset in (0, 31, 63))))
    try:
        peer.put_object(Bucket=bucket, Key=keys[0], Body=b"replacement")
    except ClientError as error:
        assert error.response["ResponseMetadata"]["HTTPStatusCode"] == 412
    else:
        raise AssertionError("An immutable multipart object was overwritten")
    assert peer.head_object(Bucket=bucket, Key=keys[0])["ContentLength"] == 512 * 1024 * 1024
    print("Two concurrent 512 MiB multipart objects and peer range scans passed", flush=True)


def spark_gate(root, *, native_query=False, distributed=False, fleet=False):
    from pyspark.sql import SparkSession

    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "deploy"))
    import iceberg_jobs

    builder = (
        SparkSession.builder.master("local-cluster[2,1,1024]" if distributed else "local[2]").appName("Crab Iceberg qualification")
        .config("spark.ui.enabled", "false")
        .config("spark.driver.host", "127.0.0.1")
        .config("spark.driver.bindAddress", "127.0.0.1")
        .config("spark.sql.shuffle.partitions", "2")
        .config("spark.local.dir", str(root / "spark"))
        .config("spark.sql.warehouse.dir", str(root / "warehouse"))
        .config("spark.jars", os.environ["CRAB_ICEBERG_JARS"])
        .config("spark.sql.catalog.source", "org.apache.iceberg.spark.SparkCatalog")
        .config("spark.sql.catalog.source.type", "hadoop")
        .config("spark.sql.catalog.source.warehouse", str(root / "source"))
    )
    if distributed:
        builder = (builder.config("spark.executor.cores", "1")
                   .config("spark.executor.memory", "768m")
                   .config("spark.sql.iceberg.data-planning-mode", "distributed")
                   .config("spark.sql.iceberg.delete-planning-mode", "distributed"))
    spark = iceberg_jobs.configure(builder, SERVER, WAREHOUSE + "dev", S3).getOrCreate()
    spark.sparkContext.setLogLevel("ERROR")
    try:
        if distributed:
            return spark_distributed_scan(spark)
        if fleet:
            return native_fleet(spark)
        assert spark.sql("SELECT count(*) FROM crab.qualification.events").first()[0] == 4
        first = lambda sql: spark.sql(sql).first()
        assert iceberg_jobs.check("SELECT id FROM crab.qualification.events WHERE id IS NULL", "spark", first) == 0
        assert iceberg_jobs.check("SELECT id FROM crab.qualification.events WHERE id = 0", "spark", first) == 2
        table = "crab.qualification.spark_rows"
        spark.sql(f"CREATE TABLE {table} USING iceberg TBLPROPERTIES "
                  "('format-version'='2','write.delete.mode'='merge-on-read') AS SELECT id FROM range(4)")
        original = spark.sql(f"SELECT snapshot_id FROM {table}.snapshots").first()[0]
        spark.sql(f"DELETE FROM {table} WHERE id = 1")
        assert spark.sql(f"SELECT count(*) FROM {table}.files WHERE content = 1").first()[0] > 0
        assert spark.sql(f"SELECT count(*) FROM {table} VERSION AS OF {original}").first()[0] == 4
        assert_ids(catalog("dev").load_table("qualification.spark_rows"), (0, 2, 3))
        spark.sql(f"ALTER TABLE {table} ADD COLUMN event STRING")
        spark.sql(f"ALTER TABLE {table} ADD PARTITION FIELD bucket(4, id)")
        spark.sql(f"MERGE INTO {table} t USING (SELECT 2L AS id, 'updated' AS event UNION ALL SELECT 4L, 'new') s "
                  "ON t.id=s.id WHEN MATCHED THEN UPDATE SET * WHEN NOT MATCHED THEN INSERT *")
        assert spark.sql(f"SELECT event FROM {table} WHERE id=2").first()[0] == "updated"
        assert spark.sql(f"SELECT event FROM {table} WHERE id=4").first()[0] == "new"
        spark.sql(f"INSERT OVERWRITE {table} SELECT 9L, 'replacement'")
        assert [(row.id, row.event) for row in spark.sql(f"SELECT * FROM {table}").collect()] == [
            (9, "replacement"),
        ]
        assert spark.sql("SELECT id FROM crab.qualification.equality ORDER BY id").collect() == [
            (0,), (2,), (3,),
        ]
        compacted = "crab.qualification.compacted"
        spark.sql(f"CREATE TABLE {compacted} (id BIGINT) USING iceberg TBLPROPERTIES ('format-version'='2')")
        for value in range(4):
            spark.sql(f"INSERT INTO {compacted} VALUES ({value})")
        before = catalog("dev").load_table("qualification.compacted").current_snapshot().snapshot_id
        rewrite = spark.sql("CALL crab.system.rewrite_data_files("
                            "table => 'qualification.compacted', "
                            "options => map('min-input-files', '2'))").first()
        assert rewrite.rewritten_data_files_count == 4
        assert 0 < rewrite.added_data_files_count < rewrite.rewritten_data_files_count
        assert spark.sql(f"SELECT id FROM {compacted} ORDER BY id").collect() == [(0,), (1,), (2,), (3,)]
        assert spark.sql(f"SELECT count(*) FROM {compacted} VERSION AS OF {before}").first()[0] == 4
        assert_ids(catalog("dev").load_table("qualification.compacted"), range(4))
        print("Spark compacted four Iceberg data files and preserved the pre-compaction snapshot", flush=True)
        spark_equality_upgrade(spark, iceberg_jobs)
        spark_v3(spark)
        spark_partitioned_rewrite(spark, iceberg_jobs)
        spark_schema_rewrite(spark, iceberg_jobs)
        spark_scan_planning(spark)
        spark_spatial_avro(spark)
        refresh_gate()
        if native_query:
            compare_native_queries(spark)
    finally:
        spark.stop()
    print("Spark staged create, all v2 DELETE types, time travel, evolution, MERGE and overwrite passed", flush=True)


def spark_distributed_scan(spark):
    """Schedule real scan tasks on two separate Spark executor JVMs."""
    table = "crab.qualification.scheduled"
    spark.sql(f"""CREATE TABLE {table} USING iceberg PARTITIONED BY (dept)
        TBLPROPERTIES ('format-version'='3','write.delete.mode'='merge-on-read',
                       'read.split.target-size'='4194304')
        AS SELECT /*+ COALESCE(1) */ id, CAST(id % 16 AS INT) AS dept FROM range(160)""")
    spark.sql(f"DELETE FROM {table} WHERE id < 16")
    snapshot = catalog("dev").load_table("qualification.scheduled").current_snapshot().snapshot_id
    spark.sql(f"INSERT INTO {table} VALUES (160, 0)")
    frame = spark.sql(f"SELECT id FROM {table} VERSION AS OF {snapshot}")
    # Materialize planning before tagging the scan. No exchanges or reductions
    # can contribute a second executor to the final result stage.
    partitions = frame._jdf.queryExecution().executedPlan().execute().getNumPartitions()
    assert partitions == 16, partitions
    context = spark.sparkContext
    group = "pinned-scan"
    context.setJobGroup(group, "Read pinned Iceberg splits")
    rows = frame.collect()
    assert sorted(row.id for row in rows) == list(range(16, 160))
    tracker = context.statusTracker()
    store = context._jsc.sc().statusStore()
    for job in tracker.getJobIdsForGroup(group):
        for stage in tracker.getJobInfo(job).stageIds:
            info = tracker.getStageInfo(stage)
            if info.numTasks != partitions:
                continue
            tasks = store.taskList(stage, info.currentAttemptId, partitions).iterator()
            executors = set()
            while tasks.hasNext():
                executors.add(tasks.next().executorId())
            assert len(executors) == 2 and "driver" not in executors, executors
            print("Spark pinned scan", partitions, "tasks", len(executors), "executors", len(rows), "rows", flush=True)
            return
    raise AssertionError("Missing pinned scan stage")


def timed_query(response, start, received):
    elapsed = (time.monotonic() - start) * 1000
    parts = response.headers["server-timing"].split(",")
    phases = {name.strip(): float(value) for name, value in
              (part.split(";dur=") for part in parts)}
    assert len(parts) == len(phases) and phases.keys() == {
        "admit", "view", "retain", "claim_queue", "claim_dispatch", "claim_ingress", "claim_transaction", "claim_gate", "claim_transport", "claim_handoff",
        "bind", "plan", "manifests", "read", "execute", "finish",
        "release_queue", "release_dispatch", "release_ingress", "release_transaction", "release_gate", "release_transport", "release_handoff", "authorize",
        "http_auth", "http_policy", "http_owner", "http_archive", "http_extract", "http_response",
    }, phases
    assert all(value >= 0 for value in phases.values()), phases
    for stage in ("claim", "release"):
        assert sum(phases[f"{stage}_{part}"] for part in ("ingress", "transaction", "gate", "transport")) > 0, phases
    # The HTTP library buffers the full body before returning. Keep client
    # decoding and result checks out of the transport and outer dispatch gap.
    http = (received - start) * 1000
    outside = http - sum(phases.values())
    phases["client"] = elapsed - http
    assert outside >= -0.01, (elapsed, phases)
    phases["outside"] = max(0, outside)
    return elapsed, phases


def report_tail(label, samples):
    times = [elapsed for elapsed, _ in samples]
    p95 = statistics.quantiles(times, n=20, method="inclusive")[18]
    # Each stage percentile must use the sum for each individual request.
    for stage in ("claim", "release"):
        totals = [sum(value for name, value in row.items() if name.startswith(stage + "_"))
                  for _, row in samples]
        stage_p95 = statistics.quantiles(totals, n=20, method="inclusive")[18]
        print(label, stage, "p95 ms", round(stage_p95, 2), flush=True)
    # Attribute the actual slow requests. Summing independent percentiles
    # would combine different requests and overstate their combined cost.
    tail = [phases for elapsed, phases in samples if elapsed >= p95]
    means = {name: round(statistics.mean(row[name] for row in tail), 2) for name in tail[0]}
    print(label, "median ms", round(statistics.median(times), 2), "p95 ms", round(p95, 2),
          "tail samples", len(tail), "mean phase ms", means, flush=True)


def native_fleet(spark):
    """Require two remote scans, including after delete-aware hash exchange."""
    names = ("fleet_events", "fleet_lookup")
    for name, length in zip(names, (600, 24), strict=True):
        spark.sql(f"""CREATE TABLE crab.qualification.{name} USING iceberg
            PARTITIONED BY (dept) TBLPROPERTIES ('format-version'='3',
            'write.delete.mode'='merge-on-read') AS SELECT /*+ COALESCE(1) */
            id, CAST(id % 6 AS INT) AS dept,
            CASE WHEN id % 7 = 0 THEN NULL ELSE concat('dépt-', CAST(id % 5 AS STRING)) END AS label
            FROM range({length})""")
    spark.sql("DELETE FROM crab.qualification.fleet_events WHERE id < 12")
    # Spread each grouping key across files independently of the reducer
    # key. Three balanced mappers each exceed the old 256 KiB output cap.
    spark.sql("""CREATE TABLE crab.qualification.fleet_large USING iceberg
        PARTITIONED BY (shard) TBLPROPERTIES ('format-version'='3') AS
        SELECT /*+ COALESCE(1) */ id, CAST(id % 97 AS INT) AS dept,
        CAST(id DIV 18000 AS INT) AS shard FROM range(108000)""")
    spark.sql("""CREATE TABLE crab.qualification.fleet_wide USING iceberg
        PARTITIONED BY (shard) TBLPROPERTIES ('format-version'='3') AS
        SELECT /*+ COALESCE(1) */ id, CAST(id % 97 AS INT) AS dept,
        CAST(id DIV 36000 AS INT) AS shard FROM range(216000)""")
    tables = catalog("dev")
    table = tables.load_table("qualification.fleet_events")
    repo = uuid.UUID(urlsplit(table.location()).netloc.split("--")[0])
    endpoint = f"{SERVER}/api/repos/team/private/tables"
    session = requests.Session()
    session.get(f"{SERVER}/auth/login?return_to=%2Fteam%2Fprivate", timeout=20).raise_for_status()
    headers = {
        "origin": SERVER, "x-crab-repository-id": str(repo),
        "x-csrf-token": session.get(f"{SERVER}/api/session", timeout=20).json()["csrf"],
    }
    commit = session.get(endpoint, params={"rev": "dev"}, timeout=20).json()["commit"]
    sources = [dict(alias=alias, namespace=["qualification"], table=name)
               for alias, name in zip(("a", "b"), names, strict=True)]
    cases = [
        "SELECT count(*) AS n, sum(id) AS total FROM a",
        "SELECT dept AS k, count(*) AS n, sum(id) AS total FROM a GROUP BY dept",
        "SELECT a.dept AS k, count(*) AS n, sum(a.id) AS total FROM a "
        "JOIN b ON a.dept=b.dept GROUP BY a.dept",
    ]
    workloads = []
    for index, sql in enumerate(cases):
        reference = sql.replace("FROM a", "FROM crab.qualification.fleet_events a")
        reference = reference.replace("JOIN b", "JOIN crab.qualification.fleet_lookup b")
        expected = [row.asDict() for row in spark.sql(reference).collect()]
        expected.sort(key=lambda row: row.get("k", 0))
        workloads.append((dict(sql=sql, inputs=sources[:2 if index == 2 else 1], rev="dev"),
                          expected))

    def sample(job):
        index, request_id = job
        query, expected = workloads[index]
        body = dict(query, request_id=request_id)
        start = time.monotonic()
        response = requests.post(f"{endpoint}/query", headers=headers, cookies=session.cookies,
                                 timeout=60, json=body)
        received = time.monotonic()
        if response.status_code == 503:
            return None
        response.raise_for_status()
        assert response.headers["x-crab-commit"] == commit
        actual = pa.ipc.open_stream(response.content).read_all().to_pylist()
        actual.sort(key=lambda row: row.get("k", 0))
        assert actual == expected, (query["sql"], actual, expected)
        scans = [item["scan"] for item in json.loads(response.headers["x-crab-table-inputs"])]
        for scan in scans:
            assert scan["remote_tasks"] >= 2 and not scan["task_replays"], scan
            if index:
                assert scan["exchange_bytes"] > 0 and scan["remote_reducers"] >= 2, scan
            if index == len(cases):
                assert scan["exchange_bytes"] > 3 * 256 * 1024, scan
                print("Native fleet large Spark matched, exchange bytes", scan["exchange_bytes"], flush=True)
            if index == len(cases) + 1:
                # Raw IPC exceeds all nine checkpoint buckets combined.
                assert scan["exchange_bytes"] > 9 * 256 * 1024 >= scan["checkpoint_bytes"] > 0, scan
                print("Native fleet wide Spark matched, exchange bytes", scan["exchange_bytes"],
                      "checkpoint bytes", scan["checkpoint_bytes"], flush=True)
        return timed_query(response, start, received)

    large = dict(sources[0], table="fleet_large")
    expected = spark.sql("""SELECT dept AS k, count(*) AS n, sum(id) AS total
        FROM crab.qualification.fleet_large GROUP BY dept ORDER BY dept""")
    workloads.append((dict(sql=cases[1], inputs=[large], rev="dev"),
                      [row.asDict() for row in expected.collect()]))
    assert sample((len(cases), str(new_request_id()))) is not None
    wide = dict(sources[0], table="fleet_wide")
    expected = spark.sql("""SELECT dept AS k, count(*) AS n, sum(id) AS total
        FROM crab.qualification.fleet_wide GROUP BY dept ORDER BY dept""")
    workloads.append((dict(sql=cases[1], inputs=[wide], rev="dev"),
                      [row.asDict() for row in expected.collect()]))
    assert sample((len(cases) + 1, str(new_request_id()))) is not None

    for sql in [
        "SELECT count(*) AS n, sum(a.id) AS total FROM a JOIN b ON a.dept=b.dept",
        "SELECT a.label AS k, count(*) AS n FROM a JOIN b ON a.label=b.label GROUP BY a.label",
    ]:
        reference = sql.replace("FROM a", "FROM crab.qualification.fleet_events a")
        reference = reference.replace("JOIN b", "JOIN crab.qualification.fleet_lookup b")
        expected = [row.asDict() for row in spark.sql(reference).collect()]
        expected.sort(key=lambda row: row.get("k", 0))
        workloads.append((dict(sql=sql, inputs=sources, rev="dev"), expected))
        assert sample((len(workloads) - 1, str(new_request_id()))) is not None
        print("Native fleet join Spark matched", sql, flush=True)

    for index in range(len(cases)):
        job = (index, str(new_request_id()))
        assert sample(job) is not None
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            times = []
            for _ in range(10):
                wave = list(pool.map(sample, [job] * 4))
                assert any(value is not None for value in wave), "no forward progress"
                times.extend(value for value in wave if value is not None)
        report_tail(f"Native fleet {index} Spark matched {len(times)} admitted {40 - len(times)} busy",
                    times)

    # Bound probes independently of SQL throughput. Verify the actual branch
    # head so a quick error or stale reply cannot count as good latency.
    def probe():
        times = []
        for route, params in (("commits", {"rev": "refs/heads/dev", "limit": 1}),
                              ("tables", {"rev": "dev"})):
            begin = time.monotonic()
            response = requests.get(f"{SERVER}/api/repos/team/private/{route}", params=params,
                                    cookies=session.cookies, timeout=20)
            response.raise_for_status()
            page = response.json()
            observed = page["items"][0]["oid"] if route == "commits" else page["commit"]
            assert observed == commit, (route, observed, commit)
            times.append((time.monotonic() - begin) * 1000)
        return times

    baseline = [probe() for _ in range(20)]
    loaded = []
    # Use fresh IDs under sustained load. Replaying a small fixed pool would
    # mask exhaustion of the repository's retry history.
    admitted = [0] * len(cases)
    waves = 0
    peak = 0
    start = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        while time.monotonic() - start < 300:
            batch = [((4 * waves + j) % len(cases), str(new_request_id())) for j in range(4)]
            tasks = [pool.submit(sample, job) for job in batch]
            measurement = pool.submit(probe) if len(loaded) < 20 else None
            wave = [task.result() for task in tasks]
            if measurement is not None:
                loaded.append(measurement.result())
            assert any(value is not None for value in wave), "mixed load stopped making progress"
            peak = max(peak, sum(value is not None for value in wave))
            for (index, _), value in zip(batch, wave, strict=True):
                if value is not None:
                    admitted[index] += 1
            waves += 1
    assert len(loaded) == len(baseline)
    for column, route in enumerate(("Git history", "Tables catalog")):
        idle, busy = (statistics.quantiles([row[column] for row in samples], n=20,
                                           method="inclusive")[18] for samples in (baseline, loaded))
        print(route, "p95 ms idle", round(idle, 2), "with SQL", round(busy, 2), flush=True)
    assert all(admitted) and peak >= 2 and sum(admitted) > 128, (admitted, peak)
    print("Native fleet mixed Spark matched", admitted, "admitted in", waves,
          "waves, peak admitted", peak, "busy", 4 * waves - sum(admitted), "elapsed seconds",
          round(time.monotonic() - start, 2), flush=True)


def compare_native_queries(spark):
    """Exercise the opt-in query worker on the authenticated demo server."""
    tables = catalog("dev")
    partitioned = "crab.qualification.v3_partitions"
    previous = tables.load_table("qualification.v3_partitions").current_snapshot().snapshot_id
    spark.sql(f"ALTER TABLE {partitioned} DROP PARTITION FIELD dept")
    spark.sql(f"INSERT INTO {partitioned} VALUES (100, 17)")
    # A single file larger than both the browser and query transfer budgets.
    # Two deletes force file-relative ordinals to survive row-group pruning.
    wide = "crab.qualification.v3_ranges"
    spark.sql(f"""CREATE TABLE {wide} USING iceberg TBLPROPERTIES (
        'format-version'='3','write.delete.mode'='merge-on-read',
        'write.parquet.compression-codec'='uncompressed',
        'write.parquet.row-group-size-bytes'='1048576',
        'write.parquet.page-size-bytes'='65536')
        AS SELECT /*+ COALESCE(1) */ id, repeat(sha2(cast(id as string), 256), 16) AS label
        FROM range(40960)""")
    sizes = spark.sql(f"SELECT file_size_in_bytes FROM {wide}.files WHERE content = 0").collect()
    assert len(sizes) == 1 and sizes[0][0] > 32 << 20, sizes
    spark.sql(f"DELETE FROM {wide} WHERE id IN (2, 40123)")
    batches = "crab.qualification.v3_batches"
    spark.sql(f"""CREATE TABLE {batches} USING iceberg TBLPROPERTIES (
        'format-version'='3', 'write.parquet.compression-codec'='uncompressed')
        AS SELECT /*+ COALESCE(1) */ id FROM range(250000)""")
    streamed = "crab.qualification.v3_streamed"
    spark.sql(f"""CREATE TABLE {streamed} USING iceberg TBLPROPERTIES (
        'format-version'='3', 'write.parquet.compression-codec'='uncompressed',
        'write.parquet.row-group-size-bytes'='2097152')
        AS SELECT /*+ COALESCE(1) */ id FROM range(4500000)""")
    keys = "crab.qualification.v3_keys"
    spark.sql(f"""CREATE TABLE {keys} USING iceberg TBLPROPERTIES ('format-version'='3')
        AS SELECT /*+ COALESCE(1) */ id FROM range(40000,40500)""")
    manifests = "crab.qualification.v3_manifests"
    spark.sql(f"""CREATE TABLE {manifests} (id BIGINT, dept INT, tag STRING, active BOOLEAN)
        USING iceberg PARTITIONED BY (dept) TBLPROPERTIES (
        'format-version'='3','write.delete.mode'='merge-on-read','commit.manifest-merge.enabled'='false')""")
    for i, dept in enumerate(("1", "2", "3", "NULL")):
        spark.sql(f"""INSERT INTO {manifests} VALUES
            ({i}, {dept}, 'keep', true), ({i+4}, {dept}, NULL, false)""")
    before_delete = str(tables.load_table("qualification.v3_manifests").current_snapshot().snapshot_id)
    spark.sql(f"DELETE FROM {manifests} WHERE dept=1 AND id=0")
    endpoint = f"{SERVER}/api/repos/team/private/tables"
    location = tables.load_table("qualification.events").location()
    repo = uuid.UUID(urlsplit(location).netloc.split("--")[0])
    session = requests.Session()
    session.get(f"{SERVER}/auth/login?return_to=%2Fteam%2Fprivate").raise_for_status()
    headers = {
        "origin": SERVER, "x-crab-repository-id": str(repo),
        "x-csrf-token": session.get(f"{SERVER}/api/session").json()["csrf"],
    }
    commit = session.get(endpoint, params={"rev": "dev"}).json()["commit"]

    samples = []

    def query(sql, *, metrics=None, scans=None, request_id=None, **sources):
        request_id = request_id or new_request_id()
        inputs = [dict(alias=alias, namespace=["qualification"], table=name, snapshot=snapshot)
                  for alias, (name, snapshot) in sources.items()]
        start = time.monotonic()
        response = session.post(f"{endpoint}/query", headers=headers, timeout=60, json={
            "rev": "dev", "request_id": str(request_id), "inputs": inputs, "sql": sql,
        })
        received = time.monotonic()
        response.raise_for_status()
        assert response.headers["x-crab-commit"] == commit
        bound = json.loads(response.headers["x-crab-table-inputs"])
        assert [item["alias"] for item in bound] == list(sources)
        if metrics is not None:
            metrics.update(bound[0]["scan"])
        if scans is not None:
            scans.extend(item["scan"] for item in bound)
        for item in bound:
            snapshot = sources[item["alias"]][1]
            if snapshot is not None:
                assert item["snapshot"] == snapshot
        rows = pa.ipc.open_stream(response.content).read_all().to_pylist()
        samples.append(timed_query(response, start, received))
        return rows

    for snapshot, expected_files in ((str(previous), 1), (None, 2)):
        version = f" VERSION AS OF {snapshot}" if snapshot else ""
        reference = spark.sql(f"SELECT id FROM {partitioned}{version} WHERE dept=17 ORDER BY id")
        metrics = {}
        actual = query("SELECT id FROM t WHERE dept=17 ORDER BY id", metrics=metrics,
                       t=("v3_partitions", snapshot))
        assert actual == [row.asDict() for row in reference.collect()]
        assert metrics["files"] == 33 + expected_files and metrics["groups"] == expected_files, metrics
        assert metrics["reads"] == expected_files, metrics
        print("Native partition scan", metrics, flush=True)

    def compare(sql):
        metrics = {}
        reference = spark.sql(sql.replace("FROM t", f"FROM {wide}")).collect()
        actual = query(sql, metrics=metrics, t=("v3_ranges", None))
        assert actual == [row.asDict() for row in reference], sql
        return metrics

    count = compare("SELECT count(*) AS n FROM t")
    ids = compare("SELECT count(*) AS n, sum(id) AS total FROM t")
    assert count["read_bytes"] < ids["read_bytes"] < 2 << 20, (count, ids)
    assert 0 < ids["peak_group_bytes"] < ids["read_bytes"] // 4, ids
    assert ids["prefetched_groups"] > 0 and ids["peak_window_bytes"] <= 2 << 20, ids
    # One ordered physical file, with id=2 deleted in its first group.
    # LIMIT should stop the stream before reading the remaining labels.
    limited = compare("SELECT id, label FROM t LIMIT 3")
    assert limited["selected_groups"] == 1 < limited["groups"], limited
    assert limited["reads"] <= 6 and limited["read_bytes"] < 2 << 20, limited
    assert limited["prefetched_groups"] == 0, limited
    print("Native demand scan", limited, flush=True)
    stripe = compare("SELECT id, label FROM t WHERE id >= 40000 AND id < 40500 ORDER BY id")
    assert 0 < stripe["selected_groups"] < stripe["groups"] and stripe["read_bytes"] < 8 << 20, stripe
    assert stripe["selected_rows"] < 40960
    # A disjunction of unlike terms stays residual. Check the same selection through a full ID scan.
    full = compare("SELECT id FROM t WHERE (id >= 40000 AND id < 40500) OR id = 40123 ORDER BY id")
    assert full["selected_groups"] == full["groups"] == stripe["groups"], full
    print("Native range scan", sizes[0][0], stripe, "count", count, "IDs", ids, flush=True)
    for predicate, selected, snapshot in (
        ("dept IN (1, 3) AND active = true AND tag IS NOT NULL", 3, before_delete),
        ("dept IS NULL AND tag = 'keep'", 1, before_delete),
        ("dept BETWEEN 5 AND 7", 1, before_delete),
        ("dept=3 AND active=true", 2, None),
        ("dept=1", 5, None),
    ):
        version = f" VERSION AS OF {snapshot}" if snapshot else ""
        sql = f"SELECT id FROM t WHERE {predicate} ORDER BY id"
        reference = spark.sql(sql.replace("FROM t", f"FROM {manifests}{version}")).collect()
        metrics = {}
        actual = query(sql, metrics=metrics, t=("v3_manifests", snapshot))
        assert actual == [row.asDict() for row in reference], predicate
        # Missing bounds on the all-null partition are inconclusive until
        # its file entries are loaded. The other summaries are conclusive.
        assert metrics["manifests"] == (4 if snapshot else 5) and metrics["selected_manifests"] == selected, metrics
        assert metrics["selected_files"] == len(reference), metrics
        if snapshot:
            assert metrics["reads"] == len(reference) and 0 < metrics["manifest_bytes"] < 32 << 10, metrics
        elif predicate == "dept=1":
            assert metrics["reads"] > 1, metrics
        else:
            assert metrics["reads"] == 1, metrics
        print("Native manifest scan", predicate, metrics, flush=True)

    def benchmark(case, sql, reference, **sources):
        # Repeat one pinned request to measure re-execution at the same commit.
        request_id = new_request_id()
        times = {"crab": [], "spark": []}
        for run in range(4):
            scans = []
            results = {}
            for engine in (("crab", "spark") if run % 2 else ("spark", "crab")):
                start = time.perf_counter_ns()
                if engine == "crab":
                    results[engine] = query(sql, scans=scans, request_id=request_id, **sources)
                else:
                    results[engine] = [row.asDict() for row in spark.sql(reference).collect()]
                if run:
                    times[engine].append((time.perf_counter_ns() - start) / 1e6)
            assert results["crab"] == results["spark"], (case, results)
        medians = {k: round(statistics.median(v), 2) for k, v in times.items()}
        print("Native benchmark", case, "median ms", medians, scans, flush=True)
        return scans

    aggregate = "SELECT count(*) AS n, sum(id) AS total FROM t"
    metrics = {}
    actual = query(aggregate, metrics=metrics, t=("v3_streamed", None))
    reference = spark.sql(aggregate.replace("FROM t", f"FROM {streamed}")).collect()
    assert actual == [row.asDict() for row in reference]
    assert metrics["selected_rows"] == 4500000 and metrics["read_bytes"] > 32 << 20, metrics
    assert metrics["peak_window_bytes"] <= max(2 << 20, metrics["peak_group_bytes"]), metrics
    print("Native streaming aggregate matched Spark", metrics, flush=True)
    scan, = benchmark("aggregate", aggregate, aggregate.replace("FROM t", f"FROM {batches}"),
                      t=("v3_batches", None))
    assert scan["selected_rows"] == 250000, scan
    assert scan["reads"] <= 3 and scan["read_bytes"] < 2 << 20, scan
    join = ("SELECT count(*) AS n, sum(b.id) AS total FROM a JOIN b ON a.id=b.id "
            "WHERE a.id BETWEEN 40000 AND 40499")
    reference = join.replace("FROM a JOIN b", f"FROM {wide} a JOIN {wide} b")
    scans = benchmark("join", join, reference, a=("v3_ranges", None), b=("v3_ranges", None))
    for scan in scans:
        assert scan["selected_groups"] == stripe["selected_groups"] < scan["groups"], scan
        assert scan["reads"] <= 5 and scan["read_bytes"] < ids["read_bytes"], scan
        assert scan["selected_manifests"] == scan["manifests"] == 2, scan

    dynamic = "SELECT count(*) AS n, sum(b.id) AS total FROM a JOIN b ON a.id=b.id"
    dynamic_ref = dynamic.replace("FROM a JOIN b", f"FROM {keys} a JOIN {wide} b")
    scans = []
    actual = query(dynamic, scans=scans, a=("v3_keys", None), b=("v3_ranges", None))
    assert actual == [row.asDict() for row in spark.sql(dynamic_ref).collect()]
    probe = scans[1]
    assert probe["runtime_filter"] and probe["selected_groups"] == stripe["selected_groups"], scans
    assert probe["reads"] <= stripe["reads"] and probe["read_bytes"] < ids["read_bytes"], scans
    print("Native runtime join", scans, flush=True)

    # A shared input needs independent cursors even when the optimizer
    # drives the right side first. Only distinct bindings infer ranges.
    shared = join.replace("FROM a JOIN b", "FROM t a JOIN t b")
    metrics = {}
    actual = query(shared, metrics=metrics, t=("v3_ranges", None))
    assert actual == [row.asDict() for row in spark.sql(reference).collect()]
    assert metrics["selected_groups"] == 2 * ids["selected_groups"], metrics
    assert metrics["reads"] <= 2 * ids["reads"], metrics
    print("Native shared scan", metrics, flush=True)

    reads = 0
    for name in ("v3_changes", "upgraded_deletes", "equality", "upgraded_equality"):
        table = tables.load_table(f"qualification.{name}")
        for snapshot in [None, *(str(s.snapshot_id) for s in table.snapshots())]:
            version = f" VERSION AS OF {snapshot}" if snapshot else ""
            result = spark.sql(f"SELECT id FROM crab.qualification.{name}{version}").collect()
            ids = sorted(row.id for row in result)
            for predicate, expected in (
                ("", ids),
                (" WHERE id > 1", [n for n in ids if n > 1]),
                (" WHERE id = 1", [n for n in ids if n == 1]),
            ):
                rows = query("SELECT id FROM t" + predicate, t=(name, snapshot))
                assert sorted(row["id"] for row in rows) == expected, (name, snapshot, predicate)
                count = query("SELECT count(*) AS n FROM t" + predicate, t=(name, snapshot))
                assert count == [{"n": len(expected)}], (name, snapshot, predicate)
            reads += 1
    joined = query("SELECT count(*) AS n, sum(a.id) AS total FROM a JOIN b ON a.id=b.id",
                   a=("v3_changes", None), b=("upgraded_deletes", None))
    assert joined == [{"n": 2, "total": 3}]
    session.close()
    report_tail("Native SQL mixed reads", samples)
    print(f"Native SQL matched Spark rows and counts across {reads} reads and passed the join", flush=True)


def spark_partitioned_rewrite(spark, jobs):
    from decimal import Decimal

    table = "crab.qualification.v3_sales"
    spark.sql(f"""CREATE TABLE {table} (
        id BIGINT, dept INT, amount DECIMAL(14,2),
        profile STRUCT<name: STRING,tags: ARRAY<STRING>>, props MAP<STRING,INT>)
        USING iceberg PARTITIONED BY (dept)
        TBLPROPERTIES ('format-version'='3','write.delete.mode'='merge-on-read',
                       'read.data-planning-mode'='distributed','read.delete-planning-mode'='distributed')""")
    for start in (0, 8):
        spark.sql(f"""INSERT INTO {table}
            SELECT id, CAST(id % 2 AS INT), CAST(id + 0.25 AS DECIMAL(14,2)),
            CASE WHEN id = 1 THEN NULL ELSE named_struct(
                'name', concat('user', id),
                'tags', CASE WHEN id = 5 THEN array()
                             WHEN id = 7 THEN NULL
                             ELSE array('sale', NULL, concat('item', id)) END) END,
            map('weight', 2, 'department', CAST(id % 2 AS INT))
            FROM range({start}, {start+8})""")
    spark.sql(f"DELETE FROM {table} WHERE id = 3")
    assert spark.sql(f"SELECT count(*) FROM {table}.files WHERE content = 1").first()[0] > 0
    before = catalog("dev").load_table("qualification.v3_sales").current_snapshot().snapshot_id
    columns = "id, dept, amount, profile, props, _row_id, _last_updated_sequence_number"

    def contents(revision):
        return spark.sql(f"SELECT {columns} FROM {table} {revision} ORDER BY id").collect()

    original = contents("")
    assert [row.id for row in original] == [i for i in range(16) if i != 3]
    profiles = {row.id: row.profile for row in original}
    assert profiles[1] is None and profiles[5].tags == [] and profiles[7].tags is None
    assert profiles[2].tags == ["sale", None, "item2"]
    result = jobs.compact(spark, "qualification.v3_sales", 64, ["id"], rewrite_all=True)
    assert result.rewritten_data_files_count >= 4 and result.added_data_files_count >= 2
    assert contents("") == original == contents(f"VERSION AS OF {before}")
    assert spark.sql(f"SELECT count(*) FROM {table}.files WHERE content = 1").first()[0] == 0
    query = spark.sql(f"""SELECT s.dept, sum(s.amount * s.props['weight']) AS subtotal
        FROM {table} s JOIN crab.qualification.events e ON e.id = s.id
        WHERE s.dept = 0 AND s.profile.tags[0] = 'sale' GROUP BY s.dept""")
    assert query.collect() == [(0, Decimal("5.00"))]
    print("Spark v3 partitioned sorted rewrite, lineage, nested decimal join and aggregate passed", flush=True)


def spark_schema_rewrite(spark, jobs):
    from decimal import Decimal

    identifier = "qualification.v3_evolution"
    table = f"crab.{identifier}"
    spark.sql(f"""CREATE TABLE {table} (id INT, score FLOAT, amount DECIMAL(9,2), old_name STRING)
        USING iceberg TBLPROPERTIES ('format-version'='3', 'write.format.default'='avro')""")
    for values in ["(1, 1.25, -12.34, 'first')", "(2, NULL, 0.00, NULL)"]:
        spark.sql(f"INSERT INTO {table} VALUES {values}")

    def formats():
        return {r.file_format for r in spark.sql(f"SELECT file_format FROM {table}.files").collect()}

    assert formats() == {"AVRO"}
    before = catalog("dev").load_table(identifier).current_snapshot().snapshot_id
    spark.sql(f"ALTER TABLE {table} RENAME COLUMN old_name TO label")
    spark.sql(f"ALTER TABLE {table} ALTER COLUMN id TYPE BIGINT")
    spark.sql(f"ALTER TABLE {table} ALTER COLUMN score TYPE DOUBLE")
    spark.sql(f"ALTER TABLE {table} ALTER COLUMN amount TYPE DECIMAL(14,2)")
    loaded = catalog("dev").load_table(identifier)
    schema = loaded.schema().model_dump(mode="json", by_alias=True)
    schema["schema-id"] += 1
    schema["fields"].insert(1, {
        "id": loaded.metadata.last_column_id + 1, "name": "origin", "type": "string",
        "required": False, "initial-default": "historic", "write-default": "new",
    })
    updated = catalog_http("namespaces/qualification/tables/v3_evolution", {"updates": [
        {"action": "add-schema", "schema": schema},
        {"action": "set-current-schema", "schema-id": -1},
        {"action": "set-properties", "updates": {"write.format.default": "parquet"}},
    ]})
    assert updated.ok, updated.text
    spark.catalog.refreshTable(table)
    query = f"SELECT id, origin, score, amount, label, _row_id, _last_updated_sequence_number FROM {table} ORDER BY id"
    original = spark.sql(query).collect()
    assert [tuple(row[:5]) for row in original] == [
        (1, "historic", 1.25, Decimal("-12.34"), "first"),
        (2, "historic", None, Decimal("0.00"), None),
    ]
    assert all(row[5] is not None and row[6] is not None for row in original)
    # Changing the initial default would silently reinterpret both old
    # files. A new write default must leave their projection untouched.
    route = "namespaces/qualification/tables/v3_evolution"
    schema["schema-id"] += 1
    origin = schema["fields"][1]
    changes = {"updates": [
        {"action": "add-schema", "schema": schema},
        {"action": "set-current-schema", "schema-id": -1},
    ]}
    origin["initial-default"] = "retroactive"
    refused = catalog_http(route, changes)
    assert refused.status_code == 400, refused.status_code
    assert "initial-default" in refused.json()["error"]["message"]
    assert catalog_http(route).json()["metadata-location"] == updated.json()["metadata-location"]
    origin["initial-default"] = "historic"
    origin["write-default"] = "future"
    changed = catalog_http(route, changes)
    assert changed.ok, changed.text
    java = spark._jvm.org.apache.iceberg.TableMetadataParser.fromJson(json.dumps(changed.json()["metadata"]))
    assert str(java.schema().findField("origin").writeDefault()) == "future"
    spark.catalog.refreshTable(table)
    assert spark.sql(query).collect() == original
    result = jobs.compact(spark, identifier, 64, ["id"], rewrite_all=True)
    assert result.rewritten_data_files_count == 2 and formats() == {"PARQUET"}
    assert spark.sql(query).collect() == original
    assert [row.id for row in spark.sql(f"SELECT id FROM {table} VERSION AS OF {before} ORDER BY id").collect()] == [1, 2]
    print("Spark Avro to Parquet rewrite with promotions, rename, defaults, nulls and lineage passed", flush=True)


def spark_scan_planning(spark):
    table = "crab.qualification.v3_partitions"
    # Exceed the small-table HEAD budget and republish the same manifest.
    spark.sql(f"""CREATE TABLE {table} USING iceberg PARTITIONED BY (dept)
        TBLPROPERTIES ('format-version'='3', 'read.data-planning-mode'='distributed')
        AS SELECT id, CAST(id AS INT) AS dept FROM range(34)""")
    spark.sql(f"ALTER TABLE {table} SET TBLPROPERTIES ('qualification'='validated')")
    iceberg = spark._jvm.org.apache.iceberg
    source = iceberg.spark.Spark3Util.loadIcebergTable(spark._jsparkSession, table)
    snapshot = source.currentSnapshot().snapshotId()
    scan = source.newScan().useSnapshot(snapshot)

    def planned_files(plan):
        tasks = plan.planFiles()
        try:
            iterator = tasks.iterator()
            files = set()
            while iterator.hasNext():
                files.add(iterator.next().file().location())
            return files
        finally:
            tasks.close()

    selected = planned_files(scan.filter(iceberg.expressions.Expressions.equal("dept", 17)))
    full = planned_files(scan)
    assert len(full) == 34 and len(selected) == 1 and selected < full
    rows = spark.sql(f"SELECT id, _file FROM {table} VERSION AS OF {snapshot} WHERE dept = 17")
    assert [tuple(row) for row in rows.collect()] == [(17, next(iter(selected)))]
    print("Spark pinned partition scan selected one of 34 files", flush=True)


def spark_spatial_avro(spark):
    # The pinned Spark SQL planner and Java generic writer do not support
    # spatial types. Use the spec's WKB encoding and Iceberg Java's file API.
    fields = (("shape", "geometry"), ("point", "geography"))
    created = catalog_http("namespaces/qualification/tables", {
        "name": "v3_spatial", "properties": {"format-version": "3"},
        "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": i, "name": name, "type": kind, "required": False}
            for i, (name, kind) in enumerate(fields, 1)
        ]},
    })
    created.raise_for_status()
    iceberg = spark._jvm.org.apache.iceberg
    catalog = spark._jsparkSession.sessionState().catalogManager().catalog("crab").icebergCatalog()
    table = catalog.loadTable(iceberg.catalog.TableIdentifier.parse("qualification.v3_spatial"))
    avro = spark._jvm.org.apache.avro
    buffer = spark._jvm.java.nio.ByteBuffer
    points = {"shape": struct.pack("<BIdd", 1, 1, 12.125, 48.5),
              "point": struct.pack("<BIdd", 1, 1, -123.10, 49.25)}
    schema = avro.Schema.Parser().parse(json.dumps({
        "type": "record", "name": "spatial", "fields": [
            {"name": name, "field-id": table.schema().findField(name).fieldId(),
             "type": ["null", "bytes"], "default": None} for name in points
        ],
    }))
    row = avro.generic.GenericData.Record(schema)
    for name, point in points.items():
        row.put(name, buffer.wrap(point))
    output = table.io().newOutputFile(table.locationProvider().newDataLocation("points.avro"))
    writer = avro.file.DataFileWriter(avro.generic.GenericDatumWriter(schema))
    writer.create(schema, output.create())
    try:
        writer.append(row)
    finally:
        writer.close()
    data = (iceberg.DataFiles.builder(table.spec()).withInputFile(output.toInputFile())
            .withFormat("avro").withRecordCount(1).build())
    table.newAppend().appendFile(data).commit()
    table.refresh()
    tasks = table.newScan().planFiles()
    try:
        iterator = tasks.iterator()
        path = iterator.next().file().location()
        assert not iterator.hasNext()
    finally:
        tasks.close()
    stream = table.io().newInputFile(path).newStream()
    reader = avro.file.DataFileStream(stream, avro.generic.GenericDatumReader())
    try:
        row = reader.next()
        for name, point in points.items():
            assert row.get(name).equals(buffer.wrap(point))
        assert not reader.hasNext()
    finally:
        reader.close()
    print("Iceberg Java scan and Avro geometry and geography WKB round trip passed", flush=True)


def spark_v3_changes(spark):
    table = "crab.qualification.v3_changes"
    spark.sql(f"CREATE TABLE {table} USING iceberg TBLPROPERTIES "
              "('format-version'='3','write.delete.mode'='merge-on-read','write.merge.mode'='merge-on-read') "
              "AS SELECT /*+ COALESCE(1) */ id, 'original' AS label FROM range(8)")

    def lineage():
        rows = spark.sql(f"SELECT id, _row_id, _last_updated_sequence_number FROM {table}").collect()
        assert all(row[1] is not None and row[2] is not None for row in rows)
        assert len({row[1] for row in rows}) == len(rows)
        return {row[0]: (row[1], row[2]) for row in rows}

    initial = lineage()
    assert set(initial) == set(range(8))
    spark.sql(f"DELETE FROM {table} WHERE id = 1")
    before = catalog("dev").load_table("qualification.v3_changes").current_snapshot().snapshot_id
    spark.sql(f"DELETE FROM {table} WHERE id = 2")
    vectors = spark.sql(f"SELECT file_format, record_count FROM {table}.files WHERE content = 1").collect()
    assert [tuple(row) for row in vectors] == [("PUFFIN", 2)]
    assert spark.sql(f"SELECT id FROM {table} VERSION AS OF {before} WHERE id IN (1, 2)").collect() == [(2,)]
    spark.sql(f"MERGE INTO {table} t USING (SELECT 3L AS id, 'updated' AS label UNION ALL "
              "SELECT 8L, 'new') s ON t.id=s.id WHEN MATCHED THEN UPDATE SET * "
              "WHEN NOT MATCHED THEN INSERT *")
    after = lineage()
    assert set(after) == {0, 3, 4, 5, 6, 7, 8}
    assert all(after[key] == initial[key] for key in (0, 4, 5, 6, 7))
    assert after[3][0] == initial[3][0] and after[3][1] > initial[3][1]
    assert after[8][0] not in {row_id for row_id, _ in initial.values()}
    print("Spark v3 replacement vectors, historical deletes and MERGE lineage passed", flush=True)

    # Keep the same physical file across the upgrade. Its first vector must
    # incorporate the position already deleted by the v2 writer.
    table = "crab.qualification.upgraded_deletes"
    spark.sql(f"CREATE TABLE {table} USING iceberg TBLPROPERTIES "
              "('format-version'='2','write.delete.mode'='merge-on-read') "
              "AS SELECT /*+ COALESCE(1) */ id FROM range(4)")
    spark.sql(f"DELETE FROM {table} WHERE id = 1")
    before = catalog("dev").load_table("qualification.upgraded_deletes").current_snapshot().snapshot_id
    assert spark.sql(f"SELECT file_format FROM {table}.files WHERE content = 1").collect() == [("PARQUET",)]
    spark.sql(f"ALTER TABLE {table} SET TBLPROPERTIES ('format-version'='3')")
    spark.sql(f"DELETE FROM {table} WHERE id = 2")
    vectors = spark.sql(f"SELECT file_format, record_count FROM {table}.files WHERE content = 1").collect()
    assert [tuple(row) for row in vectors] == [("PUFFIN", 2)]
    assert spark.sql(f"SELECT id FROM {table} ORDER BY id").collect() == [(0,), (3,)]
    assert spark.sql(f"SELECT id FROM {table} VERSION AS OF {before} ORDER BY id").collect() == [
        (0,), (2,), (3,),
    ]
    print("Spark upgraded a v2 position delete into a v3 vector and retained the v2 rows", flush=True)


def spark_v3(spark):
    spark_v3_changes(spark)
    spark.sql("CREATE NAMESPACE source.qualification")
    spark.sql("CREATE TABLE source.qualification.events USING iceberg "
              "TBLPROPERTIES ('format-version'='2') AS SELECT id FROM range(4)")
    table = "crab.qualification.v3_events"
    spark.sql(f"CREATE TABLE {table} USING iceberg TBLPROPERTIES "
              "('format-version'='2','write.delete.mode'='merge-on-read') "
              "AS SELECT * FROM source.qualification.events")
    original = spark.sql(f"SELECT snapshot_id FROM {table}.snapshots").first()[0]
    spark.sql(f"ALTER TABLE {table} SET TBLPROPERTIES ('format-version'='3')")
    spark.sql(f"INSERT INTO {table} VALUES (4), (5)")
    lineage = spark.sql(
        f"SELECT id, _row_id, _last_updated_sequence_number FROM {table} ORDER BY id"
    ).collect()
    assert len(lineage) == 6 and len({row[1] for row in lineage}) == 6
    assert all(row[1] is not None and row[2] is not None for row in lineage)
    spark.sql(f"DELETE FROM {table} WHERE id = 1")
    vectors = spark.sql(
        f"SELECT file_format, referenced_data_file, content_offset, content_size_in_bytes "
        f"FROM {table}.files WHERE content = 1"
    ).collect()
    assert len(vectors) == 1 and vectors[0].file_format == "PUFFIN"
    assert vectors[0].referenced_data_file.endswith(".parquet")
    assert vectors[0].content_offset >= 4 and vectors[0].content_size_in_bytes > 0
    assert spark.sql(f"SELECT count(*) FROM {table} VERSION AS OF {original}").first()[0] == 4
    loaded = catalog("dev").load_table("qualification.v3_events")
    assert loaded.metadata.format_version == 3 and loaded.metadata.next_row_id >= 6
    assert loaded.current_snapshot().first_row_id is not None

    # Spark's SQL ALTER TABLE rejects DEFAULT. Apply the valid Iceberg REST
    # schema update and exercise actual Spark reads of rows written earlier.
    schema = loaded.schema().model_dump(mode="json", by_alias=True)
    schema["schema-id"] += 1
    schema["fields"].append({
        "id": loaded.metadata.last_column_id + 1, "name": "event", "type": "string",
        "required": False, "initial-default": "previous", "write-default": "new",
    })
    updated = catalog_http("namespaces/qualification/tables/v3_events", {"updates": [
        {"action": "add-schema", "schema": schema},
        {"action": "set-current-schema", "schema-id": -1},
    ]})
    assert updated.ok, updated.text
    spark.catalog.refreshTable(table)
    assert [tuple(row) for row in spark.sql(f"SELECT id, event FROM {table} ORDER BY id").collect()] == [
        (id, "previous") for id in (0, 2, 3, 4, 5)
    ]
    assert updated.json()["metadata"]["schemas"][-1]["fields"][-1]["write-default"] == "new"
    route = "namespaces/qualification/tables/v3_events"
    wrapped = catalog_http(route, {"updates": [{
        "action": "add-encryption-key",
        "encryption-key": {"key-id": "qualification-key", "encrypted-key-metadata": "Zml4dHVyZQ=="},
    }]})
    assert wrapped.ok, wrapped.text
    metadata = spark._jvm.org.apache.iceberg.TableMetadataParser.fromJson(
        json.dumps(wrapped.json()["metadata"])
    )
    assert metadata.encryptionKeys().get(0).keyId() == "qualification-key"
    spark.catalog.refreshTable(table)
    assert spark.sql(f"SELECT count(*) FROM {table}").first()[0] == 5
    removed = catalog_http(route, {"updates": [{
        "action": "remove-encryption-key", "key-id": "qualification-key",
    }]})
    assert removed.ok and not removed.json()["metadata"].get("encryption-keys"), removed.text
    types = ("timestamp_ns", "timestamptz_ns", "unknown", "geometry", "geography")
    created = catalog_http("namespaces/qualification/tables", {
        "name": "v3_types", "properties": {"format-version": "3"},
        "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": index, "name": f"field_{index}", "type": data_type, "required": False}
            for index, data_type in enumerate(types, 1)
        ]},
    })
    assert created.ok, created.text
    java_schema = spark._jvm.org.apache.iceberg.TableMetadataParser.fromJson(
        json.dumps(created.json()["metadata"])
    ).schema()
    assert tuple(java_schema.findType(f"field_{index}").toString()
                 for index in range(1, len(types) + 1)) == types
    assert tuple(str(field.field_type) for field in
                 catalog("dev").load_table("qualification.v3_types").schema().columns) == types
    variant = "crab.qualification.v3_variant"
    spark.sql(f"CREATE TABLE {variant} (id BIGINT, payload VARIANT) USING iceberg "
              "TBLPROPERTIES ('format-version'='3')")
    spark.sql(f"""INSERT INTO {variant} SELECT 1L, parse_json('{{"score":4}}')""")
    assert spark.sql(f"SELECT variant_get(payload, '$.score', 'INT') FROM {variant}").first()[0] == 4
    view = "crab.qualification.current_events"
    spark.sql(f"CREATE VIEW {view} AS SELECT id FROM {table} WHERE id >= 3")
    assert [tuple(row) for row in spark.sql(f"SELECT * FROM {view} ORDER BY id").collect()] == [
        (3,), (4,), (5,),
    ]
    spark.sql(f"CREATE OR REPLACE VIEW {view} AS SELECT id FROM {table} WHERE id = 5")
    assert [tuple(row) for row in spark.sql(f"SELECT * FROM {view}").collect()] == [(5,)]
    print("Spark external Iceberg import, v3 upgrade, row lineage, deletion vectors, defaults, variant, "
          "encryption metadata and views passed",
          flush=True)


def spark_equality_upgrade(spark, jobs):
    tables = catalog("dev")
    name = "upgraded_equality"
    equality_fixture(tables, name)
    identifier = f"qualification.{name}"
    table = f"crab.{identifier}"
    before = tables.load_table(identifier).current_snapshot().snapshot_id
    spark.sql(f"ALTER TABLE {table} SET TBLPROPERTIES "
              "('format-version'='3', 'write.delete.mode'='merge-on-read')")
    # The v2 predicate deletes the old 1. A newer file with the same key
    # must survive, even when a vector deletes a different row in the old file.
    spark.sql(f"INSERT INTO {table} VALUES (1)")
    spark.sql(f"DELETE FROM {table} WHERE id = 2")
    assert {row.content for row in spark.sql(f"SELECT content FROM {table}.files").collect()} == {0, 1, 2}
    query = f"SELECT id, _row_id, _last_updated_sequence_number FROM {table} ORDER BY id"
    original = spark.sql(query).collect()
    assert [row.id for row in original] == [0, 1, 3]
    assert len({row[1] for row in original}) == 3
    rewritten = jobs.compact(spark, identifier, 64, ["id"], rewrite_all=True)
    assert rewritten.rewritten_data_files_count == 2
    assert spark.sql(query).collect() == original
    assert spark.sql(f"SELECT id FROM {table} VERSION AS OF {before} ORDER BY id").collect() == [
        (0,), (2,), (3,),
    ]
    print("Spark equality upgrade, newer matching insert, vector, sorted rewrite and time travel passed", flush=True)


def equality_fixture(tables, name="equality", *, existing=None, keys=(1,)):
    import pyarrow.parquet as pq
    from pyiceberg.manifest import (
        DataFile, DataFileContent, FileFormat, ManifestContent, ManifestEntry, ManifestEntryStatus,
        ManifestWriterV2, write_manifest_list,
    )
    from pyiceberg.schema import Schema
    from pyiceberg.typedef import Record
    from pyiceberg.types import IntegerType, StructType

    class EqualityWriter(ManifestWriterV2):
        def content(self):
            return ManifestContent.DELETES

        @property
        def _meta(self):
            return {**super()._meta, "content": "deletes"}

        def _with_partition(self, format_version):
            schema = super()._with_partition(format_version)
            data = schema.find_field("data_file")
            equality = schema.find_field("data_file.equality_ids")
            # PyIceberg 0.12 declares this list as long. Iceberg v2 specifies int.
            integer_list = equality.field_type.model_copy(update={"element_type": IntegerType()})
            fields = [field if field != equality else field.model_copy(update={"field_type": integer_list})
                      for field in data.field_type.fields]
            data_file = data.model_copy(update={"field_type": StructType(*fields)})
            return Schema(*(data_file if field == data else field for field in schema.fields))

    table = existing
    if table is None:
        table = tables.create_table(f"qualification.{name}", schema=SCHEMA)
        table.append(rows(0, 1, 2, 3))
    previous = table.current_snapshot()
    sequence = previous.sequence_number + 1
    snapshot = previous.snapshot_id ^ 1
    location = table.location()
    field_id = table.schema().find_field("id").field_id
    schema = pa.schema([pa.field("id", pa.int64(), metadata={b"PARQUET:field_id": str(field_id).encode()})])
    output = pa.BufferOutputStream()
    pq.write_table(pa.table({"id": keys}, schema=schema), output)
    delete = output.getvalue().to_pybytes()
    delete_path = f"{location}/data/equality.parquet"
    data_file = DataFile.from_args(
        _table_format_version=2, content=DataFileContent.EQUALITY_DELETES, file_path=delete_path,
        file_format=FileFormat.PARQUET, partition=Record(), record_count=len(keys), file_size_in_bytes=len(delete),
        equality_ids=[field_id],
    )
    # Spec zero is unpartitioned, so the predicate also applies to data
    # written after adding an identity partition.
    writer = EqualityWriter(table.specs()[0], table.schema(), table.io.new_output(
        f"{location}/metadata/equality.avro"), snapshot, "null")
    with writer:
        writer.add(ManifestEntry.from_args(
            status=ManifestEntryStatus.ADDED, snapshot_id=snapshot, sequence_number=None, data_file=data_file,
        ))
    listing = f"{location}/metadata/equality-snapshot.avro"
    with write_manifest_list(2, table.io.new_output(listing), snapshot, previous.snapshot_id, sequence, "null") as manifest_list:
        manifest_list.add_manifests([*previous.manifests(table.io), writer.to_manifest_file()])
    route = f"namespaces/qualification/tables/{name}"
    commit = {
        "requirements": [{"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": previous.snapshot_id}],
        "updates": [
            {"action": "add-snapshot", "snapshot": {
                "snapshot-id": snapshot, "parent-snapshot-id": previous.snapshot_id, "sequence-number": sequence,
                "timestamp-ms": time.time_ns() // 1_000_000, "manifest-list": listing,
                "summary": {"operation": "delete"}, "schema-id": table.schema().schema_id,
            }},
            {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": snapshot},
        ],
    }
    missing = catalog_http(route, commit)
    assert missing.status_code == 400, missing.text
    if existing is None:
        assert delete_path in missing.text, missing.text
    else:
        assert "Missing Iceberg table dependency" in missing.text, missing.text
    assert tables.load_table(f"qualification.{name}").current_snapshot().snapshot_id == previous.snapshot_id
    with table.io.new_output(delete_path).create() as file:
        file.write(delete)
    catalog_http(route, commit).raise_for_status()

    statistics_path = f"{location}/metadata/missing.puffin"
    missing = catalog_http(route, {"requirements": [], "updates": [{
        "action": "set-statistics", "statistics": {"snapshot-id": snapshot,
            "statistics-path": statistics_path, "file-size-in-bytes": 64,
            "file-footer-size-in-bytes": 32, "blob-metadata": []},
    }]})
    assert missing.status_code == 400, missing.text
    if existing is None:
        assert statistics_path in missing.text, missing.text
    else:
        assert "Missing Iceberg table dependency" in missing.text, missing.text


def check_page_upgrade(tables, name, schema, data, corrupt_at=None):
    identifier = f"qualification.{name}"
    table = tables.create_table(identifier, schema=schema, properties={"format-version": "2"})
    location = f"{table.location()}/data/values.parquet"
    if corrupt_at is not None:
        data = bytearray(data)
        data[corrupt_at] ^= 1
    with table.io.new_output(location).create() as file:
        file.write(bytes(data))
    table.add_files([location])
    response = catalog_http(f"namespaces/qualification/tables/{name}", {
        "requirements": [{"type": "assert-table-uuid", "uuid": str(table.metadata.table_uuid)}],
        "updates": [{"action": "upgrade-format-version", "format-version": 3}],
    })
    current = tables.load_table(identifier)
    if corrupt_at is not None:
        assert response.status_code == 400 and "CRC" in response.text, response.text
        assert current.metadata_location == table.metadata_location
        tables.drop_table(identifier)
        return
    response.raise_for_status()
    assert current.metadata.format_version == 3
    return current


def page_integrity_gate(tables):
    import pyarrow.parquet as pq

    values = [1, 0x11223344556677, 0x22334455667788]
    output = pa.BufferOutputStream()
    pq.write_table(rows(*values), output, compression="NONE", use_dictionary=False,
                   write_page_checksum=True)
    data = bytearray(output.getvalue())
    # Change a non-extreme value in a plain page. Footer statistics, file
    # length and row counts still match, so only the page CRC detects it.
    offset = data.index(struct.pack("<q", values[1]))
    current = check_page_upgrade(tables, "checksummed", SCHEMA, data)
    assert_ids(current, sorted(values))
    check_page_upgrade(tables, "damaged", SCHEMA, data, offset)

    # Exercise concurrent PyArrow parts and a repeated column beyond two
    # 8 MiB validation windows. Change only the nested copy of the value.
    count = 1_300_000
    ids = pa.array(range(count), type=pa.int64())
    details = pa.ListArray.from_arrays(pa.array(range(count + 1), type=pa.int32()), ids)
    nested = pa.table({"id": ids, "details": details})
    output = pa.BufferOutputStream()
    pq.write_table(nested, output, compression="NONE", use_dictionary=False, data_page_version="2.0",
                   write_page_checksum=True, row_group_size=count, data_page_size=65536)
    data = output.getvalue().to_pybytes()
    target = count - 80_000
    offset = data.rindex(struct.pack("<qq", target, target + 1))
    assert offset > 16 * 1024 * 1024
    current = check_page_upgrade(tables, "nested_pages", nested.schema, data)
    assert current.scan().count() == count
    selected = current.scan(row_filter=f"id == {target}").to_arrow()
    assert selected.to_pylist() == [{"id": target, "details": [target]}]
    tables.drop_table("qualification.nested_pages")
    check_page_upgrade(tables, "damaged_nested", nested.schema, data, offset)
    print("Parquet checksum validation during v2 to v3 upgrade passed", flush=True)


def signed_catalog(method, path, payload=None, request_id=None):
    from botocore.auth import SigV4Auth
    from botocore.awsrequest import AWSRequest
    from botocore.credentials import Credentials

    body = None if payload is None else json.dumps(payload).encode()
    url = f"{SERVER}/api/iceberg/v1/{path}"
    request = AWSRequest(method=method, url=url, data=body,
                         headers={"Content-Type": "application/json", "Host": PUBLIC_HOST})
    if request_id:
        request.headers["Idempotency-Key"] = str(request_id)
    SigV4Auth(Credentials(KEY, SECRET), "execute-api", "us-east-1").add_auth(request)
    return requests.request(method, url, data=body, headers=dict(request.headers), timeout=60, allow_redirects=False)


def catalog_config():
    response = signed_catalog("GET", "config?warehouse=team%2Fprivate%2Fdev")
    response.raise_for_status()
    return response.json()


def catalog_http(path, payload=None):
    prefix = catalog_config()["overrides"]["prefix"]
    return signed_catalog("GET" if payload is None else "POST", f"{prefix}/{path}", payload)


def catalog_contract():
    """Exercise each advertised operation against the pinned Apache path and status."""
    import duckdb
    import yaml

    spec = Path(os.environ["CRAB_ICEBERG_OPENAPI"]).read_bytes()
    # Match the Apache Iceberg Java release used by Spark in Architecture Gates.
    if hashlib.sha256(spec).hexdigest() != "80d2ec83a70eeff6e7194853f8791c17cceb14610fae6a0e6afdd2921806ee4a":
        raise ValueError("Expected Apache Iceberg 1.11.0 rest-catalog-open-api.yaml")
    paths = yaml.safe_load(spec)["paths"]
    config = catalog_config()
    assert config["idempotency-key-lifetime"] == "PT30M"
    advertised = set(config["endpoints"])
    assert len(advertised) == len(config["endpoints"])
    exercised = set()
    namespace = "contract_" + uuid.uuid4().hex
    bindings = dict(prefix=config["overrides"]["prefix"], namespace=namespace,
                    table="events", view="summary")

    def check(method, template, payload=None, *, error=None, query="", request_id=None, **names):
        path = "/v1/{prefix}/" + template
        operation = f"{method} {path}"
        assert operation in advertised, operation
        responses = paths[path][method.lower()]["responses"]
        target = path.removeprefix("/v1/").format(**(bindings | names))
        reply = signed_catalog(method, target + query, payload, request_id)
        status = reply.status_code
        assert status in responses, (operation, status)
        if error:
            code, kind = error
            assert status == code, (operation, status)
            body = reply.json()["error"]
            assert (body["code"], body["type"]) == (code, kind) and body["message"]
            return
        assert 200 <= status < 300, (operation, status)
        exercised.add(operation)
        print(json.dumps({"operation": operation, "status": status}), flush=True)
        return reply.json() if reply.content else None

    ns = "namespaces/{namespace}"
    key = new_request_id()
    body = {"namespace": [namespace]}
    first = check("POST", "namespaces", body, request_id=key)
    check("POST", "namespaces", {"namespace": [namespace + "_c"]})
    check("GET", "namespaces", query="?pageSize=invalid", error=(400, "BadRequestException"))
    page = check("GET", "namespaces", query="?pageToken=&pageSize=1")
    assert page["namespaces"] == [[namespace]]
    check("POST", "namespaces", {"namespace": [namespace + "_b"]})
    # A retry still sees the first result, and the continuation stays on
    # the original Git head even after an intervening namespace insertion.
    assert check("POST", "namespaces", body, request_id=key) == first
    check("POST", "namespaces", {"namespace": [namespace + "_d"]},
          request_id=key, error=(400, "BadRequestException"))
    token = page["next-page-token"]
    last = check("GET", "namespaces", query=f"?pageToken={token}&pageSize=1")
    assert last["namespaces"] == [[namespace + "_c"]] and last["next-page-token"] is None
    assert check("GET", "namespaces")["namespaces"] == [[namespace + s] for s in ("", "_b", "_c")]
    for suffix in ("_b", "_c"):
        check("DELETE", ns, namespace=namespace + suffix)
    check("HEAD", ns)
    check("POST", ns + "/properties", {"updates": {"owner": "analytics"}})
    assert check("GET", ns)["properties"] == {"owner": "analytics"}
    schema = {"type": "struct", "schema-id": 0, "fields": [
        {"id": 1, "name": "id", "type": "long", "required": False},
    ]}
    tables = ns + "/tables"
    table = tables + "/{table}"
    create = {"name": "events", "schema": schema, "properties": {"format-version": "2"}}
    check("POST", tables, {**create, "location": "s3://external/events"}, error=(400, "BadRequestException"))
    provisional = {"type": "struct", "schema-id": 7, "fields": [{**schema["fields"][0], "id": 42}]}
    check("POST", tables, {**create, "schema": {**provisional, "identifier-field-ids": [42]}},
          error=(400, "BadRequestException"))
    staging = {
        **create, "schema": provisional, "stage-create": True,
        "partition-spec": {"spec-id": 9, "fields": [
            {"field-id": 2007, "source-id": 42, "name": "part", "transform": "identity"}]},
        "write-order": {"order-id": 7, "fields": [
            {"source-id": 42, "transform": "identity", "direction": "asc", "null-order": "nulls-first"}]},
    }
    stage_key = new_request_id()
    staged = check("POST", tables, staging, request_id=stage_key)
    assert check("POST", tables, staging, request_id=stage_key)["metadata"] == staged["metadata"]
    assert staged["metadata"]["current-schema-id"] == 0
    assert staged["metadata"]["schemas"][0]["fields"][0]["id"] == 1
    spec = staged["metadata"]["partition-specs"][0]
    order = staged["metadata"]["sort-orders"][0]
    assert (spec["spec-id"], spec["fields"][0]["field-id"], spec["fields"][0]["source-id"]) == (0, 1000, 1)
    assert (order["order-id"], order["fields"][0]["source-id"]) == (1, 1)
    assert "metadata-location" not in staged
    check("GET", table, error=(404, "NoSuchTableException"))
    created = check("POST", tables, create)
    check("POST", tables, create, error=(409, "AlreadyExistsException"))
    check("DELETE", ns, error=(409, "NamespaceNotEmptyException"))
    check("HEAD", table)
    identifier = {"namespace": [namespace], "name": "events"}
    assert check("GET", tables)["identifiers"] == [identifier]
    assert check("GET", table + "/credentials")["storage-credentials"][0]["prefix"] == (
        created["metadata"]["location"] + "/"
    )
    change = {"identifier": identifier, "requirements": [
        {"type": "assert-table-uuid", "uuid": created["metadata"]["table-uuid"]}],
        "updates": [{"action": "set-properties", "updates": {"owner": "first"}}]}
    first = check("POST", table, change)
    other = check("POST", tables, {**create, "name": "other"})
    change["updates"][0]["updates"]["owner"] = "second"
    second = {**change, "identifier": {**identifier, "name": "other"}}
    # The second change still asserts the first table's UUID. Neither pointer may move.
    transaction = {"table-changes": [change, second]}
    check("POST", "transactions/commit", transaction, error=(409, "CommitFailedException"))
    for name, before in [("events", first), ("other", other)]:
        assert check("GET", table, table=name)["metadata-location"] == before["metadata-location"]
    second["requirements"] = [{"type": "assert-table-uuid", "uuid": other["metadata"]["table-uuid"]}]
    transaction_key = new_request_id()
    check("POST", "transactions/commit", transaction, request_id=transaction_key)
    committed = [check("GET", table, table=name) for name in ("events", "other")]
    assert all(t["metadata"]["properties"]["owner"] == "second" for t in committed)
    check("POST", "transactions/commit", transaction, request_id=transaction_key)
    for name, before in zip(("events", "other"), committed):
        assert check("GET", table, table=name)["metadata-location"] == before["metadata-location"]
    check("DELETE", table, table="other")

    client = catalog("dev")
    events = client.load_table((namespace, "events"))
    events.append(rows(1, 2))
    snapshot = events.current_snapshot().snapshot_id
    tag = {"action": "set-snapshot-ref", "ref-name": "before_append", "type": "tag", "snapshot-id": snapshot}
    check("POST", table, {"requirements": [], "updates": [{**tag, "min-snapshots-to-keep": 1}]},
          error=(400, "BadRequestException"))
    check("POST", table, {"requirements": [], "updates": [tag]})
    events.refresh()
    events.append(rows(3))
    current = check("GET", table)
    assert current["metadata"]["refs"]["before_append"]["snapshot-id"] == snapshot
    assert current["metadata"]["refs"]["main"]["snapshot-id"] == events.current_snapshot().snapshot_id
    with duckdb.connect() as db:
        attach_duckdb(db)
        assert db.execute(f"SELECT id FROM crab.{namespace}.events ORDER BY id").fetchall() == [(1,), (2,), (3,)]
    assert current["metadata"]["last-sequence-number"] == 2
    assert current["metadata-location"] == events.metadata_location
    pointer = s3_client(S3).get_object(Bucket="team", Key=f"private/dev/.iceberg/{namespace}/events.json")
    with closing(pointer["Body"]) as stream:
        published = json.load(stream)
    assert published["metadata-location"] == current["metadata-location"]
    assert published["table-uuid"] == created["metadata"]["table-uuid"]
    print(json.dumps({"pointer": published, "refs": current["metadata"]["refs"],
                      "schemas": current["metadata"]["schemas"], "sequence": 2}), flush=True)
    stale = {"requirements": [{"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": snapshot}],
             "updates": change["updates"]}
    check("POST", table, stale, error=(409, "CommitFailedException"))
    assert check("GET", table)["metadata-location"] == current["metadata-location"]
    views = ns + "/views"
    view = views + "/{view}"
    definition = {"version-id": 1, "timestamp-ms": int(time.time() * 1000),
                  "schema-id": -1, "summary": {}, "default-namespace": [namespace],
                  "representations": [{"type": "sql", "sql": "SELECT 1 AS id", "dialect": dialect}
                                      for dialect in ("spark", "trino")]}
    check("POST", views, {"name": "summary", "schema": schema, "view-version": definition})
    check("POST", "views/rename", {
        "source": {"name": "summary", "namespace": [namespace]},
        "destination": {"name": "renamedView", "namespace": [namespace]},
    }, error=(400, "BadRequestException"))
    check("HEAD", view)
    assert check("GET", views)["identifiers"] == [{"namespace": [namespace], "name": "summary"}]
    check("POST", view, {"requirements": [], "updates": [
        {"action": "set-properties", "updates": {"owner": "analytics"}}]})
    loaded = check("GET", view)
    assert loaded["metadata"]["properties"]["owner"] == "analytics"
    assert loaded["metadata"]["versions"][0]["representations"] == definition["representations"]

    for kind, route, registration, original in [
        ("view", view, "register-view", loaded), ("table", table, "register", current),
    ]:
        name = bindings[kind]
        check("POST", kind + "s/rename", {
            "source": {"name": name, "namespace": [namespace]},
            "destination": {"name": "renamed", "namespace": [namespace]}})
        if kind == "table":
            check("DELETE", route, table="renamed", query="?purgeRequested=true",
                  error=(400, "BadRequestException"))
            assert check("GET", route, table="renamed")["metadata-location"] == original["metadata-location"]
        check("DELETE", route, **{kind: "renamed"})
        location = original["metadata-location"]
        check("POST", ns + "/" + registration, {"name": name, "metadata-location": location})
        assert check("GET", route)["metadata-location"] == location
        if kind == "table":
            restored = client.load_table((namespace, name))
            assert_ids(restored, (1, 2, 3))
            assert restored.metadata.refs["before_append"].snapshot_id == snapshot
            assert sorted(restored.scan(snapshot_id=snapshot).to_arrow()["id"].to_pylist()) == [1, 2]
        check("DELETE", route, query="?purgeRequested=false" if kind == "table" else "")
    check("DELETE", ns)
    assert exercised == advertised, sorted(advertised - exercised)
    print(f"Verified {len(exercised)} advertised Iceberg REST operations", flush=True)


def compatibility_kit():
    """Run selected Apache Iceberg 1.11.0 JUnit cases on fresh, disposable branches."""
    classpath = os.path.join(os.environ["CRAB_ICEBERG_RCK"], "*")
    # RCK cleans its own namespaces between tests. Each suite expects an
    # empty catalog on startup, so the two suites use separate Git refs.
    failed = []
    for ref, suite, cases in [
        ("dev", "Catalog", [
            "testCreateNamespace", "testCreateExistingNamespace", "testCreateNamespaceWithProperties",
            "testLoadNamespaceMetadata", "testSetNamespaceProperties", "testUpdateNamespaceProperties",
            "testRemoveNamespaceProperties", "testDropNamespace", "testListNamespaces",
            "testBasicCreateTable", "testBasicCreateTableThatAlreadyExists", "testLoadMissingTable",
            "testRenameTable", "testDropTableWithoutPurge", "testListTables", "testUpdateTableSchema",
        ]),
        ("maintenance", "ViewCatalog", [
            "basicCreateView", "createViewThatAlreadyExists", "listViews", "testSqlForMultipleDialects",
        ]),
    ]:
        env = {k: v for k, v in os.environ.items() if not k.startswith("CATALOG_")}
        env.update(CATALOG_URI=SERVER + "/api/iceberg", CATALOG_WAREHOUSE=WAREHOUSE + ref,
                   CATALOG_IO__IMPL="org.apache.iceberg.aws.s3.S3FileIO",
                   CATALOG_REST_AUTH_TYPE="sigv4", CATALOG_REST_SIGNING__NAME="execute-api",
                   CATALOG_REST_SIGNING__REGION="us-east-1", CATALOG_CLIENT_REGION="us-east-1",
                   CATALOG_S3_ENDPOINT=S3, CATALOG_S3_PATH__STYLE__ACCESS="true")
        command = ["java", "-Xmx256m", "-cp", classpath, "-Drck.local=false",
                   "-Drck.requires-namespace-create=true", "-Drck.supports-serverside-retry=false",
                   "org.junit.platform.console.ConsoleLauncher", "execute", "--disable-ansi-colors",
                   "--fail-if-no-tests", "--details=tree"]
        for case in cases:
            command.extend(["--select-method", f"org.apache.iceberg.rest.RESTCompatibilityKit{suite}Tests#{case}"])
        result = subprocess.run(command, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                timeout=900)
        print(result.stdout, flush=True)
        if result.returncode or not re.search(rf"\[\s*{len(cases)} tests successful\s*\]", result.stdout):
            failed.append(suite)
    if failed:
        raise AssertionError(f"Failed or incomplete Apache suites: {failed}")


def refresh_gate():
    identifier = "qualification.v3_sales"
    table = catalog("dev").load_table(identifier)
    own = urlsplit(table.metadata_location)
    other = urlsplit(catalog("dev").load_table("qualification.v3_events").metadata_location)
    previous = None
    for _ in range(2):
        response = catalog_http("namespaces/qualification/tables/v3_sales/credentials")
        response.raise_for_status()
        assert "no-store" in response.headers["Cache-Control"]
        grant, = response.json()["storage-credentials"]
        assert grant["prefix"] == table.location().rstrip("/") + "/"
        config = grant["config"]
        assert time.time() < int(config["s3.session-token-expires-at-ms"]) / 1000 <= time.time() + 901
        assert previous != config["s3.access-key-id"]
        previous = config["s3.access-key-id"]
        with closing(boto3.client("s3", endpoint_url=S3, region_name="us-east-1",
                          aws_access_key_id=previous, aws_secret_access_key=config["s3.secret-access-key"],
                          aws_session_token=config["s3.session-token"],
                          config=Config(s3={"addressing_style": "path"}))) as client:
            assert client.head_object(Bucket=own.netloc, Key=own.path.lstrip("/"))["ContentLength"] > 0
            try:
                client.head_object(Bucket=other.netloc, Key=other.path.lstrip("/"))
            except ClientError as error:
                assert error.response["ResponseMetadata"]["HTTPStatusCode"] == 403
            else:
                raise AssertionError("A refreshed table credential could read another table")
    print("Table credential renewal and table scope passed", flush=True)


def transaction_gate(tables):
    first = tables.create_table("qualification.first_tx", schema=SCHEMA)
    second = tables.create_table("qualification.second_tx", schema=SCHEMA)

    def change(name, uuid):
        return {
            "identifier": {"namespace": ["qualification"], "name": name},
            "requirements": [{"type": "assert-table-uuid", "uuid": str(uuid)}],
            "updates": [{"action": "set-properties", "updates": {"qualification": "published"}}],
        }

    left = change("first_tx", first.metadata.table_uuid)
    right = change("second_tx", first.metadata.table_uuid)
    route = "transactions/commit"
    assert catalog_http(route, {"table-changes": [left, right]}).status_code == 409
    assert "qualification" not in tables.load_table("qualification.first_tx").properties
    right = change("second_tx", second.metadata.table_uuid)
    catalog_http(route, {"table-changes": [left, right]}).raise_for_status()
    for identifier in ("qualification.first_tx", "qualification.second_tx"):
        assert tables.load_table(identifier).properties["qualification"] == "published"
    print("Two-table transaction publishes all changes or none", flush=True)


def attach_duckdb(db):
    extensions = Path(os.environ["CRAB_ICEBERG_DUCKDB_EXTENSIONS"])
    for name in ("httpfs", "aws", "iceberg"):
        db.execute("LOAD " + "'" + str(extensions / f"{name}.duckdb_extension").replace("'", "''") + "'")
    db.execute(f"""
        CREATE SECRET crab_s3 (TYPE s3, KEY_ID '{KEY}', SECRET '{SECRET}', REGION 'us-east-1',
            ENDPOINT '{urlsplit(S3).netloc}', URL_STYLE 'path', USE_SSL false);
        ATTACH 'team/private/dev' AS crab (TYPE iceberg, ENDPOINT '{SERVER}/api/iceberg',
            AUTHORIZATION_TYPE 'sigv4', SECRET crab_s3, SIGV4_SERVICE 'execute-api',
            SIGV4_REGION 'us-east-1', ACCESS_DELEGATION_MODE 'none');
    """)


def duckdb_gate():
    import duckdb

    with duckdb.connect() as db:
        attach_duckdb(db)
        assert db.execute("SELECT id FROM crab.qualification.events ORDER BY id").fetchall() == [
            (0,), (1,), (2,), (3,),
        ]
        assert db.execute("SELECT id FROM crab.qualification.upgraded_deletes ORDER BY id").fetchall() == [
            (0,), (3,),
        ]
        assert db.execute("SELECT id, label FROM crab.qualification.v3_changes ORDER BY id").fetchall() == [
            (0, "original"), (3, "updated"), (4, "original"), (5, "original"),
            (6, "original"), (7, "original"), (8, "new"),
        ]
        assert db.execute("SELECT id, event FROM crab.qualification.v3_events ORDER BY id").fetchall() == [
            (id, "previous") for id in (0, 2, 3, 4, 5)
        ]
        assert db.execute("""
            SELECT id FROM crab.qualification.v3_sales ORDER BY id
        """).fetchall() == [(i,) for i in range(16) if i != 3]
        db.execute("""
            CREATE TABLE crab.qualification.duckdb_v3_writes WITH ('format-version' = 3) AS
            SELECT TIMESTAMP_NS '2026-05-20 12:00:00.123456789' AS recorded
        """)
        assert db.execute("""
            SELECT epoch_ns(recorded) = epoch_ns(TIMESTAMP_NS '2026-05-20 12:00:00.123456789')
            FROM crab.qualification.duckdb_v3_writes
        """).fetchall() == [(True,)]
        db.execute("ALTER TABLE crab.qualification.duckdb_v3_writes ADD COLUMN marker VARCHAR")
        db.execute("ALTER TABLE crab.qualification.duckdb_v3_writes ALTER COLUMN marker SET DEFAULT 'assigned'")
        db.execute("""
            INSERT INTO crab.qualification.duckdb_v3_writes (recorded)
            VALUES (TIMESTAMP_NS '2026-05-20 12:00:00.987654321')
        """)
        assert db.execute("""
            SELECT marker FROM crab.qualification.duckdb_v3_writes
            WHERE recorded = TIMESTAMP_NS '2026-05-20 12:00:00.987654321'
        """).fetchall() == [("assigned",)]
    print("DuckDB REST v2 and v3 scans, staged create, nanosecond values and defaults passed", flush=True)


def trino_gate(root):
    from trino.dbapi import connect
    import iceberg_jobs

    catalog_dir = root / "trino"
    catalog_dir.mkdir()
    config = catalog_dir / "crab.properties"
    config.write_text(f"""connector.name=iceberg
iceberg.catalog.type=rest
iceberg.rest-catalog.uri={SERVER}/api/iceberg
iceberg.rest-catalog.warehouse=team/private/dev
iceberg.rest-catalog.security=SIGV4
iceberg.rest-catalog.signing-name=execute-api
iceberg.rest-catalog.view-endpoints-enabled=false
iceberg.rest-catalog.vended-credentials-enabled=false
fs.s3.enabled=true
s3.region=us-east-1
s3.endpoint={S3}
s3.path-style-access=true
s3.aws-access-key={KEY}
s3.aws-secret-key={SECRET}
""")
    config.chmod(0o644)
    name = "crab-iceberg-" + root.name
    try:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        with (root / "trino-config.properties").open("w") as config_file:
            config_file.write("coordinator=true\nnode-scheduler.include-coordinator=true\n")
            config_file.write(f"http-server.http.port={port}\ndiscovery.uri=http://127.0.0.1:{port}\n")
            config_file.write("catalog.config-dir=/tmp/crab-catalog\n")
        subprocess.run([
            "docker", "create", "--name", name, "--network", "host", "--memory", "3g",
            os.environ["CRAB_ICEBERG_TRINO_IMAGE"],
        ], check=True, stdout=subprocess.DEVNULL)
        for local, target in ((catalog_dir, "/tmp/crab-catalog"),
                              (root / "trino-config.properties", "/etc/trino/config.properties")):
            subprocess.run(["docker", "cp", str(local), f"{name}:{target}"], check=True)
        subprocess.run(["docker", "start", name], check=True, stdout=subprocess.DEVNULL)
        for _ in range(90):
            try:
                info = requests.get(f"http://127.0.0.1:{port}/v1/info", timeout=2)
                if info.ok and not info.json()["starting"]:
                    break
            except requests.RequestException:
                pass
            time.sleep(1)
        else:
            raise RuntimeError("Trino never became ready")
        cursor = connect(host="127.0.0.1", port=port, user="crab", catalog="crab", schema="qualification").cursor()
        assert iceberg_jobs.check_cursor("SELECT id FROM events WHERE id IS NULL", cursor) == 0
        assert iceberg_jobs.check_cursor("SELECT id FROM events WHERE id = 0", cursor) == 2
        cursor.execute("SELECT id FROM events ORDER BY id")
        assert cursor.fetchall() == [[0], [1], [2], [3]]
        cursor.execute("SELECT id FROM equality ORDER BY id")
        assert cursor.fetchall() == [[0], [2], [3]]
        cursor.execute("SELECT id, event FROM v3_events ORDER BY id")
        assert cursor.fetchall() == [[id, "previous"] for id in (0, 2, 3, 4, 5)]
        cursor.execute("""
            CREATE TABLE v3_nanoseconds WITH (format_version = 3) AS
            SELECT TIMESTAMP '2026-05-20 12:00:00.123456789' AS recorded
        """)
        cursor.execute("""
            SELECT recorded = TIMESTAMP '2026-05-20 12:00:00.123456789' FROM v3_nanoseconds
        """)
        assert cursor.fetchall() == [[True]]
    except Exception:
        subprocess.run(["docker", "logs", "--tail", "80", name], check=False)
        raise
    finally:
        subprocess.run(["docker", "rm", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print("Trino REST v2 and v3 scans, defaults and nanosecond write passed", flush=True)


def append_recovery_gate(tables):
    """Distinguish a lost reply from a rolled-back or unpublished write."""
    from unittest.mock import patch

    from pyiceberg.table import Transaction

    table = tables.create_table("qualification.recovery", schema=SCHEMA, properties={"commit.retry.num-retries": "0"})
    writer = TableAppender(table)
    commit = tables.commit_table

    def lose_response(*args, **kwargs):
        commit(*args, **kwargs)
        raise requests.Timeout("lost acknowledgement")

    with patch.object(tables, "commit_table", side_effect=lose_response) as send:
        snapshot = writer.append(rows(1))
        assert send.call_count == 1
    current = tables.load_table("qualification.recovery")
    assert current.current_snapshot().snapshot_id == snapshot
    assert_ids(current, [1])

    def advance_head(*args, **kwargs):
        commit(*args, **kwargs)
        # Another writer can publish between the lost reply and our refresh.
        # Keep its distinct receipt so an implementation returning head fails.
        with patch.object(tables, "commit_table", commit):
            tables.load_table("qualification.recovery").append(rows(7))
        raise requests.Timeout("lost acknowledgement")

    with patch.object(tables, "commit_table", side_effect=advance_head) as send:
        snapshot = writer.append(rows(6))
        assert send.call_count == 1
    current = tables.load_table("qualification.recovery")
    assert current.current_snapshot().parent_snapshot_id == snapshot
    assert writer.pending_id is None
    assert_ids(current, [1, 6, 7])

    # An independent producer can still advance the parent. A proven
    # rejection must leave the handle usable without replaying the batch.
    current.append(rows(2))
    try:
        writer.append(rows(3))
    except CommitFailedException:
        assert writer.pending_id is None
    else:
        raise AssertionError("stale append passed with retries disabled")
    writer.append(rows(4))

    # Failure to refresh a rejected parent must not bypass zero retries.
    exhausted = TableAppender(current)
    with (patch.object(current, "refresh", side_effect=requests.ConnectionError("owner unavailable")),
          patch.object(tables, "commit_table", wraps=commit) as send):
        try:
            exhausted.append(rows(3), reconnect=lambda: tables.load_table("qualification.recovery"))
        except CommitFailedException:
            assert send.call_count == 1 and exhausted.pending_id is None
        else:
            raise AssertionError("refresh failure bypassed the table's conflict retry limit")

    separate = tables.create_table("qualification.rollback", schema=SCHEMA)
    separate.append(rows(0))
    rollback_base = separate.current_snapshot().snapshot_id

    def roll_back(*args, **kwargs):
        committed = commit(*args, **kwargs)
        with patch.object(tables, "commit_table", commit):
            latest = tables.load_table("qualification.rollback")
            latest.manage_snapshots().rollback_to_snapshot(rollback_base).commit()
            assert latest.snapshot_by_id(committed.metadata.current_snapshot_id) is not None
        raise requests.Timeout("lost reply before rollback")

    reverted = TableAppender(separate)
    with patch.object(tables, "commit_table", side_effect=roll_back):
        try:
            reverted.append(rows(8))
        except requests.Timeout:
            assert reverted.pending_id
        else:
            raise AssertionError("rolled-back append acknowledged")
    assert_ids(tables.load_table("qualification.rollback"), [0])

    with patch.object(tables, "commit_table", side_effect=requests.Timeout) as send:
        try:
            writer.append(rows(5))
        except requests.Timeout:
            pass
        else:
            raise AssertionError("unconfirmed batch acknowledged")
        try:
            writer.append(rows(9))
        except RuntimeError as error:
            assert writer.pending_id and f"crab.append-id={writer.pending_id}" in str(error)
        else:
            raise AssertionError("queued batch passed an unresolved append")
        assert send.call_count == 1
    assert_ids(tables.load_table("qualification.recovery"), [1, 2, 4, 6, 7])

    def reload():
        return tables.load_table("qualification.recovery")

    unresolved = TableAppender(reload())
    with (patch.object(tables, "commit_table", side_effect=requests.Timeout) as send,
          patch("iceberg_append.time.sleep") as pause):
        try:
            unresolved.append(rows(12), reconnect=reload)
        except CommitStateUnknownException:
            assert unresolved.pending_id and send.call_count == 1 and pause.call_count == 7
        else:
            raise AssertionError("missing receipt was confirmed")

    handoff = reload()
    coordinated = TableAppender(handoff, server_coordinated=True)
    forbidden = requests.Response()
    forbidden.status_code = 403
    with patch.object(tables._session, "post", return_value=forbidden) as denied:
        try:
            coordinated.append(rows(13), reconnect=reload)
        except requests.HTTPError:
            assert denied.call_count == 1 and coordinated.pending_id is None
        else:
            raise AssertionError("denied append grant was accepted")

    with patch.object(tables._session, "post", side_effect=requests.ConnectionError), patch("iceberg_append.time.sleep"):
        try:
            coordinated.append(rows(14), reconnect=lambda: separate)
        except ValueError:
            assert coordinated.pending_id is None
        else:
            raise AssertionError("handoff accepted a different table")

    post = tables._session.post
    grants = []

    def lose_turn(url, **kwargs):
        response = post(url, **kwargs)
        if url.endswith("/append-turns"):
            response.raise_for_status()
            grants.append((kwargs["headers"]["X-Crab-Append-Request"], response.json()["turn"]))
            if len(grants) == 1:
                raise requests.ConnectionError("lost successful turn acknowledgement")
        return response

    with patch.object(tables._session, "post", side_effect=lose_turn), patch("iceberg_append.time.sleep"):
        coordinated.append(rows(10), reconnect=reload)
    assert len(grants) == 2 and grants[0] == grants[1], grants
    handoff = reload()
    with (patch.object(tables, "commit_table", side_effect=lose_response) as send,
          patch.object(handoff, "refresh", side_effect=requests.ConnectionError),
          patch("iceberg_append.time.sleep")):
        confirmed = TableAppender(handoff).append(rows(11), reconnect=reload)
        assert send.call_count == 1
    assert reload().current_snapshot().snapshot_id == confirmed
    stage = Transaction.append
    staged = 0

    def interrupt_upload(transaction, *args, **kwargs):
        nonlocal staged
        stage(transaction, *args, **kwargs)
        staged += 1
        if staged == 1:
            raise requests.ConnectionError("lost storage connection before submission")

    with (patch.object(Transaction, "append", interrupt_upload),
          patch.object(tables, "commit_table", wraps=commit) as send,
          patch("iceberg_append.time.sleep")):
        confirmed = coordinated.append(rows(15), reconnect=reload)
        assert staged == 2 and send.call_count == 1 and coordinated.pending_id is None
    assert reload().current_snapshot().snapshot_id == confirmed

    with patch.object(Transaction, "append", side_effect=OSError("storage failure")) as upload:
        try:
            coordinated.append(rows(16), reconnect=reload)
        except OSError:
            assert upload.call_count == 1 and coordinated.pending_id is None
        else:
            raise AssertionError("storage failure hidden without a new catalog session")

    # A gateway can survive owner loss at the same address. Recover with
    # a distinct session, without requiring the endpoint URL to change.
    ref = tables.properties["warehouse"].removeprefix(WAREHOUSE)
    obsolete = catalog(ref).load_table("qualification.recovery")
    moved = TableAppender(obsolete, server_coordinated=True)
    with (patch.object(obsolete, "transaction", side_effect=OSError("storage connection lost")),
          patch.object(tables, "commit_table", wraps=commit) as send):
        confirmed = moved.append(rows(17), reconnect=reload)
        assert send.call_count == 1 and moved.pending_id is None
    assert reload().current_snapshot().snapshot_id == confirmed
    submitted = TableAppender(reload())
    with patch.object(tables, "commit_table", side_effect=OSError("submission interrupted")) as send:
        try:
            submitted.append(rows(18), reconnect=reload)
        except OSError:
            assert submitted.pending_id and send.call_count == 1
        else:
            raise AssertionError("unconfirmed submission was retried")
    assert_ids(reload(), [1, 2, 4, 6, 7, 10, 11, 15, 17])
    print("Verified handoff during grant, upload and commit, lost replies, rollback, stale parent and unresolved write fence", flush=True)
    with tempfile.TemporaryDirectory() as folder:
        durable_append_gate(tables, Path(folder) / "producer.sqlite")


def durable_append_gate(tables, path):
    """Lose the client on either side of the signed request, then reopen its journal."""
    from unittest.mock import patch

    name = "qualification.durable"
    table = tables.create_table(name, schema=SCHEMA)
    send = tables._session.post

    def reopen():
        return TableAppender(tables.load_table(name), journal=path)

    def crash(writer, value, publish):
        captured = []

        def interrupt(url, **kwargs):
            captured.append((url, kwargs["headers"]["Idempotency-Key"], kwargs["data"]))
            if publish:
                send(url, **kwargs).raise_for_status()
            raise SystemExit("producer stopped")

        with patch.object(tables._session, "post", side_effect=interrupt):
            try:
                writer.append(rows(value))
            except SystemExit:
                assert writer.pending_id and len(captured) == 1
            else:
                raise AssertionError("producer did not stop at submission")
        return captured[0]

    proposal = crash(TableAppender(table, journal=path), 1, False)
    restarted = reopen()
    try:
        TableAppender(tables.load_table("qualification.recovery"), journal=path)
    except ValueError:
        assert restarted.pending_id
    else:
        raise AssertionError("journal opened against a different table")
    now = time.time_ns()
    with (patch("iceberg_journal.time.time_ns", return_value=now + 30 * 60 * 10**9),
          patch.object(tables._session, "post", wraps=send) as retry):
        try:
            restarted.recover()
        except RuntimeError as error:
            assert "replay window" in str(error) and retry.call_count == 0 and restarted.pending_id
        else:
            raise AssertionError("expired submission replayed")
    try:
        restarted.append(rows(9))
    except RuntimeError:
        assert restarted.pending_id
    else:
        raise AssertionError("new producer passed an outstanding submission")
    with patch.object(tables._session, "post", wraps=send) as retry:
        receipt = restarted.recover()
        assert retry.call_count == 1
        args, kwargs = retry.call_args
        assert (args[0], kwargs["headers"]["Idempotency-Key"], kwargs["data"]) == proposal
    assert receipt == tables.load_table(name).current_snapshot().snapshot_id
    assert reopen().recover() is None and reopen().last_confirmed == receipt

    crash(restarted, 2, True)
    other = tables.load_table(name)
    second = other.current_snapshot().snapshot_id
    other.append(rows(3))
    with patch.object(tables._session, "post", wraps=send) as retry:
        assert reopen().recover() == second and retry.call_count == 0

    crash(reopen(), 4, False)
    other.append(rows(5))
    try:
        reopen().recover()
    except CommitFailedException:
        assert reopen().pending_id is None
    else:
        raise AssertionError("stale proposal was acknowledged")
    assert_ids(tables.load_table(name), [1, 2, 3, 5])
    # The same live writer must reconnect without refreshing a dead owner,
    # and must keep the same key through repeated transport failures.
    requests_sent = []

    def disconnect(url, **kwargs):
        requests_sent.append((url, kwargs["headers"]["Idempotency-Key"], kwargs["data"]))
        if len(requests_sent) < 3:
            raise requests.ConnectionError("commit transport unavailable")
        return send(url, **kwargs)

    first = tables.load_table(name)
    with (patch.object(first, "refresh", side_effect=AssertionError("used the failed endpoint")),
          patch.object(tables._session, "post", side_effect=disconnect),
          patch("iceberg_append.time.sleep")):
        receipt = TableAppender(first, journal=path).append(rows(6), reconnect=lambda: tables.load_table(name))
    assert len(requests_sent) == 3 and len(set(requests_sent)) == 1
    assert receipt == reopen().last_confirmed
    assert_ids(tables.load_table(name), [1, 2, 3, 5, 6])
    # An intervening writer forces PyIceberg to rebuild its manifest. A
    # changed proposal must never reuse the rejected request's key.
    stale = reopen()
    tables.load_table(name).append(rows(7))
    with patch.object(tables._session, "post", wraps=send) as post:
        committed = stale.append(rows(8))
    keys = [call.kwargs["headers"]["Idempotency-Key"] for call in post.call_args_list]
    assert len(keys) == len(set(keys)) == 2
    assert reopen().last_confirmed == committed
    stale = reopen()
    tables.load_table(name).append(rows(9))
    proposals = []

    def lose_first(url, **kwargs):
        proposals.append((kwargs["headers"]["Idempotency-Key"], kwargs["data"]))
        if len(proposals) == 1:
            raise requests.ConnectionError("lost request during handoff")
        return send(url, **kwargs)

    with (patch.object(tables._session, "post", side_effect=lose_first),
          patch("iceberg_append.time.sleep")):
        committed = stale.append(rows(11), reconnect=lambda: tables.load_table(name))
    assert len(proposals) == 3 and proposals[0] == proposals[1] and proposals[1][0] != proposals[2][0]
    assert reopen().last_confirmed == committed
    turns, attempts = [], []

    def recovering(url, **kwargs):
        if url.endswith("/append-turns"):
            turns.append(url)
        else:
            attempts.append((kwargs["headers"]["Idempotency-Key"], kwargs["data"]))
            if len(attempts) <= 2:
                busy = requests.Response()
                busy.status_code = 503
                busy.headers["Retry-After"] = "1"
                return busy
        return send(url, **kwargs)

    coordinated = TableAppender(tables.load_table(name), journal=path, server_coordinated=True)
    with (patch.object(tables._session, "post", side_effect=recovering),
          patch("iceberg_journal.time.sleep") as sleep):
        committed = coordinated.append(rows(12))
    assert len(turns) == 1 and len(attempts) == 3 and len(set(attempts)) == 1
    assert [call.args[0] for call in sleep.call_args_list] == [1, 2]
    # A failed refresh after a definite conflict must not cause a replay
    # of a proposal the journal has already discarded.
    parent = tables.load_table(name)
    writer = TableAppender(parent, journal=path)
    tables.load_table(name).append(rows(13))
    with (patch.object(parent, "refresh", side_effect=requests.ConnectionError("owner lost after rejection")),
          patch.object(tables._session, "post", wraps=send) as post,
          patch("iceberg_append.time.sleep")):
        committed = writer.append(rows(14), reconnect=lambda: tables.load_table(name))
    assert post.call_count == 2 and writer.pending_id is None and reopen().last_confirmed == committed

    # A transport failure on the next proposal, even for the same batch,
    # must keep that exact key and body recoverable across a restart.
    stale = reopen()
    tables.load_table(name).append(rows(15))
    replacements = []

    def interrupt_replacement(url, **kwargs):
        replacements.append((kwargs["headers"]["Idempotency-Key"], kwargs["data"]))
        if len(replacements) == 2:
            raise requests.Timeout("replacement interrupted")
        return send(url, **kwargs)

    with patch.object(tables._session, "post", side_effect=interrupt_replacement):
        try:
            stale.append(rows(16))
        except requests.Timeout:
            assert stale.pending_id and stale.pending_id == reopen().pending_id
        else:
            raise AssertionError("missing replacement reply was acknowledged")
        committed = reopen().recover()
    assert len(replacements) == 3 and replacements[0][0] != replacements[1][0]
    assert replacements[1] == replacements[2] and reopen().last_confirmed == committed
    crash(reopen(), 10, True)
    tables.load_table(name).manage_snapshots().rollback_to_snapshot(committed).commit()
    try:
        reopen().recover()
    except CommitStateUnknownException:
        assert reopen().pending_id
    else:
        raise AssertionError("stored response confirmed a rolled-back row")
    assert_ids(tables.load_table(name), [1, 2, 3, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15, 16])
    print("Verified producer restart before and after commit, exact replay and durable rejection", flush=True)


def writer_gate(tables, *, coordinated=False, independent_catalog=None):
    """Exercise concurrent appends and read the original snapshot after every wave."""
    tables.properties["s3.request-timeout"] = "60"

    for shared in (True, False):
        mode = "shared" if shared else "independent"
        names = [f"qualification.{mode}_{i}" for i in range(1 if shared else 32)]
        writers = {}
        initial = {}
        confirmed = {}
        expected = {}
        for name in names:
            # Keep the raw contention control. The coordinated trial must
            # finish every operation with retries disabled on the test tables.
            table = tables.create_table(name, schema=SCHEMA, properties={
                "commit.retry.num-retries": "0" if coordinated else "32",
                "commit.retry.max-wait-ms": "2000",
            })
            table.append(rows(0))
            initial[name] = table.current_snapshot().snapshot_id
            confirmed[name] = {initial[name]}
            expected[name] = [0]
            if coordinated and independent_catalog is None:
                writers[name] = TableAppender(table)
        for width in (1, 8, 32):
            start = threading.Barrier(width)
            jobs = []
            for i in range(width):
                name = names[i % len(names)]
                value = width * 100 + i
                expected[name].append(value)
                if independent_catalog is not None:
                    # Each producer owns a distinct REST session and table handle.
                    # Load before the barrier to force every initial parent stale but one.
                    client = independent_catalog()
                    client.properties["s3.request-timeout"] = "60"
                    writer = TableAppender(client.load_table(name), server_coordinated=True)
                else:
                    writer = writers[name] if coordinated else tables.load_table(name)
                jobs.append((writer, value))

            def append(job):
                current, value = job
                start.wait(timeout=60)
                return current.append(rows(value))

            began = time.monotonic()
            with concurrent.futures.ThreadPoolExecutor(max_workers=width) as pool:
                receipts = list(pool.map(append, jobs))
            elapsed = time.monotonic() - began
            if coordinated:
                for i, receipt in enumerate(receipts):
                    confirmed[names[i % len(names)]].add(receipt)
            for name in names[:width]:
                current = tables.load_table(name)
                assert_ids(current, expected[name])
                assert len(current.snapshots()) == len(expected[name])
                if coordinated:
                    assert {s.snapshot_id for s in current.snapshots()} == confirmed[name]
                original = current.scan(snapshot_id=initial[name]).to_arrow()
                assert original["id"].to_pylist() == [0]
            print(f"Verified {width} {mode} writers in {elapsed:.2f}s", flush=True)
        if shared:
            # Conflicts can leave unreferenced manifests. Count stored files,
            # including failed attempts, rather than only the current snapshot.
            location = urlsplit(current.location())
            prefix = location.path.strip("/") + "/metadata/"
            with closing(s3_client(S3)) as storage:
                pages = storage.get_paginator("list_objects_v2").paginate(Bucket=location.netloc, Prefix=prefix)
                manifests = sum(item["Key"].endswith(".avro") for page in pages for item in page["Contents"])
            print(f"Shared table stored {manifests} Avro files for {len(current.snapshots())} snapshots", flush=True)
            if coordinated:
                assert manifests == 2 * len(current.snapshots())
    if coordinated:
        append_recovery_gate(tables)


def data_review_gate():
    """Review two branch appends through the browser API and read the result with PyIceberg."""
    name = "qualification.events"
    tables = catalog("dev")
    tables.create_namespace("qualification")
    table = tables.create_table(name, schema=SCHEMA, properties={"format-version": "2"})
    table.append(rows(0))
    original = str(table.current_snapshot().snapshot_id)
    repo = uuid.UUID(urlsplit(table.location()).netloc.split("--")[0])
    root = f"{SERVER}/api/repos/team/private"
    with requests.Session() as session:
        session.get(f"{SERVER}/auth/login?return_to=%2Fteam%2Fprivate", timeout=60).raise_for_status()
        session.headers.update({
            "origin": SERVER, "x-crab-repository-id": str(repo),
            "x-csrf-token": session.get(f"{SERVER}/api/session", timeout=60).json()["csrf"],
        })

        def read(path):
            response = session.get(root + path, timeout=60)
            response.raise_for_status()
            return response.json()

        def post(path, body, expected=None):
            response = session.post(root + path, json=body, timeout=90)
            if expected is not None:
                assert response.status_code == expected, (response.status_code, response.text[:300])
                return
            assert response.ok, (path, response.status_code, response.text[:300])
            return response.json()

        common = read("/tables?rev=dev")["commit"]
        post("/branches", {"name": "review", "source_oid": common})
        other = catalog("review")
        other.load_table(name).append(rows(1, 2))
        table.append(rows(3))
        post("/pulls", {"request_id": str(new_request_id()), "title": "Review independent appends",
                        "body": "", "base_ref": "refs/heads/dev", "head_ref": "refs/heads/review"})
        update = "/pulls/1/update-branch"
        preview = read(update + "?conflicts=true")
        assert len(preview["conflicts"]) == 1
        conflict = preview["conflicts"][0]
        assert conflict["path"] == ".iceberg/qualification/events.json"
        request = preview["update"]
        check = {field: request[field] for field in ("version", "head_oid", "base_oid")}
        check.update(path_hex=conflict["path_hex"], stage=False)
        plan = post(update + "/appends", check)
        assert plan == dict(head_records="2", base_records="1", total_records="4", files=3, resolution=None), plan
        post(update + "/appends", dict(check, head_oid=common, stage=True), 409)
        staged = post(update + "/appends", dict(check, stage=True))
        assert read("/tables?rev=review")["commit"] == request["head_oid"]
        request["resolutions"] = [dict(path_hex=conflict["path_hex"], text=staged["resolution"])]
        merged = post(update, request)
        assert post(update, request) == merged
        assert_ids(other.load_table(name), range(4))
        assert_ids(tables.load_table(name), [0, 3])
        assert_ids(catalog(common).load_table(name), [0])

        def command(head, kind, **change):
            return dict(reference="refs/heads/review", expected_head=head, request_id=str(new_request_id()),
                        change=dict(kind=kind, namespace="qualification", name="events", **change))

        evolve = command(merged["commit"], "evolve_schema", patches=[
            dict(op="add", name="region", data_type="string", required=False)])
        checked = post("/tables", dict(evolve, preview=True))
        assert not checked["committed"] and checked["schema_id"] == 1
        assert read("/tables?rev=review")["commit"] == merged["commit"]
        assert post("/tables", evolve)["committed"]
        assert post("/tables", evolve)["committed"]
        assert other.load_table(name).schema().find_field("region").field_id == 2
        post("/tables", dict(evolve, preview=True), 409)
        head = read("/tables?rev=review")["commit"]
        rollback = command(head, "restore_snapshot", snapshot=original)
        assert not post("/tables", dict(rollback, preview=True))["committed"]
        assert_ids(other.load_table(name), range(4))
        assert post("/tables", rollback)["committed"]
        restored = other.load_table(name)
        assert_ids(restored, [0])
        assert restored.schema().find_field("region").field_id == 2
        assert_ids(catalog(head).load_table(name), range(4))
        assert read("/tables/maintenance")["cleanup_due_ms"] is not None
        # A different conflict includes a replacement. Check both endpoints
        # against the actual merge base, even when a caller skips preview.
        post("/branches", {"name": "overwrite", "source_oid": common})
        catalog("overwrite").load_table(name).overwrite(rows(4))
        post("/pulls", {"request_id": str(new_request_id()), "title": "Review replacement",
                        "body": "", "base_ref": "refs/heads/dev", "head_ref": "refs/heads/overwrite"})
        update = "/pulls/2/update-branch"
        request = read(update + "?conflicts=true")["update"]
        for stage in (False, True):
            post(update + "/appends", dict(check, head_oid=request["head_oid"], stage=stage,
                                           version=request["version"], base_oid=request["base_oid"]), 422)
        assert read("/tables?rev=overwrite")["commit"] == request["head_oid"]
        print("Verified pull append resolution, replay, schema edits, rollback and historical reads", flush=True)


def multipart_handoff(location):
    """Recover staged parts and a lost completion reply on both surviving endpoints."""
    address = urlsplit(location)
    uploads = []
    etags = {}
    with closing(s3_client(S3)) as writer:
        for suffix in ("staged", "completed"):
            target = dict(Bucket=address.netloc, Key=f"{address.path.strip('/')}/qualification/{suffix}")
            body = suffix.encode() * 1024
            upload = writer.create_multipart_upload(**target)["UploadId"]
            part = writer.upload_part(**target, UploadId=upload, PartNumber=1, Body=body)
            parts = [{"PartNumber": 1, "ETag": part["ETag"]}]
            payload = dict(**target, UploadId=upload, MultipartUpload={"Parts": parts})
            uploads.append((target, body, payload))

        # Let the gateway persist the second receipt but prevent the caller
        # from observing success. Leave the first upload unfinished.
        def lose_reply(http_response, parsed, **_):
            assert http_response.status_code == 200
            etags[uploads[1][2]["UploadId"]] = parsed["ETag"]
            raise ConnectionResetError("Dropped completion reply")

        writer.meta.events.register_first("after-call.s3.CompleteMultipartUpload", lose_reply)
        try:
            writer.complete_multipart_upload(**uploads[1][2])
        except ConnectionResetError:
            pass
        else:
            raise AssertionError("Expected a lost multipart reply")

    def finish(endpoint):
        with closing(s3_client(endpoint)) as client:
            for target, expected, payload in uploads:
                receipt = client.complete_multipart_upload(**payload)["ETag"]
                assert receipt == etags.setdefault(payload["UploadId"], receipt)
                result = client.get_object(**target)
                with result["Body"] as stream:
                    assert result["ETag"] == receipt
                    assert stream.read() == expected

    return finish


def mixed_compaction_gate():
    """Keep independent producers and current and tagged scans active across both owner kills."""
    from collections import Counter

    from pyiceberg.exceptions import ServerError
    from pyiceberg.table.snapshots import Operation

    original = (SERVER, S3)
    peer = (os.environ["CRAB_ICEBERG_PEER_SERVER"], os.environ["CRAB_ICEBERG_PEER_S3"])
    name = "qualification.compaction"
    tag = "refs/tags/maintenance-before"
    mode = os.environ.get("CRAB_ICEBERG_MIXED_ENDURANCE", "0")
    endurance = {"0": 0, "1": 23 * 60, "1h": 3600, "24h": 24 * 3600}[mode]
    transient = (OSError, CommitFailedException, CommitStateUnknownException, ServiceUnavailableError, ServerError)

    # Count the original and replay responses on each signed session.
    # A recovered receipt can otherwise hide failed HTTP attempts.
    responses = Counter()
    response_lock = threading.Lock()

    def observe(response, **_):
        if response.request.method != "POST" or "Idempotency-Key" not in response.request.headers:
            return
        status = response.status_code
        with response_lock:
            responses[status] += 1
        if status >= 500:
            request_id = response.headers.get("X-Request-Id", "")
            if not re.fullmatch(r"[0-9a-f-]{36}", request_id):
                request_id = "unavailable"
            print(f"Mixed commit status={status} request_id={request_id}", flush=True)

    def load(endpoint, ref="maintenance"):
        tables = catalog(ref, *endpoint)
        tables._session.hooks["response"].append(observe)
        tables.properties["s3.request-timeout"] = "60"
        return tables.load_table(name)

    def survivor(endpoint):
        if Path("mixed-return").exists():
            return original
        return peer if Path("mixed-peer").exists() else endpoint

    def append(endpoint, value):
        journal = Path(f"mixed-writer-{value % 2}.sqlite")
        writer = None

        def reconnect():
            return load(survivor(endpoint))

        try:
            writer = TableAppender(during_handoff(reconnect), server_coordinated=True, journal=journal)
            return writer.append(rows(value), reconnect=reconnect)
        except transient as error:
            if isinstance(error, requests.HTTPError) and (error.response is None or error.response.status_code < 500):
                raise
            print(f"Mixed append row={value} error={type(error).__name__}", flush=True)
            if writer is None or writer.pending_id is None:
                return None
            # Reopen the producer's durable slot. An unresolved submission
            # must fail the run before another row can occupy that slot.
            return TableAppender(during_handoff(reconnect), journal=journal).recover()

    def scan(endpoint):
        def read():
            active = survivor(endpoint)
            try:
                assert_ids(load(active, tag), range(4))
                return load(active).scan().to_arrow()["id"].to_pylist()
            except OSError as error:
                if type(error) is OSError and active != survivor(endpoint):
                    raise requests.ConnectionError("scan lost its replica") from error
                raise

        try:
            return during_handoff(read)
        except transient as error:
            if isinstance(error, requests.HTTPError) and (error.response is None or error.response.status_code < 500):
                raise
            print(f"Mixed scan error={type(error).__name__}", flush=True)
            return None

    def timed_operation(operation, *args):
        # Capture completion in the worker. Waiting for the scan in the
        # coordinator would otherwise inflate the first append measurement.
        return operation(*args), time.time_ns()

    finish_uploads = multipart_handoff(load(original).location())
    began = time.monotonic()
    acknowledged = {}
    last_progress = began
    next_report = began + 600
    seen = set(range(4))
    phases = ("initial", "peer", "return", "rewrite-2", "rewrite-3")
    if endurance:
        phases += ("scheduled",)
    completed = [[] for _ in phases]
    attempts = [0] * len(phases)
    value = 4
    first_receipts = set()
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        while True:
            stage = 2 if Path("mixed-return").exists() else int(Path("mixed-peer").exists())
            # Maintenance can finish before both writers have completed three
            # waves after failback. The server waits for mixed-loaded-2, so
            # finish sampling the returning owner before starting that batch.
            if len(completed[2]) >= 3 and Path("mixed-round-2").exists():
                stage = 4 if Path("mixed-round-3").exists() else 3
            if Path("mixed-finished").exists():
                if time.monotonic() - began >= endurance:
                    break
                stage = 5
            endpoint = peer if stage == 1 else original
            started = time.monotonic()
            attempts[stage] += 1
            read = pool.submit(timed_operation, scan, endpoint)
            writes = [
                pool.submit(timed_operation, append, endpoint, value),
                pool.submit(timed_operation, append, peer if stage == 0 else endpoint, value + 1),
            ]
            current, scanned = read.result()
            if current is not None:
                assert len(current) == len(set(current))
                assert seen <= set(current) and acknowledged.keys() <= set(current)
                seen = set(current)
            committed = []
            for future in writes:
                receipt, finished = future.result()
                if receipt is not None:
                    acknowledged[value] = receipt
                    committed.append(finished)
                value += 1
            # A writer already in flight at the kill can recover a receipt
            # before the next full wave begins. Measure both boundaries.
            for phase in ("peer", "return"):
                marker = Path("mixed-" + phase)
                if phase in first_receipts or not marker.exists():
                    continue
                killed = marker.stat().st_mtime_ns
                after = [t for t in committed if t >= killed]
                if after:
                    first_receipts.add(phase)
                    print(f"Mixed {phase} first acknowledged write after kill ms={(min(after) - killed) / 1e6:.1f}",
                          flush=True)
            if current is not None and len(committed) == 2:
                now = time.monotonic()
                assert now - last_progress < 300, "No complete mixed wave for five minutes"
                last_progress = now
                if now >= next_report:
                    print(f"Mixed elapsed={now - began:.1f}s acknowledged={len(acknowledged)}", flush=True)
                    next_report = now + 600
                completed[stage].append((now - started) * 1000)
                if stage in (1, 2) and len(completed[stage]) == 1:
                    marker = Path("mixed-" + phases[stage])
                    killed = marker.stat().st_mtime_ns
                    elapsed = (time.time_ns() - killed) / 1_000_000
                    print(f"Mixed {phases[stage]} first complete wave after kill ms={elapsed:.1f} "
                          f"scan_ms={(scanned - killed) / 1e6:.1f} first_append_ms={(min(committed) - killed) / 1e6:.1f}",
                          flush=True)
                    finish_uploads(endpoint[1])
                    print(f"Verified multipart receipts and bytes on {phases[stage]}", flush=True)
                if stage == 0:
                    Path("mixed-ready").touch()
                elif stage in (3, 4) and len(completed[stage]) == 3:
                    Path(f"mixed-loaded-{stage - 1}").touch()
            # Sample each handoff immediately. A scheduled pause here can
            # consume most of a short interval between ownership changes.
            if stage not in (1, 2) or len(completed[stage]) >= 3:
                time.sleep(3)

    # A passing run needs repeated successful reads and writes on each
    # survivor, not just connection attempts during the recovery windows.
    waves = [len(times) for times in completed]
    print(f"Mixed commit responses={dict(sorted(responses.items()))}", flush=True)
    # A committed batch can also be confirmed from ancestry after losing
    # the response entirely. Only snapshot receipts prove the row set.
    assert responses, "No keyed commit responses observed"
    for label, total, times in zip(phases, attempts, completed):
        print(f"Mixed {label}: {len(times)}/{total} complete waves", flush=True)
        if len(times) >= 2:
            percentiles = statistics.quantiles(times, n=100, method="inclusive")
            print(f"Complete wave ms p50={percentiles[49]:.1f} p95={percentiles[94]:.1f} "
                  f"p99={percentiles[98]:.1f}", flush=True)
    assert waves[0] and min(waves[1:]) >= 3, waves
    assert first_receipts == {"peer", "return"}
    table = load(original)
    history = table.snapshots()
    replacements = sum(s.summary.operation == Operation.REPLACE for s in history)
    with requests.Session() as session:
        session.get(f"{SERVER}/auth/login?return_to=%2Fteam%2Fprivate", timeout=60).raise_for_status()
        repo = uuid.UUID(urlsplit(table.location()).netloc.split("--")[0])
        response = session.get(f"{SERVER}/api/repos/team/private/tables/operations",
                               headers={"x-crab-repository-id": str(repo)}, timeout=60)
        response.raise_for_status()
        activity = response.json()
    status = activity["maintenance"]
    # Each recorded rewrite must come from the branch's published history.
    # Compare IDs as strings, including values wider than a JS safe integer.
    published_rewrites = {str(s.snapshot_id): s for s in history if s.summary.operation == Operation.REPLACE}
    measured = [run["rewrite"] for run in status["history"] if run["rewrite"]]
    assert measured, status
    assert len({item["snapshot"] for item in measured}) == len(measured)
    for rewrite in measured:
        snapshot = published_rewrites[rewrite["snapshot"]]
        assert rewrite["outputs"] == int(snapshot.summary["added-data-files"])
        assert rewrite["input_bytes"] > 0 and rewrite["output_bytes"] > 0
    print(f"Verified {len(measured)} operations dashboard rewrites against Iceberg snapshots", flush=True)
    if endurance >= 3600:
        rewrites = [s.timestamp_ms for s in history if s.summary.operation == Operation.REPLACE]
        checkpoints = [*rewrites, int(time.time() * 1000)]
        assert activity["retired_requests"] > 0, activity
        assert status["last_cleanup_ms"] is not None
        assert status["cleanup_due_ms"] > checkpoints[-1] - 300_000, status
        print("Verified replay reclamation under mixed traffic", flush=True)
        assert replacements >= 3 + endurance // 1800, replacements
        assert all(b - a < 1_800_000 for a, b in zip(checkpoints, checkpoints[1:])), checkpoints
    else:
        assert replacements == (4 if endurance else 3), replacements
    assert time.monotonic() - last_progress < 300
    assert len(acknowledged) == value - 4, "Missing writer receipts"
    by_id = {s.snapshot_id: s.summary.get("crab.append-id") for s in history}
    # A duplicated receipt could otherwise mask another writer's unacknowledged
    # publication even when the final row set and snapshot count look right.
    confirmed = {by_id.get(receipt) for receipt in acknowledged.values()}
    assert None not in confirmed and len(confirmed) == len(acknowledged)
    published = {value for value in by_id.values() if value}
    assert published == confirmed
    expected = set(range(4)) | acknowledged.keys()
    assert seen <= expected
    assert len(history) == 2 + replacements + len(acknowledged)
    assert_ids(table, sorted(expected))
    assert_ids(load(original, tag), range(4))
    print(f"Verified mixed compaction in {time.monotonic() - began:.1f}s, waves={waves}, "
          f"acknowledged={len(acknowledged)}, failed={value - 4 - len(acknowledged)}, "
          f"replacements={replacements}, rows={len(expected)}", flush=True)


def native_scale(tables):
    """Run on fleet_demo_server only. About 1.2 GiB in the test object store."""
    import random
    import duckdb

    endpoint = f"{SERVER}/api/repos/team/private/tables"
    # A local debug server can spend over three seconds completing a
    # multipart upload. This timeout only affects the PyIceberg writer.
    tables.properties["s3.request-timeout"] = "60"
    table = tables.create_table("qualification.measurements", schema=SCHEMA, properties={
        "format-version": "2", "write.parquet.compression-codec": "uncompressed",
        "write.parquet.row-group-limit": "1048576",
    })
    repo = uuid.UUID(urlsplit(table.location()).netloc.split("--")[0])
    with requests.Session() as session:
        session.get(f"{SERVER}/auth/login?return_to=%2Fteam%2Fprivate").raise_for_status()
        headers = {
            "origin": SERVER, "x-crab-repository-id": str(repo),
            "x-csrf-token": session.get(f"{SERVER}/api/session").json()["csrf"],
        }

        def head():
            response = session.get(endpoint, params={"rev": "dev"}, timeout=60)
            response.raise_for_status()
            return response.json()["commit"]

        def query(sql, *names, commit=None):
            commit = commit or head()
            inputs = [dict(alias=alias, namespace=["qualification"], table=name)
                      for alias, name in zip(("a", "b"), names)]
            start = time.monotonic()
            response = session.post(f"{endpoint}/query", headers=headers, timeout=60, json={
                "rev": commit, "request_id": str(new_request_id()), "inputs": inputs, "sql": sql,
            })
            assert response.ok, (response.status_code, response.text[:300])
            assert response.headers["x-crab-commit"] == commit
            scan = json.loads(response.headers["x-crab-table-inputs"])[0]["scan"]
            print(sql, round(time.monotonic() - start, 3), scan, flush=True)
            return pa.ipc.open_stream(response.content).read_all().to_pylist(), scan

        if sys.argv[1] == "wide-shuffle":
            import base64
            hosts = int(os.environ["CRAB_ICEBERG_HOSTS"])
            assert 5 <= hosts <= 16
            schema = pa.schema([("id", pa.int64()), ("event", pa.string())])
            wide = tables.create_table("qualification.wide", schema=schema, properties={
                "write.parquet.compression-codec": "uncompressed",
            })
            # MIN needs every projected value. A single key sends the whole
            # input to one reducer, including one >8 MiB block per mapper.
            rng = random.Random(422)
            rows_per_file = 1152
            minima = []
            for _ in range(hosts):
                events = [base64.b64encode(rng.randbytes(6144)).decode("ascii") for _ in range(rows_per_file)]
                minima.append(min(events))
                wide.append(pa.table({"id": [42] * rows_per_file, "event": events}, schema=schema))
            assert len(list(wide.scan().plan_files())) == hosts
            result, scan = query("SELECT id, MIN(event) AS low, COUNT(*) AS n FROM a GROUP BY id", "wide")
            assert result == [{"id": 42, "low": min(minima), "n": hosts * rows_per_file}]
            assert scan["remote_tasks"] == scan["remote_reducers"] == hosts - 1, scan
            assert scan["task_replays"] == 0 and scan["selected_files"] == hosts, scan
            assert scan["checkpoint_bytes"] > hosts * (8 << 20) + hosts ** 2 * 1024, scan
            print("Wide shuffle matched", hosts, "hosts", flush=True)
            return

        fragmented = tables.create_table("qualification.fragmented", schema=SCHEMA)
        fragmented.update_spec().add_identity("id").commit()
        fragmented.append(pa.table({"id": range(1025)}))
        assert len(list(fragmented.scan().plan_files())) == 1025
        result, scan = query("SELECT id FROM a WHERE id = 7 LIMIT 1", "fragmented")
        assert result == [{"id": 7}] and scan["reads"] == 1
        result, scan = query("SELECT SUM(id) AS s FROM a", "fragmented")
        assert result == [{"s": 524800}] and scan["reads"] == 1025

        equality_fixture(tables, "fragmented", existing=fragmented, keys=range(0, 200002, 2))
        result, scan = query("SELECT COUNT(*) AS n, SUM(id) AS s FROM a", "fragmented")
        assert result == [{"n": 512, "s": 512 * 512}], result
        assert scan["selected_files"] == 1025 and scan["remote_tasks"] == 2
        assert scan["manifests"] == 2 and scan["reads"] < 2200 and scan["task_replays"] == 0, scan

        result, scan = query("SELECT id, COUNT(*) AS n FROM a GROUP BY id", "fragmented")
        assert sorted((r["id"], r["n"]) for r in result) == [(i, 1) for i in range(1, 1025, 2)]
        assert scan["manifests"] == 2 and scan["reads"] < 2200 and scan["task_replays"] == 0, scan
        assert scan["remote_tasks"] == scan["remote_reducers"] == 2, scan

        # A remainder-only partitioner routes all 9,600 partial groups to
        # one reducer, exceeding the 256 KiB terminal checkpoint.
        strided = tables.create_table("qualification.strided", schema=SCHEMA)
        ids = range(0, 9600 * 12, 12)
        for _ in range(3):
            strided.append(pa.table({"id": ids}))
        result, scan = query("SELECT id, COUNT(*) AS n, SUM(id) AS s FROM a GROUP BY id", "strided")
        assert sorted((r["id"], r["n"], r["s"]) for r in result) == [(i, 3, i * 3) for i in ids]
        assert scan["remote_tasks"] == scan["remote_reducers"] == 2 and scan["task_replays"] == 0, scan

        # One hot key appears in every mapper. Long independent keys force
        # external blocks even after compression. A local fallback cannot pass.
        schema = pa.schema([("k", pa.string())])
        sides = ("left_keys", "right_keys")
        for name in sides:
            side = tables.create_table(f"qualification.{name}", schema=schema)
            for part in range(3):
                keys = [hashlib.sha512(f"{part}/{i}".encode()).hexdigest() for i in range(29500)]
                keys.extend(["hot"] * 500)
                side.append(pa.table({"k": keys}, schema=schema))
        sql = "SELECT COUNT(*) AS n FROM a JOIN b ON a.k = b.k"
        result, scan = query(sql, *sides)
        assert result == [{"n": 3 * 29500 + 1500 ** 2}], result
        assert scan["remote_tasks"] == scan["remote_reducers"] == 2, scan
        assert scan["checkpoint_bytes"] > 9 * 256 * 1024 and scan["task_replays"] == 0, scan

        # Concentrate 84,000 of 90,000 probe rows on one dimension key.
        # Only one build row matches, so skew dominates the shuffle cost.
        skew = tables.create_table("qualification.skew", schema=schema)
        hot = hashlib.sha512(b"0/0").hexdigest()
        for _ in range(3):
            skew.append(pa.table({"k": [hot] * 28000 + ["missing"] * 2000}, schema=schema))
        result, scan = query(sql, "skew", "right_keys")
        assert result == [{"n": 84000}], result
        assert scan["remote_tasks"] == scan["remote_reducers"] == 2, scan
        assert scan["checkpoint_bytes"] > 9 * 256 * 1024 and scan["task_replays"] == 0, scan

        grouped = tables.create_table("qualification.grouped", schema=SCHEMA)
        for _ in range(3):
            grouped.append(pa.table({"id": [0, 1, 2, 3] * 262144}))
        def check_grouped(commit, per_key):
            sql = "SELECT COUNT(*) AS n, id AS k, SUM(id) AS s FROM a GROUP BY id"
            result, scan = query(sql, "grouped", commit=commit)
            assert sorted(result, key=lambda row: row["k"]) == [
                {"k": i, "n": per_key, "s": i * per_key} for i in range(4)
            ], result
            assert scan["remote_reducers"] == 2 and scan["task_replays"] == 0
            assert 0 < scan["exchange_bytes"] < 64 * 1024

        # A query submitted against the previous head must never include the
        # concurrent append, even if publication wins the race with planning.
        per_key = 3 * 262144
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            for _ in range(8):
                pinned = pool.submit(check_grouped, head(), per_key)
                grouped.append(pa.table({"id": [0, 1, 2, 3] * 4096}))
                pinned.result()
                per_key += 4096
        check_grouped(head(), per_key)

        dimension = tables.create_table("qualification.dimension", schema=SCHEMA)
        dimension.append(rows(8))
        probe = tables.create_table("qualification.probe", schema=SCHEMA)
        probe.append(pa.table({"id": range(100001)}))
        result, _ = query("SELECT COUNT(*) AS n FROM a JOIN b ON a.id = b.id", "probe", "dimension")
        assert result == [{"n": 1}]

        rng = random.Random(42)
        expected = 0
        count = 8 << 20
        for i in range(18):
            data = pa.py_buffer(rng.randbytes(count * 8))
            ids = pa.Array.from_buffers(pa.int64(), count, [None, data])
            batch = pa.table({"id": ids})
            expected += duckdb.sql("SELECT sum(id) FROM batch").fetchone()[0]
            table.append(batch)
            print("Committed file", i + 1, flush=True)
        result, scan = query("SELECT COUNT(*) AS n, SUM(id) AS s FROM a", "measurements")
        assert result == [{"n": count * 18, "s": expected}], (result, expected)
        assert scan["read_bytes"] > 1 << 30 and scan["remote_tasks"] == 2
        assert scan["task_replays"] == 0 and scan["manifests"] == 18
        print("Distributed checksum matched DuckDB", expected, flush=True)


def main():
    phase = sys.argv[1]
    if phase == "contract":
        return catalog_contract()
    if phase == "compatibility":
        return compatibility_kit()
    if phase == "data-review":
        return data_review_gate()
    if phase == "mixed":
        mixed_compaction_gate()
        return
    if phase in ("native-query", "distributed-query", "native-fleet", "native-scale", "wide-shuffle", "writers", "coordinated-writers", "server-writers"):
        # Only seed dev on the disposable demo server.
        settings = Path(os.environ["CRAB_ICEBERG_DEMO_DIR"]) / "server.env"
        demo = dict(line.split("=", 1) for line in settings.read_text().splitlines())
        if (SERVER, S3) != (demo["SERVER"], demo["S3"]):
            raise ValueError("Use the endpoints from the Iceberg demo server")
        s3_client(S3).put_object(Bucket="team", Key="private/dev/README.md", Body=b"iceberg")
        tables = catalog("dev")
        tables.create_namespace("qualification")
        if phase in ("writers", "coordinated-writers", "server-writers"):
            writer_gate(tables, coordinated=phase != "writers",
                        independent_catalog=(lambda: catalog("dev")) if phase == "server-writers" else None)
            return
        if phase in ("native-scale", "wide-shuffle"):
            native_scale(tables)
            return
        tables.create_table("qualification.events", schema=SCHEMA).append(rows(0, 1, 2, 3))
        equality_fixture(tables)
        with tempfile.TemporaryDirectory(prefix="iceberg-query-") as directory:
            spark_gate(Path(directory), native_query=True, distributed=phase == "distributed-query",
                       fleet=phase == "native-fleet")
        return
    tables = catalog("maintenance" if phase == "prepare-maintenance" else "dev")
    if phase == "prepare-query":
        # Durable writes through the fault-injection proxy can exceed the
        # AWS SDK's three-second socket timeout on macOS and Windows.
        tables.properties["s3.request-timeout"] = "60"
        table = tables.create_table("recovery.query_rows", schema=SCHEMA)
        table.append(rows(1, 2, 3))
        table.append(rows(4, 5, 6))
        assert len(list(table.scan().plan_files())) == 2
        export = tables.create_table("recovery.export_rows", schema=SCHEMA)
        export.append(pa.table({"id": range(150000)}, schema=SCHEMA))
        export.append(pa.table({"id": range(150000, 300001)}, schema=SCHEMA))
        return
    if phase == "advance":
        tables.load_table("qualification.events").append(rows(4))
        return
    if phase == "merged":
        assert_ids(catalog("main").load_table("qualification.events"), range(5))
        assert_ids(catalog("refs/tags/iceberg-before").load_table("qualification.events"), range(4))
        for ref, count in (("maintenance", 1), ("refs/tags/maintenance-before", 2)):
            compacted = catalog(ref).load_table("qualification.compaction")
            assert_ids(compacted, range(4))
            assert len(list(compacted.scan().plan_files())) == count
        print("Compacted branch and original tag rows and file counts passed", flush=True)
        return
    assert phase in ("prepare-maintenance", "engines")
    # Receipt replay works before the crashed owner's write leases expire.
    # Let this new write wait for those leases before starting the workload.
    deadline = time.monotonic() + 90
    while True:
        try:
            tables.create_namespace_if_not_exists("qualification")
            break
        except ServiceUnavailableError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(1)
    if phase == "prepare-maintenance":
        table = tables.create_table("qualification.compaction", schema=SCHEMA,
                                    properties={"format-version": "2"})
        table.append(rows(0, 1))
        table.append(rows(2, 3))
        assert_ids(table, range(4))
        assert len(list(table.scan().plan_files())) == 2
        return
    table = tables.create_table("qualification.events", schema=SCHEMA)
    table.append(rows(0, 1))
    first = table.current_snapshot().snapshot_id
    stale = tables.load_table("qualification.events")
    table.append(rows(2))
    refused = catalog_http("namespaces/qualification/tables/events", {
        "requirements": [{"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": first}],
        "updates": [{"action": "set-properties", "updates": {"stale": "must not publish"}}],
    })
    assert refused.status_code == 409, refused.text
    stale.append(rows(3))
    assert_ids(stale, range(4))
    assert stale.scan(snapshot_id=first).to_arrow().num_rows == 2
    assert not catalog("main").table_exists("qualification.events")
    append_recovery_gate(tables)
    transaction_gate(tables)
    peer = catalog("dev", os.environ["CRAB_ICEBERG_PEER_SERVER"], os.environ["CRAB_ICEBERG_PEER_S3"])
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        writers = [(tables.load_table("qualification.first_tx"), 4),
                   (peer.load_table("qualification.second_tx"), 5)]
        list(pool.map(lambda writer: writer[0].append(rows(writer[1])), writers))
    assert_ids(peer.load_table("qualification.first_tx"), (4,))
    assert_ids(tables.load_table("qualification.second_tx"), (5,))
    page_integrity_gate(tables)
    equality_fixture(tables)
    with tempfile.TemporaryDirectory(prefix="iceberg-") as directory:
        root = Path(directory)
        spark_gate(root)
        duckdb_gate()
        trino_gate(root)
    large_objects(table.location())


if __name__ == "__main__":
    main()
