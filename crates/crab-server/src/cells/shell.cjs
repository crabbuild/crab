// Runs inside the enrolled image. Only a bounded observation goes to the
// managed stdout stream. The command never receives the signing key.
"use strict";
const fs = require("node:fs");
const { join } = require("node:path");
const { createHash } = require("node:crypto");
const { spawnSync } = require("node:child_process");
const { first, until, runner } = JSON.parse(process.argv[1]);
const root = fs.mkdtempSync(join(process.env.TMPDIR, "crab-"));
const workspace = join(root, "workspace");
fs.mkdirSync(workspace);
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

let files, count;
let checkedOut = false;
function inventory(dir, depth) {
    requireValid(depth <= 8);
    const stream = fs.opendirSync(join(workspace, dir));
    try {
        let entry;
        while ((entry = stream.readSync())) {
            const file = join(dir, entry.name);
            if (checkedOut && file === ".git" && entry.isDirectory()) continue;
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

// A slot is written only after the parent persists the previous observation
// and verifies the lease again. Each rename publishes a complete slot.
function receive(index) {
    const slot = join(process.env.TMPDIR, "step-" + index);
    while (Date.now() < until - 5000) {
        if (fs.existsSync(slot)) {
            const data = read(slot, 65536);
            if (data.at(-1) === 10) return JSON.parse(data);
        }
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 100);
    }
    throw new Error("step authorization timed out");
}

function run(command, args, env, input) {
    const timeout = Math.min(30000, until - Date.now() - 5000);
    requireValid(timeout > 0);
    const child = spawnSync(command, args, {
        cwd: workspace, timeout, killSignal: "SIGKILL", env, input,
        stdio: [input ? "pipe" : "ignore", "ignore", "ignore"],
    });
    requireValid(!child.error && child.status !== null);
    return child.status;
}

let bin;
function execute(step, index, output, environment) {
    if (step.uses?.startsWith("actions/checkout@")) {
        // A self-contained shallow pack contains only this approved tree.
        // Disable templates, local filters and network fallback.
        const { commit, pack } = first.source;
        requireValid(index === 0 && /^[0-9a-f]{40}$/.test(commit));
        const git = (args, input) => requireValid(run("/usr/bin/git", args, {
            ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null",
            GIT_ALLOW_PROTOCOL: "", GIT_TERMINAL_PROMPT: "0",
        }, input) === 0);
        git(["init", "--quiet", "--template=", "--object-format=sha1"]);
        git(["index-pack", "--stdin"], Buffer.from(pack, "base64"));
        fs.writeFileSync(join(workspace, ".git/shallow"), commit + "\n");
        git(["checkout", "--quiet", "--detach", commit]);
        checkedOut = true;
        fs.writeFileSync(output, "commit=" + commit + "\n");
        return 0;
    }
    const env = { ...process.env, ...step.env, GITHUB_WORKSPACE: workspace,
        GITHUB_OUTPUT: output, GITHUB_ENV: environment };
    if (bin) env.PATH = bin + ":" + env.PATH;
    if (step.uses?.startsWith("actions/setup-node@")) {
        requireValid(String(step.with["node-version"]) === "22");
        const path = join(root, "path-" + index);
        fs.writeFileSync(path, "");
        const status = run("/probe/runtime/bin/node", ["/probe/setup-node/dist/setup/index.js"], {
            ...env, GITHUB_PATH: path, RUNNER_TEMP: root, RUNNER_TOOL_CACHE: "/probe/cache/tool_cache",
            "INPUT_NODE-VERSION": "22", INPUT_ARCHITECTURE: process.arch,
        });
        if (status === 0) {
            const tool = "/probe/cache/tool_cache/node/22.24.0/" + process.arch + "/bin";
            requireValid(read(path, 512).toString().trim() === tool);
            const value = read(output, 2048).toString();
            const version = /^node-version<<(ghadelimiter_[a-f0-9-]+)\n(v22\.24\.0)\n\1\n$/.exec(value);
            requireValid(version);
            bin = tool;
            fs.writeFileSync(output, "node-version=" + version[2] + "\n");
        }
        return status;
    }
    const shell = step.shell || "bash";
    requireValid(typeof step.run === "string" && (shell === "bash" || shell === "sh"));
    const args = shell === "bash" ? ["--noprofile", "--norc", "-eo", "pipefail"] : ["-e"];
    return run("/bin/" + shell, [...args, "-c", step.run], env);
}

let failed = false;
const steps = Object.create(null);
const env = Object.create(null);
requireValid(Number.isInteger(first.count) && first.count >= 1 && first.count <= 8);
for (let index = 0; index < first.count; index++) {
    const { step, id } = index === 0 ? first : receive(index);
    if (!step) {
        if (id) steps[id] = { outcome: "skipped", conclusion: "skipped", outputs: {} };
    } else {
        const output = join(root, "output-" + index);
        const environment = join(root, "env-" + index);
        fs.writeFileSync(output, "");
        fs.writeFileSync(environment, "");
        const status = execute(step, index, output, environment);
        const outcome = status === 0 ? "success" : "failure";
        const conclusion = status !== 0 && !step["continue-on-error"] ? "failure" : "success";
        failed ||= conclusion === "failure";
        if (id) steps[id] = { outcome, conclusion, outputs: entries(output) };
        for (const [key, value] of Object.entries(entries(environment))) {
            requireValid(!/^(GITHUB_|RUNNER_|NODE_OPTIONS$)/i.test(key));
            env[key] = value;
        }
    }
    files = Object.create(null);
    count = bytes = 0;
    inventory("", 0);
    const body = JSON.stringify({ failed, steps, env, runner, files });
    requireValid(Date.now() < until && Buffer.byteLength(body) <= 2048);
    fs.writeSync(1, body + "\n");
}
