#!/usr/bin/env python3
"""Meter the two-tenant OCI range test against disposable loopback RustFS."""

import json
import os
import resource
import subprocess
import sys
from urllib.parse import urlsplit

from run_concurrent_push_smoke import RequestCountingProxy


def main(binary: str) -> None:
    key = "CRAB_HTTP_CELL_TEST_ENDPOINT"
    endpoint = urlsplit(os.environ[key])
    if endpoint.scheme != "http" or endpoint.hostname != "127.0.0.1":
        raise SystemExit("registry metering requires loopback RustFS")
    meter = RequestCountingProxy(os.environ[key], os.environ["CRAB_HTTP_CELL_TEST_PREFIX"])
    test = "packages::oci::tests::rustfs_registry_concurrent_tenants_publish_xet_layers_and_read_ranges"
    meter.start()
    try:
        subprocess.run(
            [binary, "--exact", "--ignored", "--nocapture", test],
            env={**os.environ, key: meter.url},
            check=True,
        )
    finally:
        meter.close()

    report = meter.snapshot(include_paths=False)
    if sys.platform == "linux":
        report["peak_rss_bytes"] = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss * 1024
    print(json.dumps(report, sort_keys=True), flush=True)
    # One data object and one recipe per layer. Each range uses two GETs.
    # Up to eight cold readers can race to fetch the recipe and index.
    limits = {"put": 4, "get": 2 * 64 + 2 * 8, "head": 8}
    operations = report["operations"]
    if (
        not operations.get("put")
        or not operations.get("get")
        or any(count > limits.get(op, 0) for op, count in operations.items())
        or report["statuses"].get("2xx") != report["requests"]
        or report["proxy_errors"]
        or report["request_body_bytes"] > 35 * 1024**2
        or report["response_body_bytes"] > 10 * 1024**2
    ):
        raise SystemExit("registry storage exceeded its request or transfer budget")


if __name__ == "__main__":
    main(sys.argv[1])
