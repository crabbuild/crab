#!/usr/bin/env python3
"""Check one repository's Agent drain on each supplied private listener."""

import argparse
import http.client
import json
import ssl
import uuid
from urllib.parse import quote, urlsplit


PENDING = (
    "sessions", "starting", "publishing", "source_pins", "private_histories",
    "occupied_slots", "open_reservations_microusd",
)


def inspect(snapshot, repository, epoch, version):
    if (not isinstance(snapshot, dict) or snapshot.get("repository") != str(repository)
            or type(snapshot.get("owner_epoch")) is not int or snapshot["owner_epoch"] != epoch):
        return {"status": "identity_mismatch"}
    state = snapshot.get("admission")
    if state is None:
        return {"status": "unprepared"}
    fields = (*PENDING, "version", "spend_epoch", "debited_microusd")
    if (not isinstance(state, dict)
            or any(type(state.get(k)) is not int or state[k] < 0 for k in fields)
            or type(state.get("draining")) is not bool):
        return {"status": "invalid_report"}
    if state["spend_epoch"] != epoch:
        return {"status": "spend_epoch_mismatch"}
    if state["version"] != version or not state["draining"]:
        return {"status": "drain_changed", "version": state["version"], "draining": state["draining"]}
    # Retirement removes a hold without refunding an uncertain provider debit.
    # Compare cumulative debits across peers, but never demand a zero balance.
    pending = {k: state[k] for k in PENDING if state[k]}
    return {"status": "pending" if pending else "empty", "pending": pending,
            "debited_microusd": state["debited_microusd"]}


def read(peer, context, path):
    connection = http.client.HTTPSConnection(peer, context=context, timeout=30)
    try:
        connection.request("GET", path, headers={"Cache-Control": "no-cache"})
        response = connection.getresponse()
        if response.status != 200:
            raise http.client.HTTPException()
        data = response.read(8193)
        if len(data) > 8192:
            raise ValueError("Oversized admission report")
        return json.loads(data)
    finally:
        connection.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", metavar="OWNER/NAME")
    parser.add_argument("--repository", type=uuid.UUID, required=True)
    parser.add_argument("--owner-epoch", type=int, required=True)
    parser.add_argument("--version", type=int, required=True, help="Drain version after closing admission")
    parser.add_argument("--peer", action="append", required=True, metavar="HOST:PORT")
    parser.add_argument("--ca", required=True)
    parser.add_argument("--cert", required=True)
    parser.add_argument("--key", required=True)
    args = parser.parse_args()
    parts = args.name.split("/")
    if len(parts) != 2 or any(p in ("", ".", "..") for p in parts):
        parser.error("Expected OWNER/NAME")
    path = "/internal/repositories/" + "/".join(map(quote, parts)) + "/agent-admission"
    peers = set()
    for peer in args.peer:
        try:
            address = urlsplit("//" + peer)
            key = (address.hostname, address.port)
        except ValueError:
            parser.error("Expected HOST:PORT")
        if (not all(key) or address.netloc != peer or address.username is not None or key in peers):
            parser.error("Use a distinct HOST:PORT for each peer")
        peers.add(key)

    context = ssl.create_default_context(cafile=args.ca)
    context.load_cert_chain(args.cert, args.key)
    results = {}
    for peer in args.peer:
        try:
            snapshot = read(peer, context, path)
            results[peer] = inspect(snapshot, args.repository, args.owner_epoch, args.version)
        except (http.client.HTTPException, OSError, ValueError):
            # Never echo a proxy error body or private response into automation logs.
            results[peer] = {"status": "unavailable"}
    empty = (all(row["status"] == "empty" for row in results.values())
             and len({row["debited_microusd"] for row in results.values()}) == 1)
    print(json.dumps({"repository": str(args.repository), "owner_epoch": args.owner_epoch,
                      "version": args.version, "queue_drained": empty, "peers": results}))
    return 0 if empty else 1


if __name__ == "__main__":
    raise SystemExit(main())
