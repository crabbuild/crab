"""Local model and private-state assertions for the cold Develop restore drill."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import shlex
from threading import Event, Thread


# The whole file exceeds the argument limit. Escaping its unchanged
# lines seals the workspace read before the next decision.
UNCHANGED = '> "✓"\r\n' * 640
BEFORE = "Release notes\nBlue before maintenance\n" + UNCHANGED
AFTER = "Release notes\nReviewed after maintenance\n" + UNCHANGED
CASE = "api::agents::tests::restore_peer"
# Force the prompt onto a private page before Pi asks the author to continue.
HISTORY = "Private restore history. " * 550


def decision(turn, body, note):
    messages = body["messages"]
    assert messages[1]["content"].startswith(f"Update {note}. " + HISTORY.rstrip())
    assert len(messages) == turn * 2
    tools = {tool["function"]["name"]: tool["function"]["parameters"] for tool in body["tools"]}
    assert "run_command" not in tools
    schema = tools["edit_files"]["properties"]["edits"]["items"]
    assert schema["properties"]["find"] == {"type": "string", "minLength": 1}
    assert "find" not in schema["required"]

    def call(name, **arguments):
        assert name in tools
        function = dict(name=name, arguments=json.dumps(arguments))
        tool = dict(id=f"call_{turn}", type="function", function=function)
        return dict(role="assistant", content=None, tool_calls=[tool])

    if turn == 1:
        return call("read_workspace", path=note)
    result = json.loads(messages[-1]["content"])
    if turn == 2:
        assert result["text"] == BEFORE
        edit = dict(path=note, expected=result["version"], find="Blue before",
                    text="Reviewed after", delete=False)
        return call("edit_files", revision=0, edits=[edit])
    if turn == 3:
        assert result["accepted"] and result["revision"] == 1
        return call("ask_user", question="Keep the revised note?", choices=["Keep", "Discard"])
    if turn == 4:
        assert result == {"answer": "Keep"}
        return call("propose_changes", revision=1, title="Revise the release note",
                    message="Revise note", body="Reviewed after maintenance")
    assert turn == 5
    return dict(role="assistant", content="Ready for review.")


class Model(BaseHTTPRequestHandler):
    timeout = 10

    def log_message(self, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        if (self.path != "/chat/completions" or not 0 < length <= 200000 or
                self.headers.get("Authorization") != "Bearer restore-fixture-only"):
            self.send_error(400)
            return
        self.server.calls += 1
        message = decision(self.server.calls, json.loads(self.rfile.read(length)), self.server.note)
        if self.server.crash and self.server.calls == 3:
            # The edit receipt has entered the next request. Withhold every
            # response byte until the test observes the gateway's socket close.
            self.server.in_flight.set()
            try:
                if self.connection.recv(1):
                    return
            except ConnectionResetError:
                pass
            self.server.disconnected.set()
            return
        finish = "tool_calls" if "tool_calls" in message else "stop"
        data = json.dumps(dict(choices=[dict(message=message, finish_reason=finish)],
                               usage=dict(prompt_tokens=100, completion_tokens=50))).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@contextmanager
def develop_peer(root, test_binary, *, previous=None, crash=False):
    with HTTPServer(("127.0.0.1", 0), Model) as server:
        server.calls = 0
        server.crash = crash
        server.in_flight = Event()
        server.disconnected = Event()
        # The hosted fixture invokes --config PATH serve. Keep the CLI for all
        # setup commands and only substitute the test peer while enabled.
        def launcher(name, executable):
            path = root / name
            path.write_text(f'''#!/bin/sh
set -eu
[ "$1" = --config ] && [ "$3" = serve ] || exit 2
export CRAB_RESTORE_CONFIG="$2" CRAB_RESTORE_MODEL_PORT={server.server_port} RUST_MIN_STACK=8388608
cd {shlex.quote(str(Path(__file__).resolve().parents[1]))}
exec {shlex.quote(str(executable))} --exact {CASE} --ignored --nocapture --test-threads=1
''')
            path.chmod(0o700)
            return path

        # Both builds must use the same loopback endpoint and call counter.
        # Changing either could mask a duplicate decision during recovery.
        current = launcher("serve-test", test_binary)
        initial = launcher("serve-previous", previous) if previous else current
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield initial, current, server
        finally:
            server.shutdown()
            thread.join()


def checkpoint(browser, path, calls, note):
    detail = browser.request(path)
    events = []
    pages = []
    while len(events) < detail["revision"]:
        page = browser.request(f"{path}/events?after={len(events)}")
        assert page["events"] and page["last_seq"] == detail["revision"]
        for event in page["events"]:
            assert event["seq"] == len(events) + 1
            events.append(event)
        assert page["next"] == len(events)
        pages.append(page["next"])
    assert pages[:2] == [1, 4]
    assert events[0]["text"].rstrip() == f"Update {note}. " + HISTORY.rstrip()
    assert events[-1]["type"] == {2: "interrupted", 3: "waiting", 5: "completed"}[calls]
    if calls == 2:
        assert not detail["resumable"] and events[-1]["reason"] == "unconfirmed_charge"
        assert events[-2]["type"] == "reserved" and events[-2]["maximum"]["microusd"] == 239
    assert [e["tool"] for e in events if e["type"] == "tool_call"] == [
        "read_workspace", "edit_files", "ask_user", "propose_changes"
    ][:calls]
    assert detail["usage"] == dict(input=100 * calls, output=50 * calls, microusd=2 * calls)
    changes = browser.request(path + "/changes")
    assert changes["workspace_revision"] == 1
    file, = changes["files"]
    assert file["path"] == note and file["before"] == BEFORE and file["after"] == AFTER
    return events, changes
