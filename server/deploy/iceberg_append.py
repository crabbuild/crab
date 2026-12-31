"""Coordinate PyIceberg appends locally or through the Crab repository owner."""

import logging
import random
import time
from collections.abc import Callable
from contextlib import contextmanager, nullcontext
from pathlib import Path
from threading import Lock
from typing import TypeVar
from uuid import UUID, uuid4

import pyarrow as pa
from pyiceberg.catalog.rest import Endpoints, RestCatalog
from pyiceberg.exceptions import (
    CommitFailedException, CommitStateUnknownException, ServerError, ServiceUnavailableError, ValidationException,
)
from pyiceberg.table import Table, TableProperties
from pyiceberg.table.snapshots import Snapshot
from pyiceberg.utils.properties import property_as_int
from requests.exceptions import ChunkedEncodingError, ConnectionError, HTTPError, RequestException, Timeout

from iceberg_journal import AppendJournal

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


class _Turn:
    """One producer's advisory grant, independent of its publication journal."""

    def __init__(self):
        self.request = uuid4()
        self.held: UUID | None = None

    @staticmethod
    def _route(table: Table):
        # PyIceberg 0.12 has no public custom-route API. Reuse its signed
        # session and path encoding so forwarded requests keep the catalog Host.
        catalog = table.catalog
        if not isinstance(catalog, RestCatalog):
            raise TypeError("Server coordination requires the Crab REST catalog")
        path = catalog.url(Endpoints.load_table, **catalog._split_identifier_for_path(table.name()))
        return catalog._session, f"{path}/append-turns"

    def release(self, table: Table):
        if self.held is None:
            return
        session, url = self._route(table)
        try:
            reply = session.delete(f"{url}/{self.held}", timeout=10, allow_redirects=False)
            reply.raise_for_status()
            self.held = None
        except RequestException:
            # Release cannot change a committed batch into a write retry.
            logging.getLogger(__name__).warning("Append turn release unconfirmed, awaiting expiry")

    @contextmanager
    def acquire(self, table: Table):
        session, url = self._route(table)
        response = session.post(url, headers={"X-Crab-Append-Request": str(self.request)},
                                timeout=(10, 135), allow_redirects=False)
        response.raise_for_status()
        self.held = UUID(response.json()["turn"])
        # Replay the same nonce only until the grant reaches this producer.
        # A restaged upload must never reuse a turn being released.
        self.request = uuid4()
        try:
            table.refresh()
            yield
        finally:
            self.release(table)


class TableAppender:
    """Serialize prepared Arrow batches on one exclusively owned table handle."""

    def __init__(self, table: Table, *, server_coordinated: bool = False, journal: Path | None = None):
        self._server_coordinated = server_coordinated
        self._table = table
        self._lock = Lock()
        self._journal = AppendJournal(journal, table) if journal is not None else None
        saved = self._journal.latest() if self._journal else None
        self._pending: str | None = saved.batch if saved and saved.snapshot is None else None

    @property
    def pending_id(self) -> str | None:
        """Snapshot property to investigate after an unconfirmed write."""
        return self._pending

    @property
    def last_confirmed(self) -> int | None:
        """Receipt for the latest journaled submission, if confirmed."""
        saved = self._journal.latest() if self._journal else None
        return saved.snapshot if saved else None

    def recover(self) -> int | None:
        """Resolve a prior submission on a healthy table handle, including after restart."""
        with self._lock:
            if self._pending is None:
                return None
            self._table.refresh()
            return self._resolve()

    def _resolve(self) -> int:
        snapshot = self._confirmed()
        if not snapshot and self._journal:
            try:
                self._journal.replay(self._table, self._pending)
            except CommitFailedException:
                self._pending = None
                raise
            # A stored success proves publication, but a later rollback can
            # remove the batch from this branch. Only confirm retained ancestry.
            self._table.refresh()
            snapshot = self._confirmed()
        if snapshot is None:
            raise CommitStateUnknownException(f"Unconfirmed crab.append-id={self._pending}")
        return self._finish(snapshot)

    def _finish(self, snapshot: Snapshot) -> int:
        if self._journal:
            self._journal.confirm(self._pending, snapshot.snapshot_id)
        self._pending = None
        return snapshot.snapshot_id

    def append(self, batch: pa.Table, *, reconnect: Callable[[], Table] | None = None) -> int:
        """Commit one nonempty batch and return its confirmed snapshot ID."""
        if not batch.num_rows:
            raise ValueError("Prepare a nonempty batch before appending")
        with self._lock:
            if self._pending:
                raise RuntimeError(f"Check snapshot history for crab.append-id={self._pending} before resuming")

            turn = _Turn() if self._server_coordinated else None

            def write():
                with turn.acquire(self._table) if turn else nullcontext():
                    return self._commit(batch, reconnect is not None)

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
                if self._journal:
                    self._journal.target(fresh)
                if turn:
                    turn.release(fresh)
                return fresh

            def attempt():
                nonlocal first, restaged
                if not first:
                    self._table = reconnect_checked()
                first = False
                if self._pending is not None:
                    try:
                        return self._resolve()
                    except CommitFailedException:
                        # Only an exact replay with a saved rejection clears
                        # the fence. A live producer still owns the Arrow batch
                        # and can reacquire a turn on the new parent once.
                        retries = property_as_int(
                            self._table.metadata.properties,
                            TableProperties.COMMIT_NUM_RETRIES, TableProperties.COMMIT_NUM_RETRIES_DEFAULT,
                        )
                        if self._pending is not None or restaged or retries <= 0:
                            raise
                        restaged = True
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

    def _commit(self, batch: pa.Table, can_reconnect: bool) -> int:
        # A transaction stages files without publishing. A failed upload can
        # be restaged, but once submission starts only its receipt can resolve it.
        batch_id = str(uuid4())
        transaction = self._table.transaction()
        transaction.append(batch, snapshot_properties={"crab.append-id": batch_id})
        self._pending = batch_id
        try:
            capture = self._journal.capture(
                self._table, batch_id, holding_turn=self._server_coordinated,
            ) if self._journal else nullcontext()
            with capture:
                transaction.commit_transaction()
        except (CommitFailedException, ValidationException) as rejected:
            # PyIceberg guarantees that these rejections did not publish.
            self._pending = None
            try:
                self._table.refresh()
            except (RequestException, ServerError, ServiceUnavailableError) as error:
                # A failed refresh cannot grant a retry after the configured
                # conflict budget has already run out.
                raise rejected from error
            raise
        except (CommitStateUnknownException, ConnectionError, Timeout, ChunkedEncodingError):
            # Reopen on the survivor instead of waiting on a second request
            # to the same failed endpoint.
            if can_reconnect:
                raise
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
        finally:
            # PyIceberg refreshes between proposals. If that read loses the
            # owner, the last rejected request has already left the journal.
            if self._journal and self._journal.rejected_batch == batch_id:
                self._pending = None
        return self._finish(snapshot)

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
