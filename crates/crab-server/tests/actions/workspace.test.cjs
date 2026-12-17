const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const test = require("node:test");

const collector = fs.readFileSync(join(__dirname, "../../src/cells/shell.cjs"), "utf8");

function collect(step, ttl = 60000, following = [], source) {
    const dir = fs.mkdtempSync(join(tmpdir(), "actions-"));
    try {
        for (const [i, instruction] of following.entries()) {
            fs.writeFileSync(join(dir, "step-" + (i + 1)), JSON.stringify(instruction) + "\n");
        }
        const first = { step, id: step?.id, count: following.length + 1, source };
        const input = JSON.stringify({ first, until: Date.now() + ttl, runner: { os: "Linux" } });
        return spawnSync(process.execPath, ["-e", collector, input], {
            env: { PATH: "/usr/bin:/bin", HOME: dir, TMPDIR: dir },
            encoding: "utf8", timeout: 10000,
        });
    } finally {
        fs.rmSync(dir, { recursive: true, force: true });
    }
}

test("a tolerated failure preserves outcome and excludes command logs", () => {
    const result = collect({
        id: "build", "continue-on-error": true,
        run: 'echo diagnostic; echo log >&2; echo name=value >> "$GITHUB_OUTPUT"; exit 23',
    });
    assert.equal(result.status, 0);
    assert.equal(result.stderr, "");
    assert.deepEqual(JSON.parse(result.stdout), {
        failed: false, env: {}, files: {}, runner: { os: "Linux" },
        steps: { build: { outcome: "failure", conclusion: "success", outputs: { name: "value" } } },
    });
});

test("a skipped step observes an empty workspace", () => {
    const result = collect(null);
    assert.equal(result.status, 0);
    assert.deepEqual(JSON.parse(result.stdout).files, {});
});

for (const [reason, run, ttl] of [
    ["reserved environment variable", 'echo GITHUB_PATH=x > "$GITHUB_ENV"'],
    ["expired lease", "echo too-late", 0],
    ["symlink", "ln -s source link"],
    ["incomplete output", 'echo malformed > "$GITHUB_OUTPUT"'],
    ["oversized file", "dd if=/dev/zero of=large bs=1048576 count=5"],
    ["oversized observation", "for i in {1..30}; do echo data > file$i; done"],
]) {
    test("rejects " + reason + " without a partial report", () => {
        const result = collect({ id: "test", run }, ttl);
        assert.equal(result.status, 1);
        assert.equal(result.stdout, "");
    });
}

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

test("checkout is shallow, detached and bound to the supplied commit", () => {
    const cwd = fs.mkdtempSync(join(tmpdir(), "checkout-"));
    try {
        function git(...args) {
            const result = spawnSync("/usr/bin/git", args, {
                cwd, env: { PATH: "/usr/bin:/bin", HOME: cwd, GIT_CONFIG_NOSYSTEM: "1" },
            });
            assert.equal(result.status, 0, result.stderr.toString());
            return result.stdout;
        }
        git("init", "--object-format=sha1", "--template=", ".");
        for (const value of ["before", "captured"]) {
            fs.writeFileSync(join(cwd, "message"), value);
            git("add", "message");
            git("-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", "commit", "-m", value);
        }
        const commit = git("rev-parse", "HEAD").toString().trim();
        const pack = git("pack-objects", "--stdout", "--all").toString("base64");
        const checkout = { id: "source", uses: "actions/checkout@v4" };
        const verify = { id: "verify", step: { run: [
            'test "$(cat message)" = captured',
            'test "$(git rev-list --count HEAD)" = 1',
            'test -z "$(git remote)"',
            '! git symbolic-ref -q HEAD',
        ].join("\n") } };
        const result = collect(checkout, 60000, [verify], { commit, pack });
        assert.equal(result.status, 0, result.stderr);
        const last = JSON.parse(result.stdout.trim().split("\n").at(-1));
        assert.equal(last.steps.source.outputs.commit, commit);
        assert.equal(last.steps.verify.conclusion, "success");
        assert.deepEqual(Object.keys(last.files), ["message"]);
        const wrong = collect(checkout, 60000, [], { commit: "a".repeat(40), pack });
        assert.equal(wrong.status, 1);
        assert.equal(wrong.stdout, "");
    } finally {
        fs.rmSync(cwd, { recursive: true, force: true });
    }
});
