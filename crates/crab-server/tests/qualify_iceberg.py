"""Pinned real-engine qualification for the Crab Server Iceberg v2 catalog."""

import concurrent.futures
import hashlib
import os
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit

import boto3
import duckdb
import pyarrow as pa
import requests
from botocore.config import Config
from botocore.exceptions import ClientError
from pyiceberg.catalog import load_catalog
from pyiceberg.exceptions import ServiceUnavailableError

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


def spark_gate(root):
    from pyspark.sql import SparkSession

    options = {
        "type": "rest", "uri": f"{SERVER}/api/iceberg", "warehouse": WAREHOUSE + "dev",
        "rest.auth.type": "sigv4", "rest.auth.sigv4.delegate-auth-type": "none",
        "rest.signing-name": "execute-api", "rest.signing-region": "us-east-1",
        "io-impl": "org.apache.iceberg.aws.s3.S3FileIO",
        "client.region": "us-east-1", "s3.endpoint": S3, "s3.path-style-access": "true",
    }
    builder = (
        SparkSession.builder.master("local[2]").appName("Crab Iceberg v2 qualification")
        .config("spark.ui.enabled", "false")
        .config("spark.driver.host", "127.0.0.1")
        .config("spark.driver.bindAddress", "127.0.0.1")
        .config("spark.sql.shuffle.partitions", "2")
        .config("spark.local.dir", str(root / "spark"))
        .config("spark.sql.warehouse.dir", str(root / "warehouse"))
        .config("spark.jars", os.environ["CRAB_ICEBERG_JARS"])
        .config("spark.sql.extensions", "org.apache.iceberg.spark.extensions.IcebergSparkSessionExtensions")
        .config("spark.sql.catalog.crab", "org.apache.iceberg.spark.SparkCatalog")
    )
    for name, value in options.items():
        builder = builder.config(f"spark.sql.catalog.crab.{name}", value)
    spark = builder.getOrCreate()
    spark.sparkContext.setLogLevel("ERROR")
    try:
        assert spark.sql("SELECT count(*) FROM crab.qualification.events").first()[0] == 4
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
    finally:
        spark.stop()
    print("Spark staged create, all v2 DELETE types, time travel, evolution, MERGE and overwrite passed", flush=True)


def equality_fixture(tables):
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

    table = tables.create_table("qualification.equality", schema=SCHEMA)
    table.append(rows(0, 1, 2, 3))
    previous = table.current_snapshot()
    sequence = previous.sequence_number + 1
    snapshot = previous.snapshot_id ^ 1
    location = table.location()
    field_id = table.schema().find_field("id").field_id
    schema = pa.schema([pa.field("id", pa.int64(), metadata={b"PARQUET:field_id": str(field_id).encode()})])
    output = pa.BufferOutputStream()
    pq.write_table(pa.table({"id": [1]}, schema=schema), output)
    delete = output.getvalue().to_pybytes()
    delete_path = f"{location}/data/equality.parquet"
    data_file = DataFile.from_args(
        _table_format_version=2, content=DataFileContent.EQUALITY_DELETES, file_path=delete_path,
        file_format=FileFormat.PARQUET, partition=Record(), record_count=1, file_size_in_bytes=len(delete),
        equality_ids=[field_id],
    )
    writer = EqualityWriter(table.spec(), table.schema(), table.io.new_output(
        f"{location}/metadata/equality.avro"), snapshot, "null")
    with writer:
        writer.add(ManifestEntry.from_args(
            status=ManifestEntryStatus.ADDED, snapshot_id=snapshot, sequence_number=None, data_file=data_file,
        ))
    listing = f"{location}/metadata/equality-snapshot.avro"
    with write_manifest_list(2, table.io.new_output(listing), snapshot, previous.snapshot_id, sequence, "null") as manifest_list:
        manifest_list.add_manifests([*previous.manifests(table.io), writer.to_manifest_file()])
    route = "namespaces/qualification/tables/equality"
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
    missing = commit_http(route, commit)
    assert missing.status_code == 400 and delete_path in missing.text, missing.text
    assert tables.load_table("qualification.equality").current_snapshot().snapshot_id == previous.snapshot_id
    with table.io.new_output(delete_path).create() as file:
        file.write(delete)
    commit_http(route, commit).raise_for_status()

    statistics_path = f"{location}/metadata/missing.puffin"
    missing = commit_http(route, {"requirements": [], "updates": [{
        "action": "set-statistics", "statistics": {"snapshot-id": snapshot,
            "statistics-path": statistics_path, "file-size-in-bytes": 64,
            "file-footer-size-in-bytes": 32, "blob-metadata": []},
    }]})
    assert missing.status_code == 400 and statistics_path in missing.text, missing.text


def commit_http(path, payload):
    from botocore.auth import SigV4Auth
    from botocore.awsrequest import AWSRequest
    from botocore.credentials import Credentials
    import json

    def signed(method, url, body=None):
        request = AWSRequest(method=method, url=url, data=body, headers={"Content-Type": "application/json"})
        SigV4Auth(Credentials(KEY, SECRET), "execute-api", "us-east-1").add_auth(request)
        return requests.request(method, url, data=body, headers=dict(request.headers), timeout=60)

    config = signed("GET", f"{SERVER}/api/iceberg/v1/config?warehouse=team%2Fprivate%2Fdev")
    config.raise_for_status()
    prefix = config.json()["overrides"]["prefix"]
    response = signed("POST", f"{SERVER}/api/iceberg/v1/{prefix}/{path}", json.dumps(payload).encode())
    return response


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
    assert commit_http(route, {"table-changes": [left, right]}).status_code == 409
    assert "qualification" not in tables.load_table("qualification.first_tx").properties
    right = change("second_tx", second.metadata.table_uuid)
    commit_http(route, {"table-changes": [left, right]}).raise_for_status()
    for identifier in ("qualification.first_tx", "qualification.second_tx"):
        assert tables.load_table(identifier).properties["qualification"] == "published"
    print("Two-table transaction publishes all changes or none", flush=True)


def duckdb_gate():
    with duckdb.connect() as db:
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
        assert db.execute("SELECT id FROM crab.qualification.events ORDER BY id").fetchall() == [
            (0,), (1,), (2,), (3,),
        ]
    print("DuckDB REST catalog scan passed", flush=True)


def trino_gate(root):
    from trino.dbapi import connect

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
        cursor.execute("SELECT id FROM events ORDER BY id")
        assert cursor.fetchall() == [[0], [1], [2], [3]]
        cursor.execute("SELECT id FROM equality ORDER BY id")
        assert cursor.fetchall() == [[0], [2], [3]]
    except Exception:
        subprocess.run(["docker", "logs", "--tail", "80", name], check=False)
        raise
    finally:
        subprocess.run(["docker", "rm", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print("Trino REST catalog and equality delete scan passed", flush=True)


def main():
    phase = sys.argv[1]
    tables = catalog("dev")
    if phase == "advance":
        tables.load_table("qualification.events").append(rows(4))
        return
    if phase == "merged":
        assert_ids(catalog("main").load_table("qualification.events"), range(5))
        assert_ids(catalog("refs/tags/iceberg-before").load_table("qualification.events"), range(4))
        return
    assert phase == "engines"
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
    table = tables.create_table("qualification.events", schema=SCHEMA)
    table.append(rows(0, 1))
    first = table.current_snapshot().snapshot_id
    stale = tables.load_table("qualification.events")
    table.append(rows(2))
    refused = commit_http("namespaces/qualification/tables/events", {
        "requirements": [{"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": first}],
        "updates": [{"action": "set-properties", "updates": {"stale": "must not publish"}}],
    })
    assert refused.status_code == 409, refused.text
    stale.append(rows(3))
    assert_ids(stale, range(4))
    assert stale.scan(snapshot_id=first).to_arrow().num_rows == 2
    assert not catalog("main").table_exists("qualification.events")
    transaction_gate(tables)
    peer = catalog("dev", os.environ["CRAB_ICEBERG_PEER_SERVER"], os.environ["CRAB_ICEBERG_PEER_S3"])
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        writers = [(tables.load_table("qualification.first_tx"), 4),
                   (peer.load_table("qualification.second_tx"), 5)]
        list(pool.map(lambda writer: writer[0].append(rows(writer[1])), writers))
    assert_ids(peer.load_table("qualification.first_tx"), (4,))
    assert_ids(tables.load_table("qualification.second_tx"), (5,))
    equality_fixture(tables)
    with tempfile.TemporaryDirectory(prefix="iceberg-") as directory:
        root = Path(directory)
        spark_gate(root)
        duckdb_gate()
        trino_gate(root)
    large_objects(table.location())


if __name__ == "__main__":
    main()
