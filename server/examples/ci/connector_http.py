"""HTTP v1 transport for independently deployed Crab CI providers."""

from hmac import compare_digest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from uuid import UUID


RUNS = "/v1/runs"
INPUTS = {"CRAB_RUN_URL", "CRAB_HEAD_SHA", "CRAB_BASE_SHA", "CRAB_REVIEW"}


class ProviderError(Exception):
    """A known refusal or temporary failure that can be reported to Crab."""

    def __init__(self, status):
        if not 400 <= status <= 599 or status == 404:
            raise ValueError("Use a provider error status or return None for a missing run")
        super().__init__(status)
        self.status = status


class Connector(ThreadingHTTPServer):
    def __init__(self, options, provider):
        self.job = options.job
        self.revision = options.revision
        self.token = options.token_file.read_bytes().strip()
        if not self.token or not all(33 <= byte <= 126 for byte in self.token):
            raise ValueError("Connector token must contain visible ASCII characters")
        if not all(callable(getattr(provider, name, None)) for name in ("start", "find")):
            raise ValueError("Provider must implement start and find")
        self.provider = provider
        super().__init__(("127.0.0.1", options.port), Handler)


class Handler(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(10)
        super().setup()

    def authorized(self):
        header = self.headers.get("Authorization", "").encode("latin1")
        if compare_digest(header, b"Bearer " + self.server.token):
            return True
        self.reply(401)
        return False

    def reply(self, status, body=b""):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if not self.authorized():
            return
        if self.path != RUNS:
            return self.reply(404)
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 8192:
                return self.reply(400)
            request = json.loads(self.rfile.read(size))
            dispatch = str(UUID(request["dispatch_id"]))
            inputs = request["inputs"]
            if not isinstance(inputs, dict) or set(inputs) != INPUTS or not all(
                isinstance(value, str) and len(value) <= 2048 and "\0" not in value
                for value in inputs.values()
            ):
                return self.reply(400)
            if (request["job"], request["revision"]) != (self.server.job, self.server.revision):
                return self.reply(422)
        except (ValueError, TypeError, KeyError, AttributeError):
            return self.reply(400)
        self.observe(dispatch, inputs)

    def do_GET(self):
        if not self.authorized():
            return
        prefix = f"{RUNS}/"
        if not self.path.startswith(prefix):
            return self.reply(404)
        try:
            dispatch = str(UUID(self.path[len(prefix):]))
        except ValueError:
            return self.reply(404)
        self.observe(dispatch)

    def observe(self, dispatch, inputs=None):
        server = self.server
        try:
            if inputs is None:
                run = server.provider.find(dispatch)
                if run is None:
                    return self.reply(404)
            else:
                run = server.provider.start(dispatch, server.job, server.revision, inputs)
            # A shared provider may know other bindings. Never relabel a run
            # returned by its API with the identity of the incoming request.
            if (run["dispatch_id"], run["job"], run["revision"]) != (
                dispatch, server.job, server.revision
            ):
                return self.reply(404 if inputs is None else 502)
            body = json.dumps(run, allow_nan=False).encode()
        except ProviderError as error:
            return self.reply(error.status)
        except Exception:
            # An upstream timeout can follow a successful submission. Keep
            # the result ambiguous so Crab recovers through dispatch lookup.
            self.log_error("Provider did not return a run")
            return self.reply(503)
        self.reply(200, body)
