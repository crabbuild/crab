"""Compare prepared or native indexed Crab splits from a trusted CI checkout."""

import argparse
import hashlib
import json
import math
import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlsplit

import lance_release
import requests

SIDES = ("base", "candidate")


class RetrievalError(Exception):
    """A refusal with no private response data."""


def require(condition):
    if not condition:
        raise ValueError("Invalid comparison")


def unique_fields(pairs):
    fields = dict(pairs)
    require(len(fields) == len(pairs))
    return fields


def label(value):
    return (
        isinstance(value, str)
        and 0 < len(value) <= 128
        and value.isprintable()
        and value == value.strip()
    )


def key_type(value):
    if type(value) is int and -(2**63) <= value < 2**63:
        return int
    if isinstance(value, str) and value:
        return str
    raise ValueError("Invalid judgment key")


def number(value):
    return type(value) in (int, float) and math.isfinite(value)


def validate(policy):
    require(
        set(policy) - {"nprobes"}
        == {"config", "split", "key", "k", "min_score", "max_drop", *SIDES, "queries"}
    )
    require(all(label(policy[name]) for name in ("config", "split", "key")))
    require(type(policy["k"]) is int and 1 <= policy["k"] <= 100)
    if "nprobes" in policy:
        require(type(policy["nprobes"]) is int and 1 <= policy["nprobes"] <= 15)
    for name in ("min_score", "max_drop"):
        require(number(policy[name]) and 0 <= policy[name] <= 1)
    require(policy["min_score"] > 0)
    queries = policy["queries"]
    require(isinstance(queries, list) and 1 <= len(queries) <= 32)
    for side in SIDES:
        model = policy[side]
        require(set(model) == {"model", "revision"} and all(map(label, model.values())))
    ids = set()
    kind = None
    for query in queries:
        require(set(query) == {"id", "slice", "relevant", *SIDES})
        require(label(query["slice"]) and label(query["id"]) and query["id"] not in ids)
        ids.add(query["id"])
        relevant = query["relevant"]
        require(isinstance(relevant, list) and 1 <= len(relevant) <= 16384)
        kind = kind or key_type(relevant[0])
        require(
            all(key_type(key) is kind for key in relevant)
            and len(set(relevant)) == len(relevant)
        )
        for side in SIDES:
            vector = query[side]
            require(isinstance(vector, list) and 1 <= len(vector) <= 4096)
            require(len(vector) == len(queries[0][side]) and all(map(number, vector)))
    return kind


def post(session, url, request, side):
    with session.post(
        url, json=request, timeout=35, allow_redirects=False, stream=True
    ) as response:
        if response.status_code != 200:
            raise RetrievalError(
                f"{side} retrieval returned HTTP {response.status_code}"
            )
        raw = bytearray()
        for chunk in response.iter_content(64 << 10):
            raw.extend(chunk)
            require(len(raw) <= 4 << 20)
    return json.loads(raw, object_pairs_hook=unique_fields)


def retrieve(session, url, policy, query, side, pin, kind):
    key = policy["key"]
    selector = {
        "config": policy["config"],
        "split": policy["split"],
        "spec": pin["spec"],
    }
    request = {
        **selector,
        "rev": pin["commit"],
        "query": {**policy[side], "vector": query[side]},
        "k": policy["k"],
        "columns": [key],
        "unique_key": key,
    }
    result = post(session, url, request, side)
    for name, value in {**selector, "commit": pin["commit"], "mode": "exact"}.items():
        require(result[name] == value)
    search = result["search"]
    require(all(search[name] == value for name, value in policy[side].items()))
    require(search["dimension"] == len(query[side]) and key in search["columns"])
    validated = result["unique_key"]
    count = validated["rows"]
    require(validated["column"] == key and type(count) is int and count > 0)
    available = count
    if "nprobes" in policy:
        # Uniqueness is a split-wide invariant. Only score the served ranking.
        del request["unique_key"]
        request["nprobes"] = policy["nprobes"]
        served = post(session, url, request, side)
        for name in ("config", "split", "spec", "commit", "search"):
            require(served[name] == result[name])
        require(served["mode"] == "ivf_flat" and served["indexed_rows"] == count)
        require(served["nprobes"] == policy["nprobes"])
        available = served["candidates"]
        require(type(available) is int and 0 < available <= count)
        result = served
    rows = result["rows"]
    require(isinstance(rows, list) and len(rows) == min(available, policy["k"]))
    return score(rows, count, query, policy, kind, validated["repository"])


def score(rows, count, query, policy, kind, repository):
    key = policy["key"]
    keys = []
    ordinals = set()
    previous_distance = -math.inf
    for hit in rows:
        distance = hit["distance"]
        require(number(distance) and distance >= previous_distance)
        previous_distance = distance
        value = hit["row"][key]
        require(key_type(value) is kind and value not in keys)
        idx = hit["row_idx"]
        require(type(idx) is int and 0 <= idx < count and idx not in ordinals)
        ordinals.add(idx)
        keys.append(value)
    relevant = set(query["relevant"])
    first = next(
        (
            [rank, rows[rank - 1]["row_idx"]]
            for rank, value in enumerate(keys, 1)
            if value in relevant
        ),
        None,
    )
    return repository, ndcg(keys, relevant, policy["k"]), first


def native_policy(policy):
    version = policy.pop("version")
    require(type(version) is int and version == 1)
    field, metric = policy.pop("field"), policy.pop("metric")
    require(label(field) and metric in ("l2", "cosine", "dot"))
    model = {name: policy.pop(name) for name in ("model", "revision")}
    require(not any(side in policy for side in SIDES))
    for side in SIDES:
        policy[side] = model
    for query in policy["queries"]:
        require(set(query) == {"id", "slice", "relevant", "vector"})
        vector = query.pop("vector")
        query.update(base=vector, candidate=vector)
    return field, metric


def native(session, url, policy, query, pins, kind, index):
    field, metric = index
    selector = {name: policy[name] for name in ("config", "split")}
    request = {
        "target": {**selector, "rev": pins["candidate"]["commit"]},
        "base": pins["base"]["commit"],
        "key": policy["key"],
        "field": field,
        "k": policy["k"],
        "vector": query["base"],
    }
    result = post(session, url, request, "native")
    require(all(result[name] == value for name, value in selector.items()))
    hits = []
    for side, name in zip(SIDES, ("base", "head")):
        snapshot = result[name]
        pin = pins[side]
        count = snapshot["rows"]
        require(
            snapshot["commit"] == pin["commit"]
            and type(count) is int
            and 0 < count <= 16384
        )
        ranking = snapshot["ranking"]
        require(ranking["metric"] == metric)
        require(1 <= ranking["probes"] <= min(32, ranking["partitions"]))
        require(0 < ranking["indexed_fragments"] <= ranking["fragments"])
        require(ranking["key_type"] == result["base"]["ranking"]["key_type"])
        require(
            re.fullmatch(
                r"U?Int(8|16|32|64)" if kind is int else r"(Large)?Utf8(View)?",
                ranking["key_type"],
            )
        )
        version = snapshot["table_version"]
        require(re.fullmatch("[1-9][0-9]*", version))
        # The Git tree fixes the local index bytes and table declaration.
        descriptor = {
            **selector,
            "commit": pin["commit"],
            "table_version": version,
            "field": field,
            "metric": metric,
            "key": policy["key"],
            "mode": "ivf_flat",
        }
        spec = hashlib.sha256(
            json.dumps(descriptor, sort_keys=True).encode()
        ).hexdigest()
        require(pin.setdefault("spec", spec) == spec)
        pin["table_version"] = version
        rows = []
        for item in ranking["hits"]:
            value = item["key"]
            require(isinstance(value, str))
            if kind is int:
                require(str(int(value)) == value)
                value = int(value)
            rows.append(
                {
                    "row": {policy["key"]: value},
                    "distance": item["distance"],
                    "row_idx": item["row_idx"],
                }
            )
        require(len(rows) == min(count, policy["k"]))
        hits.append(score(rows, count, query, policy, kind, result["repository"]))
    return hits


def ndcg(keys, relevant, k):
    # Missing relevant documents still count towards the ideal ranking.
    relevant = set(relevant)
    weights = [1 / math.log2(i + 2) for i in range(k)]
    actual = sum(weight for weight, key in zip(weights, keys) if key in relevant)
    return actual / sum(weights[: len(relevant)])


def pin(policy, raw):
    roster = [
        policy["config"],
        policy["split"],
        policy["k"],
        [[q["id"], q["slice"]] for q in policy["queries"]],
    ]
    if "nprobes" in policy:
        roster.append(policy["nprobes"])
    encoded = json.dumps(roster, ensure_ascii=False, separators=(",", ":")).encode()
    result = {
        "policy_sha256": hashlib.sha256(raw).hexdigest(),
        "runner_sha256": hashlib.sha256(
            Path(__file__).read_bytes() + Path(lance_release.__file__).read_bytes()
        ).hexdigest(),
        "roster_sha256": hashlib.sha256(encoded).hexdigest(),
    }
    for name in ("min_score", "max_drop"):
        threshold = round(policy[name] * 1_000_000)
        require(threshold / 1_000_000 == policy[name])
        result[name + "_ppm"] = threshold
    return result


def summarize(scores, policy):
    base, candidate = (
        sum(round(value * 1_000_000) for value in side) for side in zip(*scores)
    )
    passed = candidate >= round(policy["min_score"] * 1_000_000) * len(
        scores
    ) and base - candidate <= round(policy["max_drop"] * 1_000_000) * len(scores)
    return {
        "queries": len(scores),
        "base": base / (len(scores) * 1_000_000),
        "candidate": candidate / (len(scores) * 1_000_000),
        "passed": passed,
    }


def check(args):
    origin = urlsplit(args.server)
    require(
        origin.hostname
        and origin.username is None
        and not origin.query
        and not origin.fragment
    )
    require(
        origin.path in ("", "/")
        and (
            origin.scheme == "https"
            or (origin.scheme == "http" and origin.hostname in ("127.0.0.1", "::1"))
        )
    )
    require(re.fullmatch(r"[\w-][\w.-]*/[\w-][\w.-]*", args.repository, re.ASCII))
    pins = {}
    for side in SIDES:
        commit = lance_release.oid(getattr(args, side))
        pins[side] = {"commit": commit}
    metadata = {}
    index = None
    if args.native_git:
        require(not args.policy and not args.base_spec and not args.candidate_spec)
        raw = lance_release.suite(args.native_git, args.base, args.candidate)
        if args.release:
            metadata["release"] = lance_release.verify(
                args.native_git, args.base, args.candidate
            )
    else:
        require(args.policy and not args.release)
        for side in SIDES:
            spec = getattr(args, side + "_spec")
            require(re.fullmatch("[a-f0-9]{64}", spec))
            pins[side]["spec"] = spec
        with args.policy.open("rb") as source:
            raw = source.read(lance_release.MAX_POLICY + 1)
    require(len(raw) <= lance_release.MAX_POLICY)
    digest = hashlib.sha256(raw).hexdigest()
    if args.confirm:
        require(digest == os.environ["CRAB_RETRIEVAL_POLICY_SHA256"])
    policy = json.loads(raw, object_pairs_hook=unique_fields)
    if args.native_git:
        require("nprobes" not in policy)
        index = native_policy(policy)
        metadata["index"] = {"field": index[0], "metric": index[1], "mode": "ivf_flat"}
    if "nprobes" in policy:
        metadata["nprobes"] = policy["nprobes"]
    kind = validate(policy)
    binding = pin(policy, raw)
    route = "lance/nearest" if index else "retrieve"
    url = f"{args.server.rstrip('/')}/api/repos/{args.repository}/datasets/{route}"
    scores = []
    slices = {}
    regressed = []
    judgments = []
    repository = None
    with requests.Session() as session:
        token = os.environ["CRAB_READ_TOKEN"]
        require(token)
        session.auth = ("crab", token)
        for query in policy["queries"]:
            hits = (
                native(session, url, policy, query, pins, kind, index)
                if index
                else [
                    retrieve(session, url, policy, query, side, pins[side], kind)
                    for side in SIDES
                ]
            )
            repository = repository or hits[0][0]
            require(repository and all(hit[0] == repository for hit in hits))
            pair = [hit[1] for hit in hits]
            judgments.append(
                {
                    "id": query["id"],
                    "slice": query["slice"],
                    "scores": [round(score * 1_000_000) for score in pair],
                    "hits": [hit[2] for hit in hits],
                }
            )
            scores.append(pair)
            slices.setdefault(query["slice"], []).append(pair)
            if pair[1] < pair[0]:
                regressed.append(query["id"])
    overall = summarize(scores, policy)
    groups = {name: summarize(group, policy) for name, group in slices.items()}
    return {
        "repository": args.repository,
        "repository_id": repository,
        "config": policy["config"],
        "split": policy["split"],
        "k": policy["k"],
        "queries": judgments,
        **metadata,
        "runner_sha256": binding["runner_sha256"],
        **{side: {**pins[side], **policy[side]} for side in SIDES},
        "policy_sha256": binding["policy_sha256"],
        "metric": f"binary_ndcg@{policy['k']}",
        "min_score": policy["min_score"],
        "max_drop": policy["max_drop"],
        "overall": overall,
        "slices": groups,
        "regressed_queries": regressed,
        "passed": overall["passed"]
        and all(group["passed"] for group in groups.values()),
    }


def confirm(args, report):
    import crab_ci

    # A run token authorizes one connection. Bind read results to that run's
    # repository UUID even if the name was recycled between the two requests.
    url = urlsplit(crab_ci.run_url("confirm"))
    require(url.path.split("/")[3] == report["repository_id"])
    require(args.candidate == crab_ci.sha("HEAD"))
    if os.environ["CRAB_BASE_SHA"]:
        require(args.base == crab_ci.sha("BASE"))
    else:
        # A synthetic queue candidate has no base in the provider event.
        # Require a baseline pinned independently by the control job.
        require(args.base == os.environ["CRAB_RETRIEVAL_QUEUE_BASE"])
    require(report["policy_sha256"] == os.environ["CRAB_RETRIEVAL_POLICY_SHA256"])
    evidence = {
        "repository": report["repository_id"],
        "base": args.base,
        "candidate": args.candidate,
        "base_spec": report["base"]["spec"],
        "candidate_spec": report["candidate"]["spec"],
        "report_sha256": hashlib.sha256(
            json.dumps(report, sort_keys=True).encode()
        ).hexdigest(),
        **{
            name: report[name]
            for name in (
                "config",
                "split",
                "k",
                "policy_sha256",
                "runner_sha256",
                "passed",
                "queries",
            )
        },
    }
    if "nprobes" in report:
        evidence["nprobes"] = report["nprobes"]
    if args.release:
        evidence["release"] = report["release"]
    document = {
        "sha": args.candidate,
        "results": [
            {
                "provider": "retrieval_release" if args.release else "retrieval",
                "state": "success" if report["passed"] else "failure",
                "retrieval": evidence,
            }
        ],
    }
    require(len(json.dumps(document, ensure_ascii=False).encode()) <= 4096)
    crab_ci.post("confirm", "CRAB_CI_TOKEN", document, "retrieval evidence")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--print-pin", action="store_true")
    for name in (
        "server",
        "repository",
        "base",
        "candidate",
    ):
        parser.add_argument("--" + name, required="--print-pin" not in sys.argv)
    parser.add_argument(
        "--confirm",
        action="store_true",
        help="Attest to the current trusted Crab CI run",
    )
    parser.add_argument("--base-spec")
    parser.add_argument("--candidate-spec")
    parser.add_argument(
        "--native-git",
        type=Path,
        help="Read .crab/retrieval.json from pinned Git objects and evaluate the native index",
    )
    parser.add_argument(
        "--release",
        action="store_true",
        help="Require a verified one-commit release proposal",
    )
    parser.add_argument("policy", type=Path, nargs="?")
    args = parser.parse_args()
    try:
        if args.print_pin:
            require(not args.confirm)
            with args.policy.open("rb") as source:
                raw = source.read(lance_release.MAX_POLICY + 1)
            require(len(raw) <= lance_release.MAX_POLICY)
            policy = json.loads(raw, object_pairs_hook=unique_fields)
            if "version" in policy:
                native_policy(policy)
            validate(policy)
            print(json.dumps(pin(policy, raw), sort_keys=True))
            return 0
        if args.confirm:
            require(args.server.rstrip("/") == os.environ["CRAB_ORIGIN"].rstrip("/"))
        report = check(args)
        if args.confirm:
            confirm(args, report)
    except RetrievalError as error:
        print(error, file=sys.stderr)
        return 1
    except (
        IndexError,
        subprocess.SubprocessError,
        KeyError,
        TypeError,
        ValueError,
        AttributeError,
        OverflowError,
        OSError,
        RecursionError,
    ):
        # Transport and parsing exceptions can include credentials, queries or private rows.
        print(
            "Retrieval check incomplete. Check policy, credentials and pinned responses.",
            file=sys.stderr,
        )
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0 if report["passed"] else 2


if __name__ == "__main__":
    sys.exit(main())
