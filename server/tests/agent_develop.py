"""Local model and private-state assertions for the cold Develop restore drill."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import shlex
from threading import Event, Thread

import agent_validation as app


# The whole file exceeds the argument limit. Escaping its unchanged
# lines seals the workspace read before the next decision.
UNCHANGED = '> "✓"\r\n' * 640
BEFORE = "Release notes\nBlue before maintenance\n" + UNCHANGED
AFTER = "Release notes\nReviewed after maintenance\n" + UNCHANGED
CASE = "api::agents::tests::restore_peer"


class Task:
    def __init__(self, note, validation):
        self.validation = validation
        # Force a sealed page. For the validation task fill both prompt limits
        # exactly. Each backslash adds one byte and JSON adds two delimiters.
        history = "Private restore history. " * 550
        self.prompt = f"Update {note}. " + history.rstrip()
        if validation:
            escapes = 30 * 1024 - 16 * 1024 - 2
            self.prompt = (app.PROMPT + history)[:16 * 1024 - escapes] + "\\" * escapes
        self.before = app.BEFORE if validation else {note: BEFORE}
        self.after = app.AFTER if validation else {note: AFTER}
        self.primary = next(iter(self.before))
        self.reads = {}
        self.marker = b'pub fn validate' if validation else b"Blue before maintenance"
        self.question = app.QUESTION if validation else "Keep the revised note?"
        self.title = app.TITLE if validation else "Revise the release note"
        self.tools = ["read_workspace"]
        if validation:
            self.tools.extend(["read_issue", "read_workspace"])
        self.tools.extend(["edit_files", "ask_user", "propose_changes"])
        self.waiting = self.tools.index("ask_user") + 1
        self.complete = len(self.tools) + 1


def decision(turn, body, task):
    messages = body["messages"]
    assert messages[1]["content"].rstrip() == task.prompt
    assert len(messages) == turn * 2
    tools = {tool["function"]["name"]: tool["function"]["parameters"] for tool in body["tools"]}
    assert "run_command" not in tools
    schema = tools["edit_files"]["properties"]["edits"]["items"]
    assert schema["properties"]["find"] == {"type": "string", "minLength": 1}
    assert "find" not in schema["required"]

    if turn == task.complete:
        return dict(role="assistant", content="Ready for review.")
    name = task.tools[turn - 1]

    def call(**arguments):
        assert name in tools
        function = dict(name=name, arguments=json.dumps(arguments))
        tool = dict(id=f"call_{turn}", type="function", function=function)
        return dict(role="assistant", content=None, tool_calls=[tool])

    if turn == 1:
        return call(path=task.primary)
    result = json.loads(messages[-1]["content"])
    if name == "read_issue":
        return call(number=1)
    if name == "read_workspace":
        assert result["number"] == result["version"] == 1
        assert all(result[key] == value for key, value in app.ISSUE.items())
        return call(path="form.jsx")
    if name == "edit_files":
        replacements = app.REPLACEMENTS if task.validation else {task.primary: ("Blue before", "Reviewed after")}
        edits = []
        for path, (find, text) in replacements.items():
            read = json.loads(messages[3]["content"]) if path == task.primary else result
            assert read["text"] == task.before[path] and read["revision"] == 0
            assert path not in task.reads
            task.reads[path] = read
            edits.append(dict(path=path, expected=read["version"], find=find, text=text, delete=False))
        if task.validation:
            edits.append(dict(path="validation_tests.rs", expected="absent", text=app.TEST, delete=False))
        return call(revision=0, edits=edits)
    if name == "ask_user":
        assert result["accepted"] and result["revision"] == 1
        return call(question=task.question, choices=["Keep", "Discard"])
    assert name == "propose_changes" and result == {"answer": "Keep"}
    return call(revision=1, title=task.title, message=task.title,
                body="Validate blank names and display the error." if task.validation else "Reviewed after maintenance")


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
        message = decision(self.server.calls, json.loads(self.rfile.read(length)), self.server.task)
        if self.server.task.validation and self.server.calls <= 2:
            assert self.server.progress.recv(1) == (b"S" if self.server.calls == 1 else b"T")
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


def checkpoint(browser, path, calls, task, *, previous=False):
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
    # A prior peer in an upgrade may serve the inline tail separately.
    # The new peer must serve this fixture in exactly two bounded pages.
    assert pages == [1, detail["revision"]] or (previous and pages == [1, 4, detail["revision"]])
    # The rollback trial may deliberately start and finish on a peer from
    # before workspace_read. Only that peer emits a generic receipt.
    reads = [e for e in events if e["type"] == "workspace_read"]
    assert list(task.reads) == list(task.before)
    if previous and all("workspace_path" not in read for read in task.reads.values()):
        assert not reads and events[3]["type"] == "tool_result"
    else:
        assert events[3]["type"] == "workspace_read"
        assert len(reads) == len(task.before)
        for event, (name, read) in zip(reads, task.reads.items()):
            assert read["workspace_path"] == name
            assert events[event["seq"] - 2]["tool"] == "read_workspace"
            assert event == dict(type="workspace_read", seq=event["seq"], revision=0,
                                 path=name, version=read["version"], text=task.before[name],
                                 offset=None, next=None)
        edit, = [e for e in events if e["type"] == "workspace"]
        assert edit["edited"] == sorted(task.after) and not edit["imported"]
        assert edit["revision"] == 1 and edit["file_count"] == len(task.after)
    assert events[0]["text"] == task.prompt
    assert events[-1]["type"] == {2: "interrupted", task.waiting: "waiting", task.complete: "completed"}[calls]
    if calls == 2:
        assert not detail["resumable"] and events[-1]["reason"] == "unconfirmed_charge"
        assert events[-2]["type"] == "reserved" and events[-2]["maximum"]["microusd"] == 239
    assert [e["tool"] for e in events if e["type"] == "tool_call"] == task.tools[:calls]
    assert detail["usage"] == dict(input=100 * calls, output=50 * calls, microusd=2 * calls)
    changes = browser.request(f"{path}/changes?revision={detail['revision']}")
    assert changes["revision"] == detail["revision"]
    assert changes["workspace_revision"] == 1
    files = changes["files"]
    assert len(files) == changes["file_count"]
    assert [file["path"] for file in files] == sorted(task.after)
    for file in files:
        assert file["mode"] == 0o100644
        assert file["before"] == task.before.get(file["path"])
        assert file["after"] == task.after[file["path"]]
    return events, changes
