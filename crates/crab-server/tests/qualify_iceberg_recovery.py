"""Run bounded Iceberg recovery drills with a disposable loopback RustFS store."""

import argparse
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

from project_root_backup import copy_root

PROVIDER = (
    "rustfs_staging_sweep_deletes_across_provider_pages",
    "versioned_rustfs_rechecks_both_objects_before_reusing_a_projection",
    "rustfs_scheduled_compaction_rewrites_files_and_preserves_tagged_rows",
    "rustfs_table_lifecycle_preserves_file_access",
)
RECOVERY = (
    "idempotency_replays_the_published_response_after_the_branch_advances",
    "transactions_land_every_table_or_none",
    "one_retained_view_survives_a_drop_between_table_lookups",
    "background_retries_keep_one_private_result_and_recheck_access",
    "replacement_coordinator_publishes_once_to_the_original_background_run",
    "two_replicas_reduce_once_after_losing_a_completed_task",
    "distributed_skew_splits_the_dominant_file_beside_an_intact_neighbor",
    "distributed_external_sort_interleaves_runs_across_chunks_and_keeps_duplicates",
    "distributed_external_sort_merges_five_runs_and_expands_narrow_slots",
    "distributed_hot_join_exceeds_one_reducer_and_preserves_cold_pairs",
    "distributed_join_shares_two_hot_buckets_while_a_peer_is_busy",
    "distributed_hot_join_recombines_two_groups_and_keeps_both_helpers_keys",
    "distributed_ordered_limits_merge_once_and_offset_stays_local",
    "distributed_background_groups_stream_multiple_reducer_chunks_without_a_rescan",
    "distributed_background_join_and_partial_groups_preserve_duplicates_and_empty_buckets",
    "three_replicas_exchange_rows_and_resume_a_stopped_coordinator",
)
GC = ("rustfs_repository_sweep_preserves_tagged_rows",)
MIXED = ("rustfs_iceberg_mixed_compaction_failover",)
# Include fixture startup and teardown outside the Rust mixed-phase deadline.
MIXED_LIMITS = {"short": ("0", 2100), "1h": ("1h", 4800), "24h": ("24h", 87_600)}


def run(binary, crate, group, env, timeout=900):
    # Resolve exact names so a rename cannot quietly skip a drill.
    names = subprocess.check_output([binary, "--list", *group], env=env, text=True)
    cases = [line.removesuffix(": test") for line in names.splitlines() if line.endswith(": test")]
    if sorted(name.split("::")[-1] for name in cases) != sorted(group):
        raise RuntimeError(f"Expected {group}, found {cases}")
    progress = ["--nocapture"] if group == MIXED else []
    subprocess.run([binary, "--exact", "--include-ignored", "--test-threads=1", *progress, *cases],
                   cwd=crate, env=env, check=True, timeout=timeout)


def exercise(binary, cli, root, repeats, crash, mixed):
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        address = "127.0.0.1:%d" % probe.getsockname()[1]
    endpoint = "http://" + address
    bucket = "iceberg-recovery"
    env = {k: v for k, v in os.environ.items() if not k.startswith(("AWS_", "RUSTFS_", "CRAB_"))}
    env.update(
        TMPDIR=str(root), AWS_ACCESS_KEY_ID="iceberg-fixture", AWS_SECRET_ACCESS_KEY=secrets.token_hex(24),
        AWS_ENDPOINT_URL_S3=endpoint, AWS_ALLOW_HTTP="true", AWS_VIRTUAL_HOSTED_STYLE_REQUEST="false",
        AWS_CONFIG_FILE=os.devnull, AWS_SHARED_CREDENTIALS_FILE=os.devnull,
        AWS_DEFAULT_REGION="us-east-1", AWS_EC2_METADATA_DISABLED="true", AWS_PAGER="",
        NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost",
        CRAB_HTTP_CELL_TEST_ENDPOINT=endpoint, CRAB_HTTP_CELL_TEST_BUCKET=bucket,
        CRAB_HTTP_CELL_TEST_BINARY=str(Path("target/debug/crab-server").resolve(strict=True)),
        CRAB_ICEBERG_PYTHON=sys.executable, RUST_MIN_STACK="8388608",
    )
    origin = dict(env, RUSTFS_ACCESS_KEY=env["AWS_ACCESS_KEY_ID"],
                  RUSTFS_SECRET_KEY=env["AWS_SECRET_ACCESS_KEY"], RUSTFS_CONSOLE_ENABLE="false")
    (root / "data").mkdir()
    aws = ["aws", "--endpoint-url", endpoint, "s3api"]
    with subprocess.Popen(["rustfs", "server", "--address", address, str(root / "data")],
                          env=origin, cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT) as server:
        try:
            for _ in range(30):
                if server.poll() is not None:
                    raise RuntimeError("Local RustFS exited during startup")
                if subprocess.run([*aws, "list-buckets"], env=env, timeout=10,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
                    break
                time.sleep(0.25)
            else:
                raise TimeoutError("Local RustFS did not become ready")
            subprocess.run([*aws, "create-bucket", "--bucket", bucket], env=env, check=True,
                           stdout=subprocess.DEVNULL)
            subprocess.run([*aws, "put-bucket-versioning", "--bucket", bucket,
                            "--versioning-configuration", "Status=Enabled"], env=env, check=True)
            for i in range(repeats):
                env["CRAB_HTTP_CELL_TEST_PREFIX"] = f"pass-{i + 1}"
                print(f"Recovery drill {i + 1}/{repeats}", flush=True)
                if mixed:
                    mode, timeout = MIXED_LIMITS[mixed]
                    print(f"Mixed compaction and owner loss ({mixed})", flush=True)
                    run(binary, "crates/crab-server", MIXED,
                        dict(env, CRAB_ICEBERG_MIXED_ENDURANCE=mode), timeout)
                if cli is None:
                    continue
                run(binary, "crates/crab-server", PROVIDER, env)
                run(cli, "crates/crab-cli", GC, env)
                run(binary, "crates/crab-server", RECOVERY, env)
                if crash:
                    run(binary, "crates/crab-server", ("rustfs_iceberg_query_coordinator_loss",), env)
                # Writers have stopped. Check current versions against a separate
                # bucket, including all table and coordination objects in this pass.
                prefix = env["CRAB_HTTP_CELL_TEST_PREFIX"]
                artifacts = root / prefix
                artifacts.mkdir()
                _, proof, cleanup = copy_root(f"s3://{bucket}/{prefix}", artifacts, env, select_versions=True)
                try:
                    print(f"Verified {proof['objects']} objects, {proof['bytes']} bytes", flush=True)
                finally:
                    cleanup()
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    server.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="crab-server libtest executable")
    parser.add_argument("cli", type=Path, nargs="?", help="crab-cli libtest executable for the full recovery suite")
    parser.add_argument("--mixed", choices=MIXED_LIMITS,
                        help="Include the two-replica compaction drill. Omit the CLI executable to run only that drill.")
    parser.add_argument("--crash", action="store_true", help="Also kill both real coordinators. Requires PyIceberg.")
    parser.add_argument("--repeats", type=int, choices=range(1, 11), default=2)
    args = parser.parse_args()
    if not args.cli and (not args.mixed or args.crash):
        parser.error("Provide the CLI executable for the recovery suite or choose --mixed alone")
    cli = args.cli.resolve(strict=True) if args.cli else None
    with tempfile.TemporaryDirectory(prefix="iceberg-drill-") as directory:
        exercise(args.binary.resolve(strict=True), cli, Path(directory).resolve(),
                 args.repeats, args.crash, args.mixed)
