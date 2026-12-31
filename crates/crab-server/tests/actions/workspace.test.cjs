const assert = require("node:assert/strict");
const { spawn, spawnSync } = require("node:child_process");
const { createHash, generateKeyPairSync, randomBytes, sign } = require("node:crypto");
const { once } = require("node:events");
const fs = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const test = require("node:test");

// node -e wraps a script that names crypto in a block, which turns its strict
// mode off. Restore it here, so that an undeclared variable fails a test.
const strict = name => "(() => {" + fs.readFileSync(join(__dirname, "../../src/cells", name), "utf8") + "\n})()";
const collector = strict("shell.cjs");

// The host delivers files under this prefix, and nothing under another one.
const inbox = "$TMPDIR/in-";
const imageVariables = ["PATH=/usr/bin:/bin", "HOME=/nonexistent", "TOOLS=/opt/tools", "NOTE=a=b\nc", "EMPTY=",
    "CELLAR_NODE_ID=node", "CELLULE_NODE_ID=node", "CLOUDFLARE_REGION=REGN", ""].join("\0");
// The prelude replaces parts of Node before the runner uses them.
function collect(step, ttl = 60000, following = [], source, file_scope, prelude = "", visible = { lines: ["approved"] }, proxy) {
    const dir = fs.mkdtempSync(join(tmpdir(), "actions-"));
    const slot = name => inbox.replace("$TMPDIR", dir) + name;
    // The host knows where the files of a shared action will be.
    const located = instruction => JSON.stringify(instruction).replaceAll("$TMPDIR/actions/", dir + "/actions/");
    try {
        fs.writeFileSync(slot("image"), imageVariables);
        for (const [i, instruction] of following.entries()) {
            fs.writeFileSync(slot("step-" + (i + 1)), located(instruction) + "\n");
        }
        if (source) {
            const deliver = (name, { commit, pack, files }) => {
                files ??= { HEAD: commit + "\n", shallow: commit + "\n", config: null };
                fs.writeFileSync(join(dir, name + ".pack"), pack);
                fs.writeFileSync(join(dir, name + ".json"), JSON.stringify(files));
            };
            const actions = source.actions ?? [];
            if (source.pack) deliver("source", source);
            for (const action of actions) deliver("source-" + action.commit, action);
            source = { commit: source.commit, actions: actions.map(action => action.commit) };
        }
        const first = { step, file_scope, id: step?.id, count: following.length + 1,
            github_env: { GITHUB_RUN_ID: "12345", GITHUB_RUN_ATTEMPT: "2", GITHUB_SHA: "a".repeat(40),
                GITHUB_REF: "refs/heads/topic", GITHUB_EVENT_NAME: "push", GITHUB_JOB: "build" },
            source, visible, proxy };
        const input = JSON.stringify({ first, until: Date.now() + ttl, runner: { os: "Linux" }, inbox: slot(""), image: slot("image") });
        return spawnSync(process.execPath, ["-e", prelude + collector, input], {
            env: { PATH: "/usr/bin:/bin", HOME: dir, TMPDIR: dir },
            // A busy macOS can take seconds to check a new executable.
            encoding: "utf8", timeout: 30000,
        });
    } finally {
        fs.rmSync(dir, { recursive: true, force: true });
    }
}

// Let the runner's clock pass that much faster than real time.
const faster = speed => "const real = performance.now.bind(performance);" +
    "performance.now = () => real() * " + speed + ";";

const last = result => decode(result.stdout.trim().split("\n").at(-1));

function decode(text) {
    const page = JSON.parse(text);
    const log = page.open ?? page.chunk ?? page.log;
    for (const stream of [log.stdout, log.stderr]) {
        assert.equal(stream.times_ms.length, stream.lines.length);
        assert.deepEqual(stream.times_ms, stream.times_ms.toSorted((a, b) => a - b));
        delete stream.times_ms;
    }
    return page;
}

const records = result => result.stdout.split("\n").slice(0, -1).map(decode);

// Join the lines of an open page as the host does.
function joined(result) {
    const pages = [];
    let open;
    for (const page of records(result)) {
        const log = page.open ?? page.chunk ?? page.log;
        for (const name of open ? ["stdout", "stderr"] : []) {
            assert.equal(open.part, log.part);
            log[name].bytes += open[name].bytes;
            log[name].lines.unshift(...open[name].lines);
        }
        open = page.open;
        if (!open) pages.push(page);
    }
    assert.equal(open, undefined);
    return pages;
}

test("complete lines carry independent times across reads", () => {
    const result = collect({run: "echo approved; sleep 0.1; echo hidden"});
    const [first, second] = JSON.parse(result.stdout).log.stdout.times_ms;
    assert.ok(second - first >= 50 && Math.abs(Date.now() - second) < 60000);
    assert.deepEqual(decode(result.stdout).log.stdout.lines, [0, null]);
});

test("a tolerated failure preserves outcome and excludes command logs", () => {
    const result = collect({
        id: "build", "continue-on-error": true,
        run: 'echo diagnostic; echo log >&2; echo name=value >> "$GITHUB_OUTPUT"; exit 23',
    });
    assert.equal(result.status, 0);
    assert.equal(result.stderr, "");
    assert.deepEqual(decode(result.stdout), {
        failed: false, env: {}, files: {}, runner: { os: "Linux" },
        log: { part: 0, exit: 23, stdout: {bytes: 11, lines: [null]}, stderr: {bytes: 4, lines: [null]} },
        steps: { build: { outcome: "failure", conclusion: "success", outputs: { name: "value" } } },
    });
});

test("only exact approved lines survive split writes, long lines and partial final lines", () => {
    const result = collect({run: 'printf appro; sleep 0.1; printf "ved\\n"; printf "approved%0200d\\n" 1; printf private >&2'});
    assert.equal(result.status, 0);
    const { log } = decode(result.stdout);
    assert.deepEqual(log.stdout.lines, [0, null]);
    assert.deepEqual(log.stderr.lines, [null]);
    assert.ok(!result.stdout.includes("private"));
});

test("full pages precede the terminal observation and keep split streams separate", () => {
    const result = collect({run: 'printf secret >&2; for i in {1..600}; do echo approved; done; head -c 2097152 /dev/zero'});
    assert.equal(result.status, 0, result.stderr);
    const [a, b, end] = result.stdout.trim().split("\n").map(decode);
    for (const [part, item] of [a, b].entries()) {
        assert.equal(item.chunk.part, part);
        assert.deepEqual(item.chunk.stdout.lines, Array(256).fill(0));
        assert.equal(item.chunk.stdout.bytes, 256 * 9);
        assert.deepEqual(item.chunk.stderr.lines, []);
    }
    assert.equal(end.log.part, 2);
    assert.equal(end.log.stdout.bytes, 88 * 9 + 2097152);
    assert.deepEqual(end.log.stdout.lines, [...Array(88).fill(0), null]);
    assert.deepEqual(end.log.stderr.lines, [null]);
    assert.ok(!result.stdout.includes("secret"));
});

test("the last page of a long log keeps approved lines, then the newest others", () => {
    const result = collect({run: 'for i in {1..1792}; do echo private; done; echo approved; for i in {1..1000}; do echo private; done'});
    assert.equal(result.status, 0, result.stderr);
    const pages = result.stdout.trim().split("\n").map(decode);
    assert.equal(pages.length, 8);
    assert.ok(pages.slice(0, 7).every(page => page.chunk && !page.log));
    const { log, failed } = pages[7];
    assert.equal(failed, false);
    assert.equal(log.exit, 0);
    assert.deepEqual(log.stdout, { bytes: 8009, omitted: 745, lines: [0, ...Array(255).fill(null)] });
    assert.ok(!result.stdout.includes("private"));
});

// The pages of a job whose operator lets its log show all output.
function printed(step, following = []) {
    const result = collect(step, 600000, following, undefined, undefined, undefined, "text");
    assert.equal(result.status, 0, result.stderr);
    return joined(result);
}

test("a readable log shows what a terminal would show", () => {
    const [{ log }] = printed({ run: String.raw`
        printf 'plain "text" \\ \t tab\n\n'
        printf '\033[1;31mred\033[0m \033]8;;https://example.com\007link\033]8;;\007\n'
        printf 'progress 1%%\rprogress 100%%\r\n'
        printf 'bell\007 null\000 next\302\205line \377 gr\303\274n \360\237\246\200\n'
        printf 'no newline' >&2` });
    assert.deepEqual(log.stdout.lines, ['plain "text" \\ \t tab', "", "red link", "progress 100%",
        "bell null nextline \ufffd grün 🦀"]);
    assert.deepEqual(log.stderr, { bytes: 10, lines: ["no newline"] });
});

test("a readable log cuts long lines without breaking a character", () => {
    const [{ log }] = printed({ run: String.raw`
        head -c 4096 /dev/zero | tr '\0' a; echo
        printf b; for i in {1..2048}; do printf 🦀; done; echo
        head -c 100000 /dev/zero | tr '\0' c; echo; echo after` });
    const [whole, split, long, after] = log.stdout.lines;
    assert.equal(whole, "a".repeat(4096));
    assert.equal(split, "b" + "🦀".repeat(2047) + "\ufffd [cut]");
    assert.equal(long, "c".repeat(4096) + " [cut]");
    assert.equal(after, "after");
    assert.equal(log.stdout.bytes, 4097 + 8194 + 100001 + 6);
});

test("add-mask hides a value for the rest of the job", () => {
    const pages = printed({ run: String.raw`
        echo token-1 early
        echo ::add-mask::token-1
        echo '  ::ADD-MASK::first%0Asecond%250'
        echo ::add-mask::
        echo ::add-mask::oken
        echo "a token-1 and token-1token-1, again"
        printf 'to\033[1mken-1 '; sleep 0.1; echo end
        echo first second second%0 >&2` }, [{ step: { run: "echo still token-1" } }]);
    assert.deepEqual(pages[0].log.stdout.lines, ["token-1 early", "::add-mask::***", "::add-mask::***",
        "::add-mask::***", "::add-mask::***", "a *** and ***, again", "*** end"]);
    assert.deepEqual(pages[0].log.stderr.lines, ["*** second ***"]);
    assert.deepEqual(pages[1].log.stdout.lines, ["still ***"]);
});

test("a cut line never shows the start of a hidden value", () => {
    const secret = "s3cret".repeat(100);
    // The value starts before the shown part ends, or where the collector
    // stops reading a line of three bytes for each character.
    const [{ log }] = printed({ env: { SECRET: secret }, run: String.raw`
        echo "::add-mask::$SECRET"
        printf '%4000s%s%30000s\n' x "$SECRET" y
        for i in {1..7900}; do printf €; done; printf '%s%30000s\n' "$SECRET" y` });
    assert.equal(log.stdout.lines[1], " ".repeat(3999) + "x*** [cut]");
    assert.ok(log.stdout.lines.every(line => !line.includes("s3")));
});

test("a readable page is full at its size or its lines, and the last one keeps the end", () => {
    // Of 64 pages one is used and six belong to later steps. The step can fill
    // half of the others and one more.
    const rest = Array.from({ length: 6 }, () => ({ step: { run: "true" } }));
    const pages = printed({ run: "echo one" }, [
        { step: { run: 'printf -v line "%01000d" 7; for i in {1..1000}; do echo "$i $line"; done; echo oops >&2' } }, ...rest,
    ]);
    const long = pages.slice(1, -6);
    assert.equal(long.length, 29);
    assert.ok(long.slice(0, -1).every(page => page.chunk && Buffer.byteLength(JSON.stringify(page)) < 32768));
    const { log } = long.at(-1);
    assert.equal(log.part, 28);
    assert.deepEqual(log.stderr.lines, ["oops"]);
    const numbers = long.flatMap(page => (page.chunk ?? page.log).stdout.lines).map(line => parseInt(line));
    assert.equal(numbers.length + log.stdout.omitted, 1000);
    assert.deepEqual(numbers.slice(0, 840), Array.from({ length: 840 }, (_, i) => i + 1));
    assert.equal(numbers.at(-1), 1000);
    // Short lines fill a page by their number. It has the lines of both streams.
    const [first, second] = printed({ run: "echo out; sleep 0.1; for i in {1..257}; do echo $i >&2; done" });
    assert.deepEqual(first.chunk.stdout.lines, ["out"]);
    assert.equal(first.chunk.stderr.lines.length, 256);
    assert.deepEqual([second.log.stdout.lines, second.log.stderr.lines], [[], ["257"]]);
});

test("noisy steps of a long job leave a page for each later step", () => {
    const step = { run: "for i in {1..3000}; do echo $i; done" };
    const pages = printed(step, Array.from({ length: 31 }, () => ({ step })));
    assert.equal(pages.length, 64);
    assert.deepEqual(pages.slice(-26).map(page => page.log?.stdout.lines.at(-1)), Array(26).fill("3000"));
});

test("a visible line leaves an unfinished page within seconds", () => {
    // The clock of the runner is ten times as fast.
    const run = "echo hidden; sleep 0.6; echo approved; echo hidden >&2; sleep 0.6; echo approved";
    const live = visible => records(collect({ run }, 600000, [], undefined, undefined, faster(10), visible))
        .map(({ open, log }) => [open ? "open" : "log", (open ?? log).stdout.lines, (open ?? log).stderr.lines]);
    assert.deepEqual(live("text"), [["open", ["hidden"], []], ["open", ["approved"], ["hidden"]], ["log", ["approved"], []]]);
    // Nobody waits for a line that the log does not show.
    assert.deepEqual(live(undefined), [["open", [null, 0], [null]], ["log", [0], []]]);
});

test("a longer job shows its new lines less often", () => {
    // After half a second this clock jumps by 50 minutes, so a line can wait
    // for 30 seconds. Three seconds pass in 0.3 seconds.
    const clock = faster("10 + (real() > 500 && 3e6)");
    const result = collect({ run: "echo early; sleep 1; echo late; sleep 1" }, 1e7, [], undefined, undefined, clock, "text");
    assert.deepEqual(records(result).map(page => (page.open ?? page.log).stdout.lines), [["early"], ["late"]]);
});

test("a job whose time ends reports the lines it still holds", () => {
    const result = collect({ run: "echo early; printf unfinished >&2; sleep 5" }, 6000, [], undefined, undefined, undefined, "text");
    assert.equal(result.status, 2);
    const [{ open }, ...others] = records(result);
    assert.deepEqual(open, { part: 0, exit: null, stdout: { bytes: 6, lines: ["early"] },
        stderr: { bytes: 10, lines: ["unfinished"] } });
    assert.deepEqual(others, []);
});

test("a job whose time ends after its command sends no result", () => {
    // The clock jumps when the runner lists the workspace for hashFiles.
    const clock = "let late = 0; const fs = require('node:fs'), open = fs.opendirSync;" +
        "fs.opendirSync = path => { late = 1e9; return open(path); };" + faster("(1 + late)");
    const result = collect({ run: "echo early" }, 60000, [], undefined, undefined, clock, "text");
    assert.equal(result.status, 2, result.stderr);
    assert.deepEqual(records(result), [{ open: { part: 0, exit: null,
        stdout: { bytes: 6, lines: ["early"] }, stderr: { bytes: 0, lines: [] } } }]);
});

test("the job output budget spans streams and step boundaries", () => {
    const step = {run: "head -c 4194304 /dev/zero; head -c 4194304 /dev/zero >&2"};
    const result = collect(step, 60000, [{step}, {id: "over", step: {run: "printf x >&2; sleep 5"}}, {id: "after", step: {run: "true"}}]);
    assert.equal(result.status, 0, result.stderr);
    const pages = result.stdout.trim().split("\n").map(decode);
    assert.equal(pages.length, 4);
    for (const page of pages.slice(0, 2)) {
        assert.equal(page.log.stdout.bytes, 4194304);
        assert.equal(page.log.stderr.bytes, 4194304);
    }
    assert.deepEqual(pages[2].log, { part: 0, exit: 1, notice: "output",
        stdout: { bytes: 0, lines: [] }, stderr: { bytes: 0, lines: [] } });
    assert.equal(pages[3].steps.over.outcome, "failure");
    assert.equal(pages[3].steps.after.outcome, "success");
});

const artifactReader = strict("application/artifact.cjs");

test("artifact reads verify file boundaries, omit hidden files and refuse links", () => {
    const dir = fs.mkdtempSync(join(tmpdir(), "actions-"));
    try {
        const folder = join(dir, "workspace", "dist");
        fs.mkdirSync(folder, { recursive: true });
        fs.writeFileSync(join(folder, "note"), "visible");
        fs.writeFileSync(join(folder, ".secret"), "hidden");
        const inspect = args => spawnSync(process.execPath, ["-e", artifactReader,
            JSON.stringify({ limit: 4096, path: "dist", root: "workspace", ...args })],
            { env: { TMPDIR: dir }, encoding: "utf8", timeout: 5000 });
        assert.deepEqual(JSON.parse(inspect({}).stdout), ["dist/note"]);
        fs.chmodSync(join(folder, "note"), 0o751);
        assert.deepEqual(JSON.parse(inspect({ selected: ["dist/note"] }).stdout), [{ path: "dist/note", size: 7, mode: 0o751,
            sha256: createHash("sha256").update("visible").digest("hex") }]);
        assert.equal(JSON.parse(inspect({ hidden: true }).stdout).length, 2);
        const ranges = [["dist/note", 7, 2, 3]];
        assert.equal(inspect({ ranges }).stdout, "sib");
        assert.notEqual(inspect({ ranges, limit: 2 }).status, 0);
        fs.renameSync(join(folder, "note"), join(folder, "target"));
        fs.symlinkSync("target", join(folder, "note"));
        assert.notEqual(inspect({ ranges }).status, 0);
        assert.notEqual(inspect({}).status, 0);
    } finally {
        fs.rmSync(dir, { recursive: true, force: true });
    }
});

test("artifact receipt exposes the verified digest and a duplicate upload fails the step", () => {
    const step = { uses: "actions/upload-artifact@v4", with: { path: "file" } };
    const result = collect({ run: "echo data > file" }, 60000, [
        { id: "sent", step, artifact: { id: "abc", url: "/download", sha256: "a".repeat(64) } },
        { id: "duplicate", step, artifact: { error: "duplicate" } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const final = last(result);
    assert.equal(final.log.notice, "duplicate");
    assert.equal(final.steps.sent.outputs["artifact-digest"], "a".repeat(64));
    assert.equal(final.steps.duplicate.outcome, "failure");
    assert.equal(final.failed, true);
});

test("a full disk or process table fails only the step that meets it", () => {
    const upload = { uses: "actions/upload-artifact@v7", with: { path: "file" } };
    const cleanup = { id: "cleanup", step: { run: "true" } };
    // Both errors come from Node as they do at the limits of the sandbox.
    const full = "const fs = require('node:fs'), write = fs.writeFileSync; fs.writeFileSync = (path, data, ...rest) => {" +
        "if (String(data).startsWith('artifact-id=')) throw Object.assign(new Error(), { code: 'ENOSPC' });" +
        "write(path, data, ...rest); };";
    const artifact = { id: "abc", url: "/download", sha256: "a".repeat(64) };
    const busy = "const cp = require('node:child_process'), start = cp.spawn; let calls = 0;" +
        "cp.spawn = (path, ...rest) => start(calls++ === 1 ? '/absent' : path, ...rest);";
    for (const [notice, prelude, step] of [
        ["disk", full, { step: upload, artifact }],
        ["spawn", busy, { step: { run: "true" } }],
    ]) {
        const result = collect({ run: "true" }, 60000, [step, cleanup], undefined, undefined, prelude);
        assert.equal(result.status, 0, result.stderr);
        const [, failed, final] = result.stdout.trim().split("\n").map(decode);
        assert.deepEqual([failed.log.notice, failed.log.exit], [notice, 1]);
        assert.equal(final.steps.cleanup.outcome, "success");
        assert.equal(final.failed, true);
    }
});

test("an upload without files succeeds and reports why it stored nothing", () => {
    const step = { uses: "actions/upload-artifact@v4", with: { path: "missing" } };
    const result = collect({ run: "true" }, 60000, [
        { id: "empty", step, artifact: { warning: "empty" } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const final = last(result);
    assert.equal(final.steps.empty.outcome, "success");
    assert.equal(final.log.notice, "empty");
    assert.deepEqual(final.log.stderr, { bytes: 0, lines: [] });
});

test("cache distinguishes misses, prefix restores, exact lookups and required misses", () => {
    const step = { uses: "actions/cache@v4" };
    const sha256 = createHash("sha256").update("bytes").digest("hex");
    const result = collect({ run: `printf bytes > "${inbox}artifact-2-0"` }, 60000, [
        { id: "cold", step, artifact: {} },
        { id: "prefix", step, artifact: { hit: false, files: [[".deps/data", 0, 5, 0o644]], chunks: 1, sha256, destination: ".", root: "workspace" } },
        { id: "exact", step, artifact: { hit: true } },
        { id: "verify", step: { run: 'test "$(cat .deps/data)" = bytes' } },
        { id: "required", step, artifact: { error: "cache_miss" } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const final = JSON.parse(result.stdout.trim().split("\n").at(-1));
    assert.deepEqual(final.steps.cold.outputs, {});
    assert.equal(final.steps.prefix.outputs["cache-hit"], "false");
    assert.equal(final.steps.exact.outputs["cache-hit"], "true");
    assert.equal(final.steps.verify.outcome, "success");
    assert.equal(final.steps.required.outcome, "failure");
    assert.equal(final.failed, true);
});

test("split cache actions report primary and matched keys independently of download", () => {
    const step = { uses: "actions/cache/restore@v6" };
    const result = collect({ run: "true" }, 60000, [
        { id: "cold", step, artifact: { primary: "new" } },
        { id: "prefix", step, artifact: { primary: "new", matched: "old=1", hit: false } },
        { id: "save", step: { uses: "actions/cache/save@v6" }, artifact: {} },
        { id: "required", step, artifact: { primary: "absent", error: "cache_miss" } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const { steps } = JSON.parse(result.stdout.trim().split("\n").at(-1));
    assert.deepEqual(steps.cold.outputs, { "cache-primary-key": "new" });
    assert.deepEqual(steps.prefix.outputs, {
        "cache-primary-key": "new", "cache-matched-key": "old=1", "cache-hit": "false",
    });
    assert.deepEqual(steps.save.outputs, {});
    assert.equal(steps.required.outcome, "failure");
    assert.equal(steps.required.outputs["cache-primary-key"], "absent");
});

test("home cache restores only through the verified offset table", () => {
    const step = { uses: "actions/cache@v6" };
    const sha256 = createHash("sha256").update("data").digest("hex");
    const table = JSON.stringify([[".npm/item", 0, 4, 0o755]]);
    const digest = createHash("sha256").update(table).digest("hex");
    const attempt = (root, hash) => {
        const result = collect({
            run: `printf data > "${inbox}artifact-1-0"; printf '%s' '${table}' > "${inbox}artifact-1-index"`,
        }, 60000, [
            { id: "restore", step, artifact: { hit: true, files: { sha256: hash }, chunks: 1, sha256, destination: ".", root } },
            { id: "check", step: { run: 'test "$(cat "$HOME/.npm/item")" = data && test -x "$HOME/.npm/item" && test ! -e .npm && test ! -e "$TMPDIR/.npm"' } },
        ]);
        assert.equal(result.status, 0, result.stderr);
        const { steps } = last(result);
        return [steps.restore.outcome, steps.check.outcome];
    };
    assert.deepEqual(attempt("home", digest), ["success", "success"]);
    assert.deepEqual(attempt("home", "0".repeat(64)), ["failure", "failure"]);
    assert.deepEqual(attempt("..", digest), ["failure", "failure"]);
});

test("download rejects changed bytes, path escapes and reserved directories", () => {
    const step = { uses: "actions/download-artifact@v8", with: { name: "site" } };
    const digest = createHash("sha256").update("bytes").digest("hex");
    const attempt = (name, sha256 = digest, mode = 0o644) => {
        const result = collect({ run: `printf bytes > "${inbox}artifact-1-0"` }, 60000, [
            { step, artifact: { files: [[name, 0, 5, mode]], chunks: 1, sha256, destination: ".", root: "workspace" } },
            { id: "check", step: { run: 'test "$(cat out/file)" = bytes' } },
        ]);
        assert.equal(result.status, 0, result.stderr);
        const [, download, check] = result.stdout.trim().split("\n").map(decode);
        return [download.log.notice, check.steps.check.outcome];
    };
    assert.deepEqual(attempt("out/file"), [undefined, "success"]);
    const refused = ["restore", "failure"];
    for (const invalid of ["../escape", ".git/config", "/absolute"]) {
        assert.deepEqual(attempt(invalid), refused);
    }
    assert.deepEqual(attempt("out/file", "0".repeat(64)), refused);
    for (const mode of [-1, 0o4755, 0o120777, "755"]) {
        assert.deepEqual(attempt("out/file", digest, mode), refused);
    }
});

test("run identity and temporary files are isolated from step overrides and control files", () => {
    const result = collect({
        env: { RUNNER_TEMP: "/invalid", GITHUB_RUN_ID: "0", GITHUB_RUN_ATTEMPT: "0" },
        run: 'test "$GITHUB_RUN_ID" = 12345 && test "$GITHUB_RUN_ATTEMPT" = 2 && ' +
            'test "$RUNNER_TEMP" = "$TMPDIR/temp" && test -z "$(ls "$RUNNER_TEMP")" && ' +
            'printf marker > "$RUNNER_TEMP/marker"',
    }, 60000, [{ step: { run: 'test "$(cat "$RUNNER_TEMP/marker")" = marker && test ! -e marker' } }]);
    assert.equal(result.status, 0, result.stderr);
    const final = JSON.parse(result.stdout.trim().split("\n").at(-1));
    assert.equal(final.failed, false);
    assert.deepEqual(final.files, {});
});

test("the first instruction binds job defaults even when its step is skipped", () => {
    const result = collect(null, 60000, [{ step: {
        env: { GITHUB_SHA: "fake", GITHUB_REF: "fake", RUNNER_OS: "fake", GITHUB_WORKSPACE: "/fake" },
        run: 'test "$GITHUB_SHA" = ' + "a".repeat(40) + ' && test "$GITHUB_REF" = refs/heads/topic && ' +
            'test "$GITHUB_EVENT_NAME" = push && test "$GITHUB_JOB" = build && ' +
            'test "$RUNNER_OS" = Linux && test "$GITHUB_WORKSPACE" = "$TMPDIR/workspace" && test "$GITHUB_WORKSPACE" -ef "$PWD"',
    } }]);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout.trim().split("\n").at(-1)).failed, false);
});

test("a workflow can replace CI but no other default variable", () => {
    for (const [env, ci] of [[{}, "true"], [{ CI: "", GITHUB_ACTIONS: "false" }, ""]]) {
        const result = collect({ env, run: 'test "$CI" = "' + ci + '" && test "$GITHUB_ACTIONS" = true' });
        assert.equal(last(result).failed, false);
    }
});

test("a job finds the proxy for its approved servers unless it names another one", () => {
    const proxy = "http://127.0.0.1:3128";
    for (const [offered, env, expected] of [
        [undefined, {}, " "],
        [proxy, {}, proxy + " " + proxy],
        [proxy, { HTTPS_PROXY: "", https_proxy: "" }, " "],
    ]) {
        const run = 'test "$HTTPS_PROXY $https_proxy" = "' + expected + '"';
        const result = collect({ env, run }, 60000, [], undefined, undefined, "", undefined, offered);
        assert.equal(last(result).failed, false);
    }
});

test("a skipped step observes an empty workspace", () => {
    const result = collect(null);
    assert.equal(result.status, 0);
    assert.deepEqual(JSON.parse(result.stdout).files, {});
});

test("steps start with the variables of the runner image", () => {
    const result = collect({ run: [
        `test "$TOOLS:$NOTE:\${EMPTY-unset}" = "/opt/tools:a=b`, 'c:"',
        `test "\${CELLAR_NODE_ID-unset}:\${CELLULE_NODE_ID-unset}:\${CLOUDFLARE_REGION-unset}" = unset:unset:unset`,
        'touch "$HOME/writable"',
    ].join("\n") }, 60000, [
        { step: { env: { TOOLS: "/own" }, run: 'test "$TOOLS" = /own' } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(last(result).failed, false);
});

test("shell path additions take effect in later steps, newest first, without entering observations", () => {
    const result = collect({ env: { GITHUB_PATH: "/untrusted" }, run: [
        'test ! -s "$GITHUB_PATH"',
        'test "$GITHUB_PATH" != /untrusted',
        'mkdir -p "$RUNNER_TEMP/one" "$HOME/.local/bin"',
        'printf "#!/bin/sh\\necho approved\\n" > "$RUNNER_TEMP/one/probe"',
        'chmod +x "$RUNNER_TEMP/one/probe"',
        'printf "%s\\n\\n%s\\n" "$RUNNER_TEMP/one" "$HOME/.local/bin" >> "$GITHUB_PATH"',
        '! command -v probe',
    ].join("\n") }, 60000, [
        { step: null },
        { step: { run: [
            'test ! -s "$GITHUB_PATH"',
            'test "$PATH" = "$HOME/.local/bin:$RUNNER_TEMP/one:/usr/bin:/bin"',
            'probe',
            'echo "$RUNNER_TEMP/one" >> "$GITHUB_PATH"',
        ].join("\n") } },
        { step: { env: {PATH: "/bin"}, run: 'test "$PATH" = "$RUNNER_TEMP/one:$HOME/.local/bin:/bin"' } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const pages = result.stdout.trim().split("\n").map(decode);
    assert.equal(pages.length, 4);
    assert.deepEqual(pages[2].log.stdout.lines, [0]);
    assert.equal(pages.at(-1).failed, false);
    assert.ok(!result.stdout.includes(".local/bin"));
});

test("summary and state writes succeed in a fresh file per step without entering observations", () => {
    const step = { env: { GITHUB_STEP_SUMMARY: "/untrusted" }, run: [
        'test -f "$GITHUB_STEP_SUMMARY" && test ! -s "$GITHUB_STEP_SUMMARY"',
        'test -f "$GITHUB_STATE" && test ! -s "$GITHUB_STATE"',
        'echo "# private summary" >> "$GITHUB_STEP_SUMMARY"',
        'echo "key=private" >> "$GITHUB_STATE"',
    ].join("\n") };
    const result = collect(step, 60000, [{ step }]);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout.trim().split("\n").at(-1)).failed, false);
    assert.ok(!result.stdout.includes("private"));
});

test("environment and output files accept delimiters, empty values and literal commands", () => {
    const result = collect({ id: "set", run: [
        'printf "note<<marker=1\\nfirst\\n\\nNAME=literal\\nmarker=1\\nempty<<x\\nx\\n" > "$GITHUB_OUTPUT"',
        'printf "LIST<<end\\r\\none\\r\\ntwo\\r\\nend\\r\\nK=a<<b=c" > "$GITHUB_ENV"',
    ].join("\n") });
    assert.equal(result.status, 0, result.stderr);
    const page = JSON.parse(result.stdout);
    assert.deepEqual(page.steps.set.outputs, {note: "first\n\nNAME=literal", empty: ""});
    assert.deepEqual(page.env, {LIST: "one\ntwo", K: "a<<b=c"});
});

for (const [reason, run, notice = "commands"] of [
    ["unterminated delimiter", 'printf "key<<END\\nvalue\\nend\\n" > "$GITHUB_OUTPUT"'],
    ["empty delimiter", 'echo "key<<" > "$GITHUB_ENV"'],
    ["reserved multiline environment", 'printf "NODE_OPTIONS<<E\\na\\nE\\n" > "$GITHUB_ENV"'],
    ["NUL in multiline output", 'printf "key<<E\\nA\\0B\\nE\\n" > "$GITHUB_OUTPUT"'],
    ["path with an empty search directory", 'echo "/opt/tools:" > "$GITHUB_PATH"'],
    ["relative search directory", 'echo "../tools" > "$GITHUB_PATH"'],
    ["linked path file", 'rm "$GITHUB_PATH"; ln -s "$GITHUB_ENV" "$GITHUB_PATH"'],
    ["oversized path file", 'printf "/%016384d" 0 > "$GITHUB_PATH"'],
    ["reserved environment variable", 'echo GITHUB_PATH=x > "$GITHUB_ENV"'],
    ["incomplete output", 'echo malformed > "$GITHUB_OUTPUT"'],
    ["output over the job's budget", 'printf "key=%016300d\\n" 1 >> "$GITHUB_OUTPUT"', "state"],
    ["log byte quota", "head -c 4194305 /dev/zero", "output"],
]) {
    test("a step with an " + reason + " fails, passes nothing on and lets cleanup run", () => {
        const both = 'echo "kept=no" >> "$GITHUB_OUTPUT"; echo "KEPT=no" >> "$GITHUB_ENV"; ';
        const result = collect({ id: "test", run: both + run }, 60000, [
            { id: "cleanup", step: { run: 'test -z "$KEPT"' } },
        ]);
        assert.equal(result.status, 0, result.stderr);
        const [page, cleanup] = result.stdout.trim().split("\n").map(decode);
        assert.equal(page.log.notice, notice);
        assert.equal(page.log.exit, 1);
        assert.deepEqual(page.env, {});
        assert.deepEqual(cleanup.steps, {
            test: { outcome: "failure", conclusion: "failure", outputs: {} },
            cleanup: { outcome: "success", conclusion: "success", outputs: {} },
        });
        assert.equal(cleanup.failed, true);
    });
}

test("a failed command keeps its own exit code when its path file is invalid", () => {
    const { log } = last(collect({ run: 'echo "../tools" > "$GITHUB_PATH"; exit 7' }));
    assert.equal(log.exit, 7);
    assert.equal(log.notice, "commands");
});

test("a command ended by a signal reports the exit code of a shell", () => {
    assert.equal(last(collect({ run: "kill -TERM $$" })).log.exit, 143);
});

test("an expired lease ends the job without a report", () => {
    const result = collect({ run: "echo too-late" }, 0);
    assert.equal(result.status, 2);
    assert.equal(result.stdout, "");
});

for (const [mode, renewals] of [["implicit step limit", 144], ["explicit step limit", 294], ["lost lease", 144]]) {
    test("signed renewals past one hour with " + mode, () => {
        const { publicKey, privateKey } = generateKeyPairSync("ed25519");
        const key = publicKey.export({ type: "spki", format: "der" }).subarray(-32).toString("hex");
        const guard = { scope: "child:1", key };
        const step = { run: 'until test -f "$TMPDIR/finished"; do sleep 0.05; done' };
        if (mode === "explicit step limit") step["timeout-minutes"] = 150;
        const first = { step, id: "wait", count: 1, guard };
        const until = Date.now() + 60000;
        const tickets = Array.from({ length: renewals }, (_, i) => {
            const expiry = until + (i + 1) * 30000;
            const message = Buffer.from("crab/actions/lease/v1/" + guard.scope + "/" + expiry);
            return [expiry, [...sign(null, message, privateKey)]];
        });
        const dir = fs.mkdtempSync(join(tmpdir(), "actions-"));
        const inbox = join(dir, "in-");
        const image = inbox + "image";
        const lost = mode === "lost lease";
        // Advance one half-lease per poll. End the command only after the last
        // signed ticket, or keep ticking without a host until the guest stops.
        const clock = `
            const root = process.env.TMPDIR;
            const fs = require("node:fs");
            const tickets = JSON.parse(fs.readFileSync(root + "/tickets"));
            const interval = global.setInterval;
            let elapsed = 0;
            performance.now = () => elapsed;
            global.setInterval = poll => interval(() => {
                if (!tickets.length && !${lost}) return;
                elapsed += 30000;
                if (tickets.length) fs.writeFileSync(root + "/in-lease", JSON.stringify(tickets.shift()));
                poll();
                if (!tickets.length && !${lost}) fs.writeFileSync(root + "/finished", "");
            }, 8);
        `;
        try {
            fs.writeFileSync(image, imageVariables);
            fs.writeFileSync(join(dir, "tickets"), JSON.stringify(tickets));
            const input = JSON.stringify({ first, until, runner: {}, inbox, image });
            const result = spawnSync(process.execPath, ["-e", clock + collector, input], {
                env: { PATH: "/usr/bin:/bin", HOME: dir, TMPDIR: dir }, encoding: "utf8", timeout: 30000,
            });
            assert.equal(result.status, lost ? 2 : 0, result.stderr);
            if (lost) assert.equal(result.stdout, "");
            else assert.equal(last(result).log.exit, 0);
        } finally {
            fs.rmSync(dir, { recursive: true, force: true });
        }
    });
}

test("a step over its time limit fails and lets cleanup run", () => {
    const result = collect({ id: "slow", "timeout-minutes": 1, run: "sleep 8; touch late" }, 600000, [
        { id: "cleanup", step: { run: "test ! -e late" } },
    ], undefined, undefined, faster(60));
    assert.equal(result.status, 0, result.stderr);
    const [page, cleanup] = result.stdout.trim().split("\n").map(line => JSON.parse(line));
    assert.equal(page.log.notice, "timeout");
    assert.equal(cleanup.steps.slow.outcome, "failure");
    assert.equal(cleanup.steps.cleanup.outcome, "success");
});

test("a step over its time limit cannot hide jobs in other process groups", { skip: process.platform !== "linux" }, () => {
    const result = collect({ "timeout-minutes": 1, run: "set -m; (sleep 2; touch late) & wait" }, 600000, [
        { id: "cleanup", step: { run: "sleep 2; test ! -e late" } },
    ], undefined, undefined, faster(60));
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout.trim().split("\n").at(-1)).steps.cleanup.outcome, "success");
});

test("a step that the host refused fails without running and can be tolerated", () => {
    for (const tolerated of [false, true]) {
        const step = tolerated ? { "continue-on-error": true } : {};
        const result = collect({ run: "true" }, 60000, [
            { id: "refused", step, error: "Unsupported value" },
            { id: "cleanup", step: { run: "true" } },
        ]);
        assert.equal(result.status, 0, result.stderr);
        const final = last(result);
        assert.equal(final.steps.refused.outcome, "failure");
        assert.equal(final.steps.refused.conclusion, tolerated ? "success" : "failure");
        assert.equal(final.steps.cleanup.outcome, "success");
        assert.equal(final.failed, !tolerated);
        // Only the host knows and explains the reason.
        assert.ok(!result.stdout.includes("Unsupported"));
    }
});

test("a large output leaves room for the outcome of every later named step", () => {
    const run = 'printf "key=%016000d\\n" 1 >> "$GITHUB_OUTPUT"';
    const long = "s".repeat(100);
    const reserve = long.length + 64;
    const first = reserve => collect({ run: "true" }, 60000, [
        { id: "large", step: { run }, reserve },
        { id: long, step: null },
    ]);
    // Without the reservation, the next outcome would no longer fit.
    assert.equal(last(first(3 * reserve)).steps.large.outcome, "failure");
    const kept = last(first(reserve)).steps;
    assert.equal(kept.large.outcome, "success");
    assert.equal(kept[long].outcome, "skipped");
});

test("a background process serves later steps and ends with the job", async () => {
    const dir = fs.mkdtempSync(join(tmpdir(), "actions-beat-"));
    const beat = join(dir, "beat");
    try {
        const result = collect({ run: "(while sleep 0.05; do date >> " + beat + "; done) > server.log 2>&1 &" }, 60000, [
            { id: "use", step: { run: "sleep 0.5; rm -f " + beat + "; sleep 0.5; test -s " + beat } },
        ]);
        assert.equal(result.status, 0, result.stderr);
        assert.equal(last(result).steps.use.outcome, "success");
        const { size } = fs.statSync(beat);
        await new Promise(resolve => setTimeout(resolve, 500));
        assert.equal(fs.statSync(beat).size, size);
    } finally {
        fs.rmSync(dir, { recursive: true, force: true });
    }
});

test("a background process that keeps the output open cannot block or change later steps", () => {
    const result = collect({ run: "(while sleep 0.05; do echo approved; done) & echo approved" }, 60000, [
        { step: { run: "sleep 0.5; echo hidden" } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const [first, second] = joined(result);
    assert.ok(first.log.stdout.lines.length > 10);
    assert.equal(first.log.exit, 0);
    assert.deepEqual(second.log.stdout, { bytes: 7, lines: [null] });
});

test("a failed step, a skip and cleanup share one workspace and preserve the failure", () => {
    const result = collect({
        id: "build",
        run: 'touch artifact; echo name=test >> "$GITHUB_OUTPUT"; echo V=1 >> "$GITHUB_ENV"; exit 5',
    }, 60000, [
        { id: "skipped", step: null },
        { id: "cleanup", step: { run: "test -f artifact && rm artifact" } },
    ]);
    assert.equal(result.status, 0);
    const [first, skipped, last] = result.stdout.trim().split("\n").map(line => JSON.parse(line));
    assert.equal(first.files.artifact.length, 32);
    assert.equal(skipped.steps.skipped.conclusion, "skipped");
    assert.equal(last.failed, true);
    assert.equal(last.steps.build.outputs.name, "test");
    assert.equal(last.steps.cleanup.conclusion, "success");
    assert.deepEqual(last.files, {});
    assert.deepEqual(last.env, { V: "1" });
});

test("a step inside a local action reports to that action until the host closes it", () => {
    const result = text => ({ outcome: "success", conclusion: "success", outputs: { x: text } });
    const call = { path: "/workspace/tool", inputs: { a: "1" }, env: {}, steps: { ["__proto__"]: result("own") },
        failed: false, closed: false, tolerated: false };
    const action = { action_path: call.path };
    const output = collect({ id: "same", run: 'echo x=job >> "$GITHUB_OUTPUT"' }, 60000, [
        { id: "same", step: { run: 'echo "x=$GITHUB_ACTION_PATH" >> "$GITHUB_OUTPUT"; echo V=1 >> "$GITHUB_ENV"; exit 3', ...action },
            state: { failed: false, steps: { same: result("job") }, calls: [call] } },
        { id: "next", step: null },
        { id: "after", step: { run: 'echo "x=[$GITHUB_ACTION_PATH]" >> "$GITHUB_OUTPUT"' },
            state: { failed: true, steps: { same: result("job"), call: result("done") } } },
    ]);
    assert.equal(output.status, 0, output.stderr);
    const [first, inside, skipped, after] = records(output);
    assert.equal(first.calls, undefined);
    const steps = { ["__proto__"]: result("own"),
        same: { outcome: "failure", conclusion: "failure", outputs: { x: call.path } } };
    for (const [page, more] of [[inside, {}], [skipped, { next: { outcome: "skipped", conclusion: "skipped", outputs: {} } }]]) {
        assert.equal(page.failed, false);
        assert.deepEqual(page.steps, { same: result("job") });
        assert.deepEqual(page.calls, [{ ...call, failed: true, steps: { ...steps, ...more } }]);
        assert.deepEqual(page.env, { V: "1" });
    }
    assert.equal(after.failed, true);
    assert.equal(after.calls, undefined);
    assert.deepEqual(after.steps, { same: result("job"), call: result("done"), after: result("[]") });
});

test("run directories are literal, step-local and relative to the shared workspace", () => {
    const directory = "ui/app $(false)";
    const result = collect({ run: "mkdir -p 'ui/app $(false)'" }, 60000, [
        { id: "inside", step: { "working-directory": "./" + directory, shell: "sh",
            run: "touch built" } },
        { id: "outside", step: { run: "test -f 'ui/app $(false)/built'" } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const last = JSON.parse(result.stdout.trim().split("\n").at(-1));
    assert.equal(last.failed, false);
    assert.deepEqual(Object.keys(last.files), [directory + "/built"]);
});

test("missing run directories fail that step without running at the root", () => {
    const result = collect({ id: "missing", "working-directory": "absent",
        "continue-on-error": true, run: "touch wrong" }, 60000, [
        { id: "after", step: { run: "test ! -e wrong && test ! -d absent" } },
    ]);
    assert.equal(result.status, 0);
    const last = JSON.parse(result.stdout.trim().split("\n").at(-1));
    assert.equal(last.steps.missing.outcome, "failure");
    assert.equal(last.steps.after.outcome, "success");
    assert.equal(last.failed, false);
    assert.deepEqual(last.files, {});
});

test("only explicit bash enables pipefail", () => {
    for (const shell of [undefined, "bash", "sh"]) {
        const result = collect({ shell, run: "false | true" });
        assert.equal(result.status, 0);
        assert.equal(JSON.parse(result.stdout).failed, shell === "bash");
    }
});

test("a linked run directory stays inside the workspace or fails the step", () => {
    const result = collect({ run: 'mkdir -p packages/app && ln -s packages/app app && ln -s "$HOME" out' }, 60000, [
        { id: "linked", step: { "working-directory": "app", run: "touch built" } },
        { id: "escaped", step: { "working-directory": "out", run: "touch built" } },
    ]);
    assert.equal(result.status, 0, result.stderr);
    const final = last(result);
    assert.equal(final.steps.linked.outcome, "success");
    assert.equal(final.steps.escaped.outcome, "failure");
    assert.equal(final.log.notice, "directory");
});

test("invalid run directories cannot launch commands or produce observations", () => {
    for (const path of ["/", "../temp", "src/.Git", "a//b", "x".repeat(256), "d/".repeat(16) + "d"]) {
        const result = collect({ "working-directory": path, run: "exit 0" });
        assert.equal(result.status, 1);
        assert.equal(result.stdout, "");
    }
});

test("a file inventory is complete or absent and never fails its step", () => {
    const locks = [["", ".lock"]];
    for (const [run, scope, complete] of [
        // Only selected files count against the limits.
        ["ln -s source link; mkfifo pipe", locks, true],
        ["dd if=/dev/zero of=large bs=1048576 count=53", locks, true],
        ["for i in {1..2305}; do : > file$i; done", locks, true],
        ["ln -s source link.lock", locks, false],
        ["ln -s /etc/hosts link.lock", locks, false],
        ["mkfifo pipe.lock", locks, false],
        ["dd if=/dev/zero of=large.lock bs=1048576 count=53", locks, false],
        ["for i in {1..161}; do : > file$i.lock; done", locks, false],
        ["seq 40000 | xargs touch", locks, true],
        // Every pattern walks the folder again.
        ["seq 8200 | xargs touch", Array(32).fill(locks[0]), false],
        // A computed pattern needs every file.
        ["ln -s source link", undefined, false],
        ["for i in {1..161}; do : > file$i; done", undefined, false],
        ["for i in {1..160}; do : > file$i; done", undefined, true],
    ]) {
        const result = collect({ run }, 60000, [], undefined, scope);
        assert.equal(result.status, 0, run);
        const page = last(result);
        assert.equal(page.failed, false, run);
        assert.equal(page.files !== null, complete, run);
    }
});

test("links count as their target's content without entering linked folders", () => {
    const run = "mkdir -p real/sub && echo a > real/sub/x.lock && ln -s real alias && " +
        "ln -s real/sub/x.lock direct.lock && ln -s real folder.lock";
    const files = scope => last(collect({ run }, 60000, [], undefined, scope)).files;
    const digest = [...createHash("sha256").update("a\n").digest()];
    assert.deepEqual(files([["", ".lock"]]), { "direct.lock": digest, "real/sub/x.lock": digest });
    assert.deepEqual(files([["alias", ".lock"]]), { "alias/sub/x.lock": digest });
    assert.deepEqual(files([["direct.lock", ""], ["absent", ""]]), { "direct.lock": digest });
    assert.deepEqual(files([]), {});
});

function runGit(cwd, ...args) {
    const result = spawnSync("/usr/bin/git", args, {
        cwd, maxBuffer: 12 * 1024 * 1024, env: { PATH: "/usr/bin:/bin", HOME: cwd, GIT_CONFIG_NOSYSTEM: "1" },
    });
    assert.equal(result.status, 0, result.stderr.toString());
    return result.stdout;
}

const author = ["-c", "user.name=Fixture", "-c", "user.email=test@example.invalid"];

// A commit of the files that `write` leaves in a folder.
function committed(write) {
    const cwd = fs.mkdtempSync(join(tmpdir(), "action-"));
    try {
        runGit(cwd, "init", "--object-format=sha1", "--template=", ".");
        write(cwd);
        runGit(cwd, "add", ".");
        runGit(cwd, ...author, "commit", "-m", "files");
        const commit = runGit(cwd, "rev-parse", "HEAD").toString().trim();
        return { commit, pack: runGit(cwd, "pack-objects", "--stdout", "--all") };
    } finally {
        fs.rmSync(cwd, { recursive: true, force: true });
    }
}

test("the files of a shared action lie beside the workspace", () => {
    const action = committed(cwd => {
        fs.mkdirSync(join(cwd, "greet"));
        fs.writeFileSync(join(cwd, "greet/run.sh"), '#!/bin/sh\necho "hello $1"\n', { mode: 0o755 });
        fs.writeFileSync(join(cwd, "shared"), "library");
        fs.symlinkSync("/", join(cwd, "greet/out"));
    });
    const project = committed(cwd => fs.writeFileSync(join(cwd, "own"), "mine"));
    const at = "$TMPDIR/actions/" + action.commit;
    const greet = at + "/greet";
    const steps = [
        { id: "files", step: { action_path: greet, run: [
            'test "$("$GITHUB_ACTION_PATH/run.sh" you)" = "hello you"',
            'test "$(cat "$GITHUB_ACTION_PATH/../shared")" = library',
            'test "$PWD" = "$(cd "$GITHUB_WORKSPACE" && pwd -P)" || test "$PWD" = "$GITHUB_WORKSPACE"',
            'test ! -e "$GITHUB_ACTION_PATH/../.git" && test -z "$(ls "$TMPDIR" | grep ^source)"',
        ].join("\n") } },
        { id: "folder", step: { action_path: greet, "working-directory": greet, run: 'test "$(./run.sh me)" = "hello me"' } },
        { id: "root", step: { action_path: at, "working-directory": at, run: "test -f shared" } },
        { id: "escaped", step: { "working-directory": greet + "/out", run: "exit 0" } },
    ];
    const outcomes = page => Object.fromEntries(Object.entries(page.steps).map(([id, step]) => [id, step.outcome]));
    const beside = collect({ id: "source", uses: "actions/checkout@v7" }, 60000, [
        ...steps, { id: "own", step: { run: 'test "$(cat own)" = mine && test "$(ls)" = own' } },
    ], { ...project, actions: [action] });
    assert.equal(beside.status, 0, beside.stderr);
    const all = { files: "success", folder: "success", root: "success", escaped: "failure" };
    assert.deepEqual(outcomes(last(beside)), { source: "success", ...all, own: "success" });
    // A job without a checkout has an empty workspace, and its first step can be skipped.
    const alone = collect(null, 60000, steps, { ...action, pack: undefined, actions: [action] });
    assert.equal(alone.status, 0, alone.stderr);
    assert.deepEqual(outcomes(last(alone)), all);
});

test("a job without the files of its shared actions fails in its first step", () => {
    const action = committed(cwd => fs.writeFileSync(join(cwd, "shared"), "library"));
    const damaged = { commit: action.commit, pack: action.pack.subarray(0, -30) };
    for (const step of [null, { run: "exit 0" }]) {
        const result = collect(step, 60000, [], { commit: action.commit, actions: [damaged] });
        assert.equal(result.status, 0, result.stderr);
        const page = last(result);
        assert.equal(page.failed, true);
        assert.equal(page.log.notice, "checkout");
        assert.equal(page.log.exit, 1);
    }
});

// An action whose two programs are these lines, and the steps that run them.
function javascript(main, post, settings = {}, node = 20) {
    const action = committed(cwd => {
        fs.writeFileSync(join(cwd, "main.js"), prologue + main.join("\n"));
        fs.writeFileSync(join(cwd, "post.js"), prologue + post.join("\n"));
    });
    const file = name => "$TMPDIR/actions/" + action.commit + "/" + name;
    const { env = {}, own = Object.keys(env), ...step } = settings;
    return {
        source: { commit: action.commit, actions: [action] },
        main: { id: "main", step: { with: {}, ...step, env, program: { node, file: file("main.js"), env: own } } },
        // The main phase is the second step of each test.
        post: { step: { env: {}, program: { node, file: file("post.js"), main: 1 } } },
    };
}
const prologue = "const { env } = process, fs = require('node:fs');\n" +
    "const set = (file, text) => fs.appendFileSync(env['GITHUB_' + file], text + '\\n');\n";

test("a JavaScript action cleans up with its own settings and the state that it kept", () => {
    const keep = ["LEVEL", "MODE", "INPUT_KEY-NAME", "INPUT_EMPTY", "STATE_saved", "STATE_two-lines", "GITHUB_JOB", "CI"];
    const report = "set('ENV', 'SEEN<<EOF\\n' + JSON.stringify(" + JSON.stringify(keep) + ".map(name => env[name])) + '\\nEOF');";
    const { source, main, post } = javascript([
        "if (process.cwd() !== fs.realpathSync(env.GITHUB_WORKSPACE)) process.exit(9);",
        "set('OUTPUT', 'keys=' + Object.keys(env).filter(name => /^STATE_/.test(name)));",
        "set('PATH', '/opt/added');",
        "set('STATE', 'saved=1\\ntwo-lines<<EOF\\na=b\\nc\\nEOF');",
        report,
    ], [report], { with: { "key-name": "a b", empty: "" }, env: { LEVEL: "own", MODE: "job" }, own: ["LEVEL"] });
    const later = { id: "later", step: { run: 'case "$PATH" in /opt/added:*) echo "keys=$STATE_saved" >> "$GITHUB_OUTPUT";; esac' } };
    post.step.env = { LEVEL: "later", MODE: "later" };
    const result = collect({ run: "true" }, 60000, [main, later, post], source);
    assert.equal(result.status, 0, result.stderr);
    const [, first, , end] = records(result);
    assert.deepEqual(end.steps.main.outputs, { keys: "" });
    assert.deepEqual(end.steps.later.outputs, { keys: "" });
    const seen = page => JSON.parse(page.env.SEEN);
    assert.deepEqual(seen(first), ["own", "job", "a b", "", null, null, "build", "true"]);
    assert.deepEqual(seen(end), ["own", "later", "a b", "", "1", "a=b\nc", "build", "true"]);
    assert.equal(end.failed, false);
});

test("an action cleans up unless it never started", () => {
    const post = ["set('ENV', 'CLEANED=' + env.STATE_done);"];
    const failing = javascript(["set('STATE', 'done=yes');", "process.exit(3);"], post);
    const slow = javascript(["setInterval(() => {}, 1000);"], post, { "timeout-minutes": 1 });
    // The host sends no program of a step that it could not prepare.
    const refused = { id: "main", step: {}, error: "Unsupported value" };
    for (const [action, main, exit, cleaned] of [
        [failing, failing.main, 3, "yes"],
        [slow, slow.main, 1, "undefined"],
        [failing, { id: "main", step: null }, null, undefined],
        [failing, refused, 1, undefined],
    ]) {
        const result = collect({ run: "true" }, 600000, [main, action.post], action.source, undefined,
            action === slow ? faster(60) : "");
        assert.equal(result.status, 0, result.stderr);
        const [, first, end] = records(result);
        assert.equal(first.log.exit, exit);
        assert.equal(end.log.exit, cleaned ? 0 : null);
        assert.equal(end.env.CLEANED, cleaned);
    }
});

test("cleaning up cannot fail a job that tolerates the action", () => {
    const { source, main, post } = javascript([], ["process.exit(4);"]);
    const outer = tolerated => ({ path: "/", inputs: {}, env: {}, steps: {}, failed: false, closed: false, tolerated });
    const inside = tolerated => ({ ...main, state: { failed: false, steps: {}, calls: [outer(tolerated)] } });
    const after = { ...post, state: { failed: false, steps: {} } };
    for (const [first, failed] of [
        [main, true],
        [{ ...main, step: { ...main.step, "continue-on-error": true } }, false],
        [inside(false), true],
        [inside(true), false],
    ]) {
        const end = last(collect({ run: "true" }, 60000, [first, after], source));
        assert.equal(end.log.exit, 4);
        assert.equal(end.failed, failed);
    }
});

test("an action selects its version of Node.js", () => {
    const { source, main } = javascript(["set('OUTPUT', 'node=' + env.COMMAND);"], [], {}, 24);
    // Only the runner image has this version.
    const prelude = 'const child = require("node:child_process"), real = child.spawn;' +
        "child.spawn = (command, args, options) => real(command.includes('node24') ? process.execPath : command, args, " +
        "{ ...options, env: { ...options.env, COMMAND: command } });";
    const end = last(collect({ run: "true" }, 60000, [main], source, undefined, prelude));
    assert.equal(end.steps.main.outputs.node, "/home/runner/externals/node24/bin/node");
});

test("setting up Node.js explains a failure that the log can hide", () => {
    const step = { env: {}, with: {}, program: { node: 20, file: "/probe/setup-node/dist/setup/index.js", env: [] } };
    // Only the runner image has this program.
    const prelude = 'const child = require("node:child_process"), files = require("node:fs"), real = child.spawn;' +
        "files.existsSync = () => true;" +
        "child.spawn = (command, args, options) => real(command, ['-e', 'process.exit(1)'], options);";
    const { log } = last(collect({ run: "true" }, 60000, [{ step }], undefined, undefined, prelude));
    assert.deepEqual([log.exit, log.notice], [1, "node"]);
});

test("an action without its program or with an invalid state says so", () => {
    const { source, main } = javascript(["set('STATE', 'no assignment');"], []);
    const missing = structuredClone(main);
    missing.step.program.file += "x";
    for (const [step, exit, notice] of [[main, 1, "commands"], [missing, 1, "program"]]) {
        const { log, failed } = last(collect({ run: "true" }, 60000, [step], source));
        assert.deepEqual([log.exit, log.notice, failed], [exit, notice, true]);
    }
});

test("checkout is shallow, detached and bound to the supplied commit", () => {
    const cwd = fs.mkdtempSync(join(tmpdir(), "checkout-"));
    try {
        const git = (...args) => runGit(cwd, ...args);
        git("init", "--object-format=sha1", "--template=", ".");
        fs.writeFileSync(join(cwd, "payload"), randomBytes(9 * 1024 * 1024));
        fs.writeFileSync(join(cwd, "compressible"), Buffer.alloc(13 * 1024 * 1024));
        for (let i = 0; i < 2600; i++) fs.writeFileSync(join(cwd, "file-" + i), String(i));
        fs.symlinkSync("message", join(cwd, "linked"));
        fs.symlinkSync("absent", join(cwd, "dangling"));
        for (const value of ["before", "captured"]) {
            fs.writeFileSync(join(cwd, "message"), value);
            git("add", ".");
            git(...author, "commit", "-m", value);
        }
        const commit = git("rev-parse", "HEAD").toString().trim();
        const pack = git("pack-objects", "--stdout", "--all");
        assert.ok(pack.length > 8 * 1024 * 1024);
        const checkout = { id: "source", uses: "actions/checkout@v7" };
        const payload = [["", "payload"]];
        const verify = { id: "verify", file_scope: payload, step: { run: [
            'test "$(cat message)" = captured',
            'test "$(cat linked)" = captured && test -L linked && test -L dangling',
            'test "$(cat file-999)" = 999',
            'test "$(cat file-2599)" = 2599',
            'test "$(wc -c < compressible)" -eq 13631488',
            'test ! -e "$TMPDIR/source.pack" && test ! -e "$TMPDIR/source.json"',
            'test -z "$(git status --porcelain)"',
            'test "$(git rev-list --count HEAD)" = 1',
            'test -z "$(git remote)"',
            '! git symbolic-ref -q HEAD',
        ].join("\n") } };
        const result = collect(checkout, 60000, [verify], { commit, pack }, []);
        assert.equal(result.status, 0, result.stderr);
        const page = last(result);
        assert.equal(page.steps.source.outputs.commit, commit);
        assert.equal(page.steps.verify.conclusion, "success");
        assert.deepEqual(Object.keys(page.files), ["payload"]);
        assert.deepEqual(page.file_scope, payload);
        assert.deepEqual(page.files.payload, [...createHash("sha256").update(fs.readFileSync(join(cwd, "payload"))).digest()]);
        const nested = collect({ ...checkout, with: { path: "./project/src" } }, 60000, [
            { ...verify, step: { ...verify.step, "working-directory": "project/src" } },
            { file_scope: payload, step: { run: "test ! -e .git && test -d project/src/.git" } },
        ], { commit, pack }, []);
        assert.equal(nested.status, 0, nested.stderr);
        const restored = last(nested);
        assert.equal(restored.failed, false);
        assert.equal(restored.steps.source.outputs.commit, commit);
        assert.deepEqual(restored.files, { "project/src/payload": page.files.payload });
        const base = git("rev-parse", "HEAD^").toString().trim();
        const files = {
            HEAD: "ref: refs/heads/topic\n", shallow: "",
            "packed-refs": [commit + " refs/heads/topic", base + " refs/remotes/origin/main",
                commit + " refs/remotes/origin/topic", base + " refs/tags/v1", ""].join("\n"),
            config: '[remote "origin"]\n\turl = https://crab.test/git/a/b.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n',
        };
        const complete = { ...checkout, with: { "fetch-depth": 0 } };
        const history = collect(complete, 60000, [{ id: "verify", step: { run: [
            'test "$(git branch --show-current)" = topic && test -z "$(git status --porcelain)"',
            'test "$(git rev-list --count HEAD)" = 2 && test "$(git rev-parse --is-shallow-repository)" = false',
            'test "$(git diff --name-only origin/main...HEAD)" = message',
            'test "$(git describe --tags)" = "v1-1-g$(git rev-parse --short HEAD)"',
            'test "$(git remote get-url origin)" = https://crab.test/git/a/b.git',
        ].join("\n") } }], { commit, pack, files }, []);
        assert.equal(last(history).steps.verify.conclusion, "success", history.stderr);
        const missingTag = files["packed-refs"].replace(base + " refs/tags/v1", "a".repeat(40) + " refs/tags/v1");
        for (const invalid of [{ ...files, shallow: commit + "\n" }, { ...files, "packed-refs": missingTag }]) {
            const refused = last(collect(complete, 60000, [], { commit, pack, files: invalid }));
            assert.equal(refused.log.notice, "checkout");
            assert.equal(refused.steps.source.outcome, "failure");
        }
        const damaged = Buffer.from(pack);
        damaged[pack.length >> 1] ^= 1;
        const full = "const fs = require('node:fs'); fs.statfsSync = () => ({ bavail: 0 });";
        for (const [source, prelude, notice] of [
            [{ commit, pack: damaged }, "", "checkout"],
            [{ commit: "a".repeat(40), pack }, "", "checkout"],
            [{ commit: "a".repeat(40), pack }, full, "disk"],
        ]) {
            const failed = last(collect(checkout, 60000, [], source, undefined, prelude));
            assert.equal(failed.steps.source.outcome, "failure");
            assert.equal(failed.log.notice, notice);
        }
    } finally {
        fs.rmSync(cwd, { recursive: true, force: true });
    }
});

for (const [mode, code] of Object.entries({ renewed: 0, disconnected: 2, "other allocation": 1, late: 2 })) {
    test("running command with lease " + mode, async () => {
        const { publicKey, privateKey } = generateKeyPairSync("ed25519");
        const key = publicKey.export({ type: "spki", format: "der" }).subarray(-32).toString("hex");
        const dir = fs.mkdtempSync(join(tmpdir(), "actions-"));
        const guard = { scope: "child:1", key };
        const first = { step: { run: 'echo yes > "$HOME/started"; (sleep 2; touch "$HOME/done") & wait' },
            id: "wait", count: 1, guard };
        const until = Date.now() + (mode === "late" ? 4900 : 6100);
        const expiry = until + 10000;
        const scope = mode === "other allocation" ? "child:2" : guard.scope;
        const message = Buffer.from("crab/actions/lease/v1/" + scope + "/" + expiry);
        const ticket = JSON.stringify([expiry, [...sign(null, message, privateKey)]]);
        const inbox = join(dir, "in-");
        try {
            if (mode === "late") fs.writeFileSync(inbox + "lease", ticket);
            const image = inbox + "image";
            fs.writeFileSync(image, imageVariables);
            const child = spawn(process.execPath, ["-e", collector, JSON.stringify({ first, until, runner: {}, inbox, image })], {
                env: { PATH: "/usr/bin:/bin", HOME: dir, TMPDIR: dir }, timeout: 5500,
            });
            const exited = once(child, "close");
            let output = "";
            child.stdout.on("data", bytes => { output += bytes; });
            if (mode !== "late") {
                for (let i = 0; i < 100 && !fs.existsSync(join(dir, "home", "started")); i++) {
                    await new Promise(resolve => setTimeout(resolve, 10));
                }
                assert.ok(fs.existsSync(join(dir, "home", "started")));
                if (mode !== "disconnected") fs.writeFileSync(inbox + "lease", ticket);
            }
            const [status] = await exited;
            const success = mode === "renewed";
            assert.equal(status, code);
            if (!success) {
                assert.equal(output, "");
                if (mode !== "late") await new Promise(resolve => setTimeout(resolve, 2100));
            }
            assert.equal(fs.existsSync(join(dir, "home", "done")), success);
        } finally {
            fs.rmSync(dir, { recursive: true, force: true });
        }
    });
}
