"""Read-only canary for direct Crab Server replica origins after a cutover."""

import argparse
import json
import os
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import quote, urlsplit

import requests


def verify_replicas(
    nodes,
    repository,
    token,
    receipt,
    query,
    expected_rows,
    *,
    prewarm=False,
    recover_seconds=0,
    min_peer_lists=0,
    min_indexed_rows=0,
):
    if not 0 <= recover_seconds <= 120 or min_peer_lists < 0 or min_indexed_rows < 0:
        raise ValueError("Invalid recovery window, peer count or row count")
    owner, name = repository.split("/")
    if any(part in ("", ".", "..") for part in (owner, name)):
        raise ValueError("Expected owner/name")
    if "expected_release" in query or not expected_rows:
        raise ValueError("Supply an unpinned vector query and non-empty expected rows")
    origins = set()
    for node in nodes:
        url = urlsplit(node)
        if (
            not url.hostname
            or url.username is not None
            or url.path
            or url.query
            or url.fragment
            or not (
                url.scheme == "https"
                or (url.scheme == "http" and url.hostname == "127.0.0.1")
            )
        ):
            raise ValueError("Use bare HTTPS origins or loopback test listeners")
        origins.add((url.hostname, url.port or (443 if url.scheme == "https" else 80)))
    if len(origins) < 2 or len(origins) != len(nodes):
        raise ValueError("Supply distinct replica origins")

    manifest = receipt["manifest"]
    if "config" in query or "split" in query:
        members = [manifest, *receipt.get("additional", [])]
        matches = [
            m
            for m in members
            if all(m["data"][key] == query.get(key) for key in ("config", "split"))
        ]
        if len(matches) != 1:
            raise ValueError("Canary must identify one release member")
        manifest = matches[0]
    expected = {
        "release": receipt["id"],
        "generation": receipt["generation"],
        "repository": receipt["scope"]["repository"],
        "search": manifest["search"],
        **{key: manifest["data"][key] for key in ("commit", "config", "split", "spec")},
    }
    if min_indexed_rows:
        if manifest["rows"] < min_indexed_rows or not query.get("nprobes"):
            raise ValueError("Expected an indexed canary at the requested scale")
        expected["indexed_rows"] = manifest["rows"]
        expected["nprobes"] = query["nprobes"]
    path = f"/api/repos/{quote(owner)}/{quote(name)}/datasets/lance/releases/query"

    started = time.monotonic()
    deadline = started + recover_seconds

    def probe(node):
        def post(body):
            # Retry transport and availability failures only during a declared
            # handoff. A conflicting pin or wrong successful result is final.
            while True:
                remaining = deadline - time.monotonic()
                if recover_seconds and remaining <= 0:
                    raise TimeoutError(f"{node} exceeded recovery window")
                try:
                    response = requests.post(
                        node + path,
                        json=body,
                        auth=("crab", token),
                        allow_redirects=False,
                        timeout=min(35, remaining) if recover_seconds else 35,
                    )
                except requests.exceptions.SSLError:
                    raise
                except (requests.ConnectionError, requests.Timeout):
                    if not recover_seconds:
                        raise
                else:
                    if recover_seconds and time.monotonic() > deadline:
                        raise TimeoutError(f"{node} exceeded recovery window")
                    if not recover_seconds or response.status_code not in (
                        502,
                        503,
                        504,
                    ):
                        return response
                time.sleep(min(0.5, max(0, deadline - time.monotonic())))

        pinned = {**query, "expected_release": receipt["id"]}
        costs = []
        peers = []
        workers = set()
        # Warm only the approved ID, then exercise normal unpinned traffic.
        for body in (pinned, query) if prewarm else (query, pinned):
            response = post(body)
            if response.status_code != 200:
                raise RuntimeError(f"{node} returned HTTP {response.status_code}")
            if "no-store" not in response.headers.get("Cache-Control", ""):
                raise RuntimeError(f"{node} permits response caching")
            result = response.json()
            for key, value in expected.items():
                if result[key] != value:
                    raise RuntimeError(f"{node} returned a different {key}")
            if [hit["row"] for hit in result["rows"]] != expected_rows:
                raise RuntimeError(f"{node} returned unexpected ranked rows")
            if result["peer_lists"] < min_peer_lists:
                raise RuntimeError(f"{node} served too few lists on peers")
            workers.add(response.headers.get("crab-dataset-replica"))
            peers.append(result["peer_lists"])
            costs.append(response.headers["crab-dataset-storage"])
        if prewarm and costs[-1] != "get=0, head=0, range=0, bytes=0":
            raise RuntimeError(f"{node} missed the warm cache")
        if len(workers) != 1 or not all(workers):
            raise RuntimeError(f"{node} lacks a stable Fleet replica identity")
        if receipt["previous"] is not None:
            stale = post({**query, "expected_release": receipt["previous"]})
            if stale.status_code != 409:
                raise RuntimeError(f"{node} did not reject the prior release")
        return {
            "origin": node,
            "replica": workers.pop(),
            "elapsed_ms": round((time.monotonic() - started) * 1000),
            "storage": costs,
            "peer_lists": peers,
        }

    with ThreadPoolExecutor(max_workers=min(len(nodes), 8)) as pool:
        probes = list(pool.map(probe, nodes))
    if len({p["replica"] for p in probes}) != len(nodes):
        raise RuntimeError("Multiple origins reached the same Fleet replica")
    return {
        "replicas": len(nodes),
        "rows": manifest["rows"],
        "probes": probes,
        "generation": receipt["generation"],
        "release": receipt["id"],
    }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("repository", help="owner/name")
    cli.add_argument("receipt", type=Path, help="approved activation response JSON")
    cli.add_argument("canary", type=Path, help="JSON with query body and expected_rows")
    cli.add_argument("origins", nargs="+")
    cli.add_argument(
        "--prewarm",
        action="store_true",
        help="Pin first and require a zero-read replay",
    )
    cli.add_argument(
        "--recover-seconds", type=int, default=0, help="Handoff window (1–120 seconds)"
    )
    cli.add_argument("--min-peer-lists", type=int, default=0)
    cli.add_argument("--min-indexed-rows", type=int, default=0)
    args = cli.parse_args()
    canary = json.loads(args.canary.read_bytes())
    print(
        json.dumps(
            verify_replicas(
                args.origins,
                args.repository,
                os.environ["CRAB_READ_TOKEN"],
                json.loads(args.receipt.read_bytes()),
                canary["query"],
                canary["expected_rows"],
                prewarm=args.prewarm,
                recover_seconds=args.recover_seconds,
                min_peer_lists=args.min_peer_lists,
                min_indexed_rows=args.min_indexed_rows,
            )
        )
    )
