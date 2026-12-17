// Runs inside the enrolled image. Only a bounded observation goes to the
// managed stdout stream. The command never receives the signing key.
"use strict";
const fs = require("node:fs");
const { join } = require("node:path");
const { createHash } = require("node:crypto");
const { spawnSync } = require("node:child_process");
const { step, until, runner } = JSON.parse(process.argv[1]);
const root = fs.mkdtempSync(join(process.env.TMPDIR, "crab-"));
const workspace = join(root, "workspace");
fs.mkdirSync(workspace);
const output = join(root, "output");
const environment = join(root, "env");
fs.writeFileSync(output, "");
fs.writeFileSync(environment, "");

function requireValid(condition) {
    if (!condition) throw new Error("incomplete Actions observation");
}

let bytes = 0;
function read(path, limit) {
    const fd = fs.openSync(path, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK);
    try {
        const stat = fs.fstatSync(fd);
        requireValid(stat.isFile() && stat.size <= limit);
        const data = Buffer.alloc(stat.size);
        requireValid(fs.readSync(fd, data) === data.length && fs.fstatSync(fd).size === data.length);
        return data;
    } finally {
        fs.closeSync(fd);
    }
}

function entries(path) {
    const values = Object.create(null);
    for (const line of new TextDecoder("utf8", { fatal: true }).decode(read(path, 2048)).split(/\r?\n/)) {
        if (!line) continue;
        const i = line.indexOf("=");
        requireValid(i > 0 && /^[a-zA-Z_][a-zA-Z_0-9-]*$/.test(line.slice(0, i)) && !line.includes("\0"));
        values[line.slice(0, i)] = line.slice(i + 1);
    }
    return values;
}

const files = Object.create(null);
let count = 0;
function inventory(dir, depth) {
    requireValid(depth <= 8);
    const stream = fs.opendirSync(join(workspace, dir));
    try {
        let entry;
        while ((entry = stream.readSync())) {
            const file = join(dir, entry.name);
            requireValid(++count <= 64 && !/[\\:\x00-\x1f\ufffd]/.test(file) && entry.name.toLowerCase() !== ".git");
            if (entry.isDirectory()) inventory(file, depth + 1);
            else {
                requireValid(entry.isFile());
                const data = read(join(workspace, file), 4 * 1024 * 1024 - bytes);
                bytes += data.length;
                files[file] = [...createHash("sha256").update(data).digest()];
            }
        }
    } finally {
        stream.closeSync();
    }
}

let failed = false;
const steps = Object.create(null);
if (step) {
    const shell = step.shell || "bash";
    requireValid(shell === "bash" || shell === "sh");
    const args = shell === "bash" ? ["--noprofile", "--norc", "-eo", "pipefail"] : ["-e"];
    const timeout = Math.min(30000, until - Date.now() - 5000);
    requireValid(timeout > 0);
    const child = spawnSync("/bin/" + shell, [...args, "-c", step.run], {
        cwd: workspace, timeout, killSignal: "SIGKILL", stdio: "ignore",
        env: { ...process.env, ...step.env, GITHUB_WORKSPACE: workspace,
            GITHUB_OUTPUT: output, GITHUB_ENV: environment }
    });
    requireValid(!child.error && child.status !== null);
    const outcome = child.status === 0 ? "success" : "failure";
    failed = child.status !== 0 && !step["continue-on-error"];
    if (step.id) steps[step.id] = { outcome, conclusion: failed ? "failure" : "success", outputs: entries(output) };
}
inventory("", 0);
const body = JSON.stringify({ failed, steps, env: entries(environment), runner, files });
requireValid(Date.now() < until && Buffer.byteLength(body) <= 2048);
process.stdout.write(body);
