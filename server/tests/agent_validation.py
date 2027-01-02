"""Fixed Rust and React validation task for the synthetic Develop trial."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import uuid

ISSUE = dict(title="Validation message missing",
             body="Show Name is required when saving a blank name. Clear the error after a valid save.")
PROMPT = "Fix the selected issue in Rust and React and add a regression test. "
TITLE = "Report a missing name"
QUESTION = "Keep the validation change?"
# Preserve the sealed-read boundary of the note trial, including CRLF and
# escaped Unicode text outside the passage Pi changes.
HANDLER = '''pub fn validate(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        return Err("Invalid");
    }
    Ok(())
}

#[cfg(not(test))]
fn main() {
    let name = std::env::args().nth(1).unwrap_or_default();
    println!("{}", validate(&name).err().unwrap_or(""));
}
''' + '// "✓"\r\n' * 600

FORM = '''import React, { useState } from "react";
import { createRoot } from "react-dom/client";

function Form() {
  const [result, setResult] = useState(null);
  async function save(event) {
    event.preventDefault();
    const body = new FormData(event.currentTarget).get("name");
    const response = await fetch("/validate", { method: "POST", body });
    setResult({ ok: response.ok, message: await response.text() });
  }
  return (
    <form onSubmit={save}>
      <label>Name<input name="name" /></label>
      <button>Save</button>
      {result && (result.ok ? <p role="status">Saved</p> : null)}
    </form>
  );
}

createRoot(document.getElementById("root")).render(<Form />);
'''

TEST = '''mod validation;

#[test]
fn blank_name_reports_the_problem() {
    assert_eq!(validation::validate("  "), Err("Name is required"));
    assert_eq!(validation::validate("Crab"), Ok(()));
}
'''

BEFORE = {"validation.rs": HANDLER, "form.jsx": FORM}
REPLACEMENTS = {"validation.rs": ('Err("Invalid")', 'Err("Name is required")'),
                "form.jsx": (': null)', ': <p role="alert">{result.message}</p>)')}
AFTER = {name: text.replace(*REPLACEMENTS[name]) for name, text in BEFORE.items()}
AFTER["validation_tests.rs"] = TEST


def verify(files, stage):
    """Run only the known fixture, outside the server and the credentialed Git client."""
    expected = BEFORE if stage == "base" else AFTER
    if files != {name: text.encode() for name, text in expected.items()}:
        raise ValueError("Unexpected validation fixture bytes")
    rustc = subprocess.check_output(["rustup", "which", "rustc"], text=True, timeout=10).strip()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        # Apply the same regression test to the original implementation.
        for name, data in {"validation_tests.rs": TEST.encode(), **files}.items():
            (root / name).write_bytes(data)
        env = dict(PATH=os.environ["PATH"], HOME=directory, TMPDIR=directory,
                   PLAYWRIGHT_BROWSERS_PATH=os.environ["PLAYWRIGHT_BROWSERS_PATH"])

        def run(*args, check=True):
            return subprocess.run(args, cwd=root, env=env, timeout=60, check=check, stdout=subprocess.PIPE)

        run(rustc, "--edition=2024", "--test", "validation_tests.rs", "-o", "regression")
        test = run(root / "regression", check=False)
        if stage == "base":
            assert test.returncode == 101 and b"blank_name_reports_the_problem ... FAILED" in test.stdout
        else:
            assert test.returncode == 0 and b"1 passed" in test.stdout
        run(rustc, "--edition=2024", "validation.rs", "-o", "handler")
        run("node", Path(__file__).with_suffix(".mjs"), stage)
    print(json.dumps(dict(phase="validation", stage=stage, regression=test.returncode,
                          alert=stage != "base", valid_save=True)), flush=True)


def ready_for_review(owner, writer, repo, base, head, fetched):
    """Exercise the regular PR and status APIs after Agent disablement."""
    api = "/api/repos/alice/restore"
    path = api + "/pulls/1"
    draft = owner.request(path)
    assert draft["draft"] and draft["head_oid"] == head and draft["base_oid"] == base
    rule = dict(branch="main", required_approvals=0, required_checks=["validation"])
    owner.request(api + "/settings/branch-protections", dict(expected_version=0, rules=[rule]),
                  "PUT", repository=repo)
    ready = owner.request(path + "/readiness", dict(version=draft["version"], draft=False),
                          "PUT", repository=repo)

    def status(oid, state):
        report = dict(request_id=str(uuid.uuid4()), context="validation", state=state)
        writer.request(f"{api}/statuses/{oid}", report, "POST", repository=repo)

    # Inject a failed head and a passing base as a negative control. Only
    # report head success after testing the exact Git tree from this PR.
    status(base, "success")
    status(head, "failure")
    blocked = owner.request(path)
    assert not blocked["draft"] and not blocked["merge_requirements"]["checks_satisfied"]
    assert not blocked["can_merge"]
    request = dict(request_id=str(uuid.uuid4()), version=ready["version"], method="fast_forward",
                   base_oid=base, head_oid=head)
    try:
        owner.request(path + "/merge", request, "POST", repository=repo)
    except ValueError as error:
        assert error.args == ("POST", path + "/merge", 409), error.args
    else:
        raise AssertionError("A failed check allowed merge")
    verify(fetched, "published")
    status(head, "success")
    checked = owner.request(path)
    assert checked["head_oid"] == head and checked["merge_requirements"]["checks_satisfied"]
    assert checked["can_merge"]
    print(json.dumps(dict(phase="ready", head=head, blocked=409, can_merge=True)), flush=True)


def qualification():
    # Keep the same specification and exact byte gate for the scripted and
    # paid trials. A different implementation must never run on this host.
    prompt = (PROMPT + "Plan five tool calls, one per response. Reserve two extra calls only for "
              "recovery. If an edit is refused, correct the entire batch using the returned "
              "expected_by_path versions or a fresh read. Read issue 1 with read_issue, "
              "then read_workspace for validation.rs and then form.jsx. In one edit_files call use find "
              "to change only the Rust error string to the exact message in the issue, and replace "
              "the JSX failure branch null with <p role=\"alert\">{result.message}</p>. "
              "Keep every other byte unchanged. In that same call add validation_tests.rs with the "
              "exact text below, including the final newline. Then propose_changes with title "
              f"and commit message '{TITLE}' and body 'Show the name error.'. Finish with a short "
              f"summary. Do not run tests. Test text between delimiters:\n---\n{TEST}---")
    return dict(prompt=prompt, issue=ISSUE, before=BEFORE, after=AFTER, replacements=REPLACEMENTS,
                title=TITLE, paths=list(BEFORE))


if __name__ == "__main__":
    import argparse
    import sys

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=["fixture", "base", "review", "published"])
    stage = parser.parse_args().stage
    if stage == "fixture":
        print(json.dumps(qualification()))
    else:
        verify({name: text.encode() for name, text in json.load(sys.stdin).items()}, stage)
