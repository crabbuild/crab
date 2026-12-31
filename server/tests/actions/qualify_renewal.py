"""Exercise ambiguous conditional Cellar lease writes on a dedicated loopback RustFS endpoint."""

from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import re
import threading


class Renewal:
    def __init__(self, port):
        self.port = port
        self.armed = threading.Event()
        self.captured = threading.Event()
        self.replacement = None
        self.lock = threading.Lock()
        self.pending = None
        self.drop_reply = threading.Event()
        self.committed = None
        self.read_back = False
        self.renewed = threading.Event()

    def interrupt(self):
        self.armed.set()
        if not self.captured.wait(30):
            raise TimeoutError("no conditional node lease renewal")
        print("Delayed node lease renewal", flush=True)

    def hold(self, path, headers, body):
        if not self.armed.is_set() or not re.search(r"/nodes/crab-[0-9a-f]{64}\.json$", path):
            return False
        generation = json.loads(body)["generation"]
        if not generation or not headers.get("If-Match"):
            return False
        with self.lock:
            if self.pending is None:
                # Retain the original signed request in memory only. Let the old
                # process lose its connection and suppress its renewal retries.
                self.pending = (path, headers, body, generation)
                self.captured.set()
            return path == self.pending[0] and generation == self.pending[3]

    def suppress_reply(self, request, body, response, data):
        if response.status != 200 or not self.captured.is_set() or self.renewed.is_set():
            return False
        path, headers, _, generation = self.pending
        if request.path != path:
            return False
        with self.lock:
            if request.command == "GET" and self.committed and data == self.committed[0]:
                self.read_back = True
            if request.command != "PUT":
                return False
            writer = json.loads(body)["generation"]
            match = request.headers.get("If-Match")
            if writer != generation and match == headers["If-Match"]:
                self.replacement = writer
            if not self.drop_reply.is_set() or not match or writer != self.replacement:
                return False
            # A lost success is safe only if the writer reads the committed
            # record and advances that exact version in its own generation.
            if self.committed is None:
                self.committed = (body, response.getheader("ETag"))
                return True
            if self.read_back and match == self.committed[1]:
                self.renewed.set()
        return False

    def lose_reply(self):
        self.drop_reply.set()
        if not self.renewed.wait(30):
            raise TimeoutError("no readback and renewal after lost lease reply")
        print("Confirmed readback and renewal after lost response", flush=True)

    def deliver(self):
        if not self.replacement:
            raise AssertionError("replacement did not acquire the same lease version")
        path, headers, body, _ = self.pending
        connection = HTTPConnection("127.0.0.1", self.port, timeout=15)
        try:
            connection.request("PUT", path, body, dict(headers))
            status = connection.getresponse().status
            assert status == 412, f"late renewal returned HTTP {status}"
        finally:
            connection.close()
        print("RustFS rejected delayed node renewal after replacement (HTTP 412)", flush=True)


class Forward(BaseHTTPRequestHandler):
    timeout = 30

    def log_message(self, *_):
        pass

    def forward(self):
        renewal = self.server.renewal
        if self.headers.get("Transfer-Encoding"):
            self.send_error(501)
            return
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.command == "PUT" and renewal.hold(self.path, self.headers, body):
            return
        connection = HTTPConnection("127.0.0.1", renewal.port, timeout=30)
        try:
            # Preserve Host and signed headers, including the conditional ETag.
            connection.request(self.command, self.path, body, dict(self.headers))
            response = connection.getresponse()
            data = response.read()
            if renewal.suppress_reply(self, body, response, data):
                return
            self.send_response_only(response.status)
            for key, value in response.getheaders():
                if key.lower() not in ("connection", "transfer-encoding"):
                    self.send_header(key, value)
            self.end_headers()
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError):
            # The old process can exit while other storage replies are in flight.
            pass
        finally:
            connection.close()

    do_GET = do_HEAD = do_PUT = do_DELETE = do_POST = forward


@contextmanager
def faults(endpoint):
    with ThreadingHTTPServer(("127.0.0.1", 0), Forward) as proxy:
        proxy.renewal = Renewal(int(endpoint.rsplit(":", 1)[1]))
        worker = threading.Thread(target=proxy.serve_forever)
        worker.start()
        try:
            yield proxy.renewal, f"http://127.0.0.1:{proxy.server_port}"
        finally:
            proxy.shutdown()
            worker.join()
