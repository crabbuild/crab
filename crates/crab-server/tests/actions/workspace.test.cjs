const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const test = require("node:test");

const collector = fs.readFileSync(join(__dirname, "../../src/cells/shell.cjs"), "utf8");

function collect(step, ttl = 60000) {
    const dir = fs.mkdtempSync(join(tmpdir(), "actions-"));
    try {
        const input = JSON.stringify({ step, until: Date.now() + ttl, runner: { os: "Linux" } });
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
