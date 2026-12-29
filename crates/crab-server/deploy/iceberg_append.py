"""Coordinate PyIceberg appends locally or through the Crab repository owner."""

import logging
import random
import time
from collections.abc import Callable
from contextlib import contextmanager, nullcontext
from threading import Lock
from typing import TypeVar
from uuid import UUID, uuid4

import pyarrow as pa
from pyiceberg.catalog.rest import Endpoints, RestCatalog
from pyiceberg.exceptions import (
    CommitFailedException, CommitStateUnknownException, ServerError, ServiceUnavailableError, ValidationException,
)
from pyiceberg.table import Table
from pyiceberg.table.snapshots import Snapshot
from requests.exceptions import ChunkedEncodingError, ConnectionError, HTTPError, RequestException, Timeout

T = TypeVar("T")


def during_handoff(operation: Callable[[], T]) -> T:
    """Retry a repeatable operation across transient outages. Never wrap an unguarded write."""
    for delay in (0.5, 1, 2, 4, 8, 8, 8, None):
        try:
            return operation()
        except (ConnectionError, Timeout, ChunkedEncodingError, HTTPError, ServiceUnavailableError,
                ServerError, CommitStateUnknownException) as error:
            if isinstance(error, HTTPError) and (error.response is None or error.response.status_code < 500):
                raise
            if delay is None:
                raise
            time.sleep(random.uniform(delay / 2, delay))


@contextmanager
def _server_turn(table: Table):
    # PyIceberg 0.12 has no public custom-route API. Reuse its signed
    # session and path encoding so forwarded requests keep the catalog Host.
    catalog = table.catalog
    if not isinstance(catalog, RestCatalog):
        raise TypeError("Server coordination requires the Crab REST catalog")
    path = catalog.url(Endpoints.load_table, **catalog._split_identifier_for_path(table.name()))
    url = f"{path}/append-turns"
    response = catalog._session.post(url, timeout=(10, 135), allow_redirects=False)
    response.raise_for_status()
    turn = UUID(response.json()["turn"])
    try:
        table.refresh()
        yield
    finally:
        # Losing a release reply must never turn a committed batch into
        # a retry. The owner expires abandoned turns without client polling.
        try:
            reply = catalog._session.delete(f"{url}/{turn}", timeout=10, allow_redirects=False)
            reply.raise_for_status()
        except RequestException:
            logging.getLogger(__name__).warning("Append turn release unconfirmed, awaiting expiry")


class TableAppender:
    """Serialize prepared Arrow batches on one exclusively owned table handle."""

    def __init__(self, table: Table, *, server_coordinated: bool = False):
        self._server_coordinated = server_coordinated
        self._table = table
        self._lock = Lock()
        self._pending: str | None = None

    @property
    def pending_id(self) -> str | None:
        """Snapshot property to investigate after an unconfirmed write."""
        return self._pending

    def append(self, batch: pa.Table, *, reconnect: Callable[[], Table] | None = None) -> int:
        """Commit one nonempty batch and return its confirmed snapshot ID."""
        if not batch.num_rows:
            raise ValueError("Prepare a nonempty batch before appending")
        with self._lock:
            if self._pending:
                raise RuntimeError(f"Check snapshot history for crab.append-id={self._pending} before resuming")

            def write():
                with _server_turn(self._table) if self._server_coordinated else nullcontext():
                    return self._commit(batch)

            if reconnect is None:
                return write()
            first = True
            restaged = False

            def reconnect_checked():
                fresh = reconnect()
                warehouse = self._table.catalog.properties.get("warehouse")
                if (not warehouse or warehouse != fresh.catalog.properties.get("warehouse")
                        or fresh.name() != self._table.name()
                        or fresh.metadata.table_uuid != self._table.metadata.table_uuid):
                    raise ValueError("Handoff changed the warehouse, branch or table")
                return fresh

            def attempt():
                nonlocal first, restaged
                if not first:
                    self._table = reconnect_checked()
                first = False
                if self._pending is not None:
                    snapshot = self._confirmed()
                    if snapshot is None:
                        raise CommitStateUnknownException(f"Unconfirmed crab.append-id={self._pending}")
                    self._pending = None
                    return snapshot.snapshot_id
                try:
                    return write()
                except OSError as error:
                    # Arrow may omit the HTTP status. Allow one fresh session
                    # before submission, even if the surviving gateway keeps
                    # its address while the repository owner changes.
                    if type(error) is not OSError or self._pending is not None or restaged:
                        raise
                    fresh = reconnect_checked()
                    if fresh.catalog is self._table.catalog:
                        raise
                    restaged = True
                    self._table = fresh
                    return write()

            return during_handoff(attempt)

    def _commit(self, batch: pa.Table) -> int:
        # A transaction stages files without publishing. A failed upload can
        # be restaged, but once submission starts only its receipt can resolve it.
        batch_id = str(uuid4())
        transaction = self._table.transaction()
        transaction.append(batch, snapshot_properties={"crab.append-id": batch_id})
        self._pending = batch_id
        try:
            transaction.commit_transaction()
        except (CommitFailedException, ValidationException):
            # PyIceberg guarantees that these rejections did not publish.
            # Refresh the stale parent before accepting another batch.
            self._table.refresh()
            self._pending = None
            raise
        except (CommitStateUnknownException, ConnectionError, Timeout, ChunkedEncodingError):
            # A lost reply may hide a successful commit. Only acknowledge our
            # own snapshot on this branch. Never retransmit uncertain rows.
            self._table.refresh()
            snapshot = self._confirmed()
            if snapshot is None:
                raise
        else:
            snapshot = self._confirmed()
            if snapshot is None:
                raise RuntimeError(f"Could not confirm crab.append-id={self._pending} in snapshot history")
        self._pending = None
        return snapshot.snapshot_id

    def _confirmed(self) -> Snapshot | None:
        snapshot = self._table.current_snapshot()
        history = None
        while snapshot:
            if snapshot.summary and snapshot.summary.get("crab.append-id") == self._pending:
                return snapshot
            # A concurrent append can advance the head before refresh. Follow only
            # retained parents so a rollback or another branch cannot confirm us.
            if snapshot.parent_snapshot_id is None:
                break
            if history is None:
                history = {item.snapshot_id: item for item in self._table.snapshots()}
            snapshot = history.pop(snapshot.parent_snapshot_id, None)
        return None
