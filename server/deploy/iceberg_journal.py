"""One durable, outstanding Crab REST commit per independent producer."""

import sqlite3
import time
from contextlib import closing, contextmanager
from copy import copy
from pathlib import Path
from typing import NamedTuple
from urllib.parse import urlsplit
from uuid import UUID, uuid4

from pyiceberg.catalog.rest import Endpoints, RestCatalog
from pyiceberg.exceptions import CommitFailedException, CommitStateUnknownException
from pyiceberg.table import Table


def new_request_id() -> UUID:
    # The pinned Python 3.12 client predates uuid.uuid7.
    bits = (time.time_ns() // 1_000_000) << 80 | 7 << 76 | 2 << 62
    return UUID(int=bits | (uuid4().int & ((1 << 62) - 1)))


def _target(table: Table):
    catalog = table.catalog
    if not isinstance(catalog, RestCatalog) or not catalog.properties.get("warehouse"):
        raise ValueError("Append recovery requires a Crab REST warehouse")
    url = catalog.url(Endpoints.update_table, **catalog._split_identifier_for_path(table.name()))
    # The prefix in the signed path binds the repository UUID and Git ref.
    binding = (catalog.properties["warehouse"], str(table.metadata.table_uuid), urlsplit(url).path)
    return url, binding


class Proposal(NamedTuple):
    batch: str
    key: str
    body: bytes | None
    snapshot: int | None


class AppendJournal:
    def __init__(self, path: Path, table: Table):
        self.rejected_batch: str | None = None
        self.path = Path(path).absolute()
        _, self.binding = _target(table)
        if not self.path.exists():
            self.path.touch(mode=0o600, exist_ok=True)
        with self._open() as db:
            db.execute("""CREATE TABLE IF NOT EXISTS proposal (
                slot INTEGER PRIMARY KEY CHECK(slot = 1), warehouse TEXT, uuid TEXT, path TEXT,
                batch TEXT, request TEXT, body BLOB, snapshot INTEGER,
                CHECK ((body IS NULL) != (snapshot IS NULL)))""")

    @contextmanager
    def _open(self):
        with closing(sqlite3.connect(self.path)) as db:
            db.execute("PRAGMA synchronous = FULL")
            with db:
                yield db

    def latest(self) -> Proposal | None:
        with self._open() as db:
            row = db.execute("SELECT warehouse, uuid, path, batch, request, body, snapshot FROM proposal").fetchone()
        if row and row[:3] != self.binding:
            raise ValueError("Pending append belongs to another repository, branch or table")
        return Proposal(*row[3:]) if row else None

    def confirm(self, batch: str, snapshot: int):
        # Keep the receipt through a crash between clearing the fence and
        # returning the result to the producer. Discard the request body.
        with self._open() as db:
            result = db.execute("UPDATE proposal SET body = NULL, snapshot = ? WHERE batch = ?", (snapshot, batch))
            if result.rowcount != 1:
                raise RuntimeError("Append journal changed during confirmation")

    def target(self, table: Table) -> str:
        url, binding = _target(table)
        if binding != self.binding:
            raise ValueError("Handoff changed the REST commit target")
        return url

    def _send(self, session, url, batch, key, body):
        # Leave a minute for transport inside Crab's advertised PT30M lifetime.
        age = time.time_ns() // 1_000_000 - (UUID(key).int >> 80)
        if not 0 <= age < 29 * 60_000:
            raise RuntimeError(f"Outside safe replay window for crab.append-id={batch}")
        response = session.post(
            url, data=body, headers={"Idempotency-Key": key}, timeout=(5, 60), allow_redirects=False,
        )
        if response.status_code == 409:
            if response.json()["error"]["type"] != "CommitFailedException":
                raise CommitStateUnknownException("Unexpected response to append")
            # Only a definite rejection permits PyIceberg to rebuild a new
            # proposal with new manifest bytes and a different request key.
            with self._open() as db:
                deleted = db.execute("DELETE FROM proposal WHERE batch = ? AND request = ?", (batch, key))
                if deleted.rowcount != 1:
                    raise RuntimeError("Append journal changed during rejection")
            self.rejected_batch = batch
        return response

    def replay(self, table: Table, batch: str):
        saved = self.latest()
        if not saved or saved.batch != batch or saved.body is None:
            raise RuntimeError("Pending append changed during recovery")
        url = self.target(table)
        response = self._send(table.catalog._session, url, batch, saved.key, saved.body)
        if response.status_code == 409:
            raise CommitFailedException("Crab rejected the original append")
        response.raise_for_status()
        if response.status_code != 200:
            raise CommitStateUnknownException("Unexpected append replay response")

    @contextmanager
    def capture(self, table: Table, batch: str, *, holding_turn: bool):
        # PyIceberg 0.12 serializes each proposal inside commit_table. Intercept
        # only this handle's POST so other users of the catalog never inherit
        # the key. Persist the exact bytes before the signed session sends them.
        original = table.catalog
        url = self.target(table)

        def submit(target, *, data, headers):
            if target != url or not isinstance(data, bytes):
                raise ValueError("Unexpected PyIceberg commit request")
            key = str(new_request_id())
            # PyIceberg can submit a new proposal for the same batch. An earlier
            # rejection says nothing about a lost reply to the replacement.
            self.rejected_batch = None
            with self._open() as db:
                db.execute("DELETE FROM proposal WHERE snapshot IS NOT NULL")
                db.execute("INSERT INTO proposal VALUES (1, ?, ?, ?, ?, ?, ?, NULL)", (*self.binding, batch, key, data))
            # Sign with the original session. Never persist authentication headers.
            response = self._send(original._session, url, batch, key, data)
            # During handoff, the new owner may grant a turn before the old
            # publication lease expires. Keep our place briefly so the next
            # producer cannot make this proposal stale while admission recovers.
            for delay in (1, 2):
                if (not holding_turn or response.status_code != 503
                        or response.headers.get("Retry-After") != "1"):
                    break
                time.sleep(delay)
                response = self._send(original._session, url, batch, key, data)
            return response

        local = copy(original)
        local._session = copy(original._session)
        local._session.headers = original._session.headers.copy()
        local._session.post = submit
        table.catalog = local
        try:
            yield
        finally:
            table.catalog = original
