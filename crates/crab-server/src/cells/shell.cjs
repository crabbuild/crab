// Runs inside the enrolled image. Only a bounded observation goes to the
// managed stdout stream. The command never receives the signing key.
"use strict";
const fs = require("node:fs");
const { join } = require("node:path");
const { createHash } = require("node:crypto");
const { spawn } = require("node:child_process");
const { first, runner, until: initial } = JSON.parse(process.argv[1]);
const started = performance.now();
const epoch = Date.now();
let until = initial;
let stepDeadline = Infinity;
const ticket = join(process.env.TMPDIR, "lease");
const root = fs.mkdtempSync(join(process.env.TMPDIR, "crab-"));
// The host's isolated artifact reader addresses the same per-job workspace.
const workspace = join(process.env.TMPDIR, "workspace");
// Keep workflow temporary files away from lease tickets, file commands
// and staged chunks. Both roots live only for this sandbox generation.
const runnerTemp = join(process.env.TMPDIR, "temp");
const home = join(process.env.TMPDIR, "home");
fs.mkdirSync(home, { mode: 0o700 });
process.env.HOME = home;
fs.mkdirSync(runnerTemp);
fs.mkdirSync(workspace);
const workspaceRoot = fs.realpathSync.native(workspace);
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

function commandLines(path) {
    const text = new TextDecoder("utf8", { fatal: true }).decode(read(path, 2048));
    requireValid(!text.includes("\0"));
    return text.split(/\r?\n/);
}

function entries(path) {
    const values = Object.create(null);
    const lines = commandLines(path);
    for (let i = 0; i < lines.length; i++) {
        if (!lines[i]) continue;
        const match = /^([a-zA-Z_][a-zA-Z_0-9-]*)(=|<<)(.*)$/s.exec(lines[i]);
        requireValid(match);
        const [, key, operator, value] = match;
        if (operator === "=") {
            values[key] = value;
        } else {
            // Consume the whole body as data. An embedded assignment must
            // never introduce another environment variable or output.
            const end = lines.indexOf(value, i + 1);
            requireValid(value && end !== -1);
            values[key] = lines.slice(i + 1, end).join("\n");
            i = end;
        }
    }
    return values;
}

// Search paths belong to this sandbox only. Keep them out of the host
// observation and never change the collector's own command resolution.
const prepended = new Set();
function addPath(path) {
    requireValid(path.startsWith("/") && !/[:\x00-\x1f\x7f-\x9f]/.test(path));
    prepended.delete(path);
    prepended.add(path);
}

// A wall clock rollback must not give a disconnected process extra time.
// Never revive a missed deadline, even with a valid delayed heartbeat.
function remaining() {
    const now = Math.max(Date.now(), epoch + performance.now() - started);
    requireValid(Number.isSafeInteger(until) && now < until - 5000 && performance.now() < stepDeadline);
    if (first.guard && fs.existsSync(ticket)) {
        const [expiry, signature] = JSON.parse(read(ticket, 512));
        requireValid(Number.isSafeInteger(expiry));
        if (expiry > until) {
            const { key, scope } = first.guard;
            const message = Buffer.from("crab/actions/lease/v1/" + scope + "/" + expiry);
            const der = Buffer.from("302a300506032b6570032100" + key, "hex");
            const valid = require("node:crypto").verify(null, message,
                { key: der, format: "der", type: "spki" }, Buffer.from(signature));
            requireValid(valid);
            until = expiry;
        }
    }
    return until - now - 5000;
}

let files, count, hashed;
let gitDirectory;
function inventory(dir, depth, suffixes) {
    requireValid(depth <= 16);
    const stream = fs.opendirSync(join(workspace, dir));
    try {
        let entry;
        while ((entry = stream.readSync())) {
            const file = join(dir, entry.name);
            if (file === gitDirectory && entry.isDirectory()) continue;
            requireValid(++count <= (gitDirectory ? 8448 : 2304) && !/[\\:\x00-\x1f\ufffd]/.test(file) && entry.name.toLowerCase() !== ".git");
            if (entry.isDirectory()) inventory(file, depth + 1, suffixes);
            else {
                requireValid(entry.isFile());
                const path = join(workspace, file);
                const limit = (gitDirectory ? 52 : 20) * 1024 * 1024 - bytes;
                // Count every path and byte, even when the next expression
                // cannot select this file. Never serialize a truncated match.
                if (suffixes && !suffixes.some(s => file.endsWith(s))) {
                    const stat = fs.lstatSync(path);
                    requireValid(stat.isFile() && stat.size <= limit);
                    bytes += stat.size;
                    continue;
                }
                requireValid(++hashed <= 160);
                const data = read(path, limit);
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
    while (remaining() > 0) {
        if (fs.existsSync(slot)) {
            const data = read(slot, 65536);
            if (data.at(-1) === 10) return JSON.parse(data);
        }
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 100);
    }
    throw new Error("step authorization timed out");
}

let log, totals;
let jobBytes = 0;
function emit(value) {
    const data = Buffer.from(JSON.stringify(value) + "\n");
    let offset = 0;
    while (offset < data.length) {
        const written = fs.writeSync(1, data, offset, data.length - offset);
        requireValid(written > 0);
        offset += written;
    }
}

function emptyStream() {
    // One byte for the approved index (255 means redacted) plus elapsed
    // milliseconds. Even two 255-line streams fit the 4 KiB page together.
    return { bytes: 0, lines: [], toJSON() {
        if (!this.lines.length) return { bytes: this.bytes, lines: [] };
        return { bytes: this.bytes, lines: { epoch, data: Buffer.concat(this.lines).toString("base64") } };
    } };
}
// Every producer encodes its lines here. Any other value in a page would
// abort serialization before the terminal observation.
function record(channel, index) {
    const line = Buffer.alloc(5);
    line[0] = index < 0 ? 255 : index;
    line.writeUInt32LE(Math.floor(performance.now() - started), 1);
    channel.lines.push(line);
}
// Compare complete lines, including partial writes across pipe reads. Only
// allowlisted indices and redaction markers enter the managed output spool.
function capture(stream, name, reject) {
    const channel = log[name];
    let length = 0;
    let pending = Buffer.alloc(0);
    let oversized = false;
    const finish = () => {
        channel.bytes += length;
        length = 0;
        record(channel, oversized ? -1 : (first.log_lines ?? []).findIndex(line => pending.equals(Buffer.from(line))));
        // Flush one full stream only. The other pipe can still hold an
        // incomplete line, which must not be matched or counted twice.
        if (channel.lines.length === 256) {
            requireValid(log.part < 7);
            const chunk = { part: log.part++, exit: null, stdout: emptyStream(), stderr: emptyStream() };
            chunk[name] = channel;
            emit({ chunk });
            channel.lines = [];
            channel.bytes = 0;
        }
        pending = Buffer.alloc(0);
        oversized = false;
    };
    function consume(chunk) {
        totals[name] += chunk.length;
        jobBytes += chunk.length;
        requireValid(totals[name] <= 4 * 1024 * 1024 && jobBytes <= 16 * 1024 * 1024);
        for (let start = 0; start < chunk.length;) {
            const end = chunk.indexOf(10, start);
            const part = chunk.subarray(start, end < 0 ? chunk.length : end);
            length += part.length + Number(end >= 0);
            oversized ||= pending.length + part.length > 128;
            if (!oversized) pending = Buffer.concat([pending, part]);
            if (end < 0) break;
            finish();
            start = end + 1;
        }
    }
    stream.on("data", chunk => {
        try { consume(chunk); } catch (error) { stream.destroy(); reject(error); }
    });
    stream.on("error", reject);
    stream.on("end", () => {
        try { if (length) finish(); } catch (error) { reject(error); }
    });
}

function parts(path) {
    requireValid(typeof path === "string" && path === path.trim() && Buffer.byteLength(path) <= 512);
    const names = path.split("/");
    requireValid(names.length <= 16 && names.every(s => s && Buffer.byteLength(s) <= 255 && s !== ".." &&
        s.toLowerCase() !== ".git" && !/[\\:\x00-\x1f\x7f-\x9f]/.test(s)));
    return names.filter(s => s !== ".");
}

async function run(command, args, env, directory = []) {
    remaining();
    // Inherit the checked directory itself. Passing its name to spawn would
    // resolve it again after a background process could replace a parent.
    let cwd = workspaceRoot;
    for (const part of [".", ...directory]) {
        cwd = join(cwd, part);
        if (!fs.lstatSync(cwd, { throwIfNoEntry: false })?.isDirectory()) return 1;
    }
    process.chdir(cwd);
    requireValid(process.cwd() === cwd);
    // Give each command its own process group. If the parent or Repository
    // disappears, stop the group locally without waiting for a cancel RPC.
    const child = spawn(command, args, {
        env, detached: true,
        stdio: ["ignore", "pipe", "pipe"],
    });
    const stop = () => {
        if (!child.pid) return;
        try { process.kill(-child.pid, "SIGKILL"); }
        catch (error) { if (error.code !== "ESRCH") throw error; }
    };
    let expired = false;
    const timer = setInterval(() => {
        try { remaining(); }
        catch { expired = true; stop(); }
    }, 200);
    try {
        const status = await new Promise((resolve, reject) => {
            child.on("error", reject);
            child.on("exit", stop);
            child.on("close", resolve);
            capture(child.stdout, "stdout", reject);
            capture(child.stderr, "stderr", reject);
        });
        requireValid(status !== null && !expired);
        remaining();
        return status;
    } finally {
        clearInterval(timer);
        stop();
    }
}

// Reclaim each staged chunk while assembling the pack. Until both the
// delivery digest and Git's own checksum pass, no step can see a checkout.
function installPack({ chunks, sha256 }) {
    requireValid(Number.isInteger(chunks) && chunks >= 1 && chunks <= 192);
    const temp = join(root, "source.pack");
    const fd = fs.openSync(temp, "wx+");
    const tail = Buffer.alloc(20);
    const hash = createHash("sha256");
    let size = 0;
    try {
        for (let i = 0; i < chunks; i++) {
            remaining();
            const path = join(process.env.TMPDIR, "pack-" + i);
            const data = read(path, 128 * 1024);
            requireValid(data.length > 0 && (i === chunks - 1 || data.length === 128 * 1024));
            fs.writeFileSync(fd, data);
            hash.update(data);
            size += data.length;
            fs.unlinkSync(path);
        }
        requireValid(hash.digest("hex") === sha256 && size >= 32);
        // The SHA-1 trailer can straddle two chunks. Git indexes this
        // filename in place without copying the pack again on the overlay.
        requireValid(fs.readSync(fd, tail, 0, tail.length, size - tail.length) === tail.length);
    } finally {
        fs.closeSync(fd);
    }
    const path = join(workspace, gitDirectory, "objects/pack", "pack-" + tail.toString("hex") + ".pack");
    fs.renameSync(temp, path);
    return path;
}

function restore(artifact, index) {
    const { chunks, sha256, destination } = artifact;
    requireValid(["temp", "home", "workspace"].includes(artifact.root));
    const base = join(process.env.TMPDIR, artifact.root);
    let files = artifact.files;
    if (!Array.isArray(files)) {
        const path = join(process.env.TMPDIR, "artifact-" + index + "-index");
        const table = read(path, 65536);
        fs.unlinkSync(path);
        requireValid(createHash("sha256").update(table).digest("hex") === files.sha256);
        files = JSON.parse(table);
    }
    requireValid(Number.isInteger(chunks) && chunks > 0 && chunks <= 129);
    requireValid(Array.isArray(files) && files.length > 0 && files.length <= 1024);
    const blocks = [];
    for (let i = 0; i < chunks; i++) {
        remaining();
        const path = join(process.env.TMPDIR, "artifact-" + index + "-" + i);
        blocks.push(read(path, 128 * 1024));
        fs.unlinkSync(path);
    }
    const archive = Buffer.concat(blocks);
    requireValid(createHash("sha256").update(archive).digest("hex") === sha256);
    const prefix = parts(destination);
    // Check every parent before creating children. Never follow an existing
    // symlink or overwrite an existing file through a hard link.
    let last = 0;
    const targets = new Set();
    for (const [name, start, length, mode] of files) {
        requireValid(Number.isInteger(mode) && mode >= 0 && mode <= 0o777);
        remaining();
        requireValid(Number.isSafeInteger(start) && Number.isSafeInteger(length) &&
            length >= 0 && start >= last && start + length <= archive.length);
        last = start + length;
        const names = parts(name);
        requireValid(names.length > 0);
        const leaf = names.pop();
        let dir = base;
        for (const part of [...prefix, ...names]) {
            requireValid(fs.lstatSync(dir).isDirectory());
            dir = join(dir, part);
            if (!fs.lstatSync(dir, { throwIfNoEntry: false })) fs.mkdirSync(dir);
        }
        requireValid(fs.lstatSync(dir).isDirectory());
        const target = join(dir, leaf);
        requireValid(!targets.has(target));
        targets.add(target);
        const stat = fs.lstatSync(target, { throwIfNoEntry: false });
        requireValid(!stat || stat.isFile());
        const tmp = join(root, "download-" + index + "-" + targets.size);
        // Set permissions on the new inode before publishing it. Applying a
        // cache mode by path after rename could follow a replacement link.
        const fd = fs.openSync(tmp, "wx", 0o600);
        try {
            fs.writeFileSync(fd, archive.subarray(start, last));
            fs.fchmodSync(fd, mode);
        } finally {
            fs.closeSync(fd);
        }
        fs.renameSync(tmp, target);
    }
    return join(base, ...prefix);
}

async function execute(step, index, output, environment, artifact) {
    if (step.uses === "actions/cache/save@v4") {
        requireValid(artifact);
        return artifact.error ? 1 : 0;
    }
    if (step.uses === "actions/cache@v4" || step.uses === "actions/cache/restore@v4") {
        requireValid(artifact);
        const lines = [];
        if (step.uses === "actions/cache/restore@v4" && artifact.primary) {
            lines.push("cache-primary-key=" + artifact.primary);
            if (artifact.matched) lines.push("cache-matched-key=" + artifact.matched);
        }
        if (artifact.files) restore(artifact, index);
        if (typeof artifact.hit === "boolean") lines.push("cache-hit=" + artifact.hit);
        if (lines.length) fs.writeFileSync(output, lines.join("\n") + "\n");
        return artifact.error ? 1 : 0;
    }
    if (step.uses === "actions/upload-artifact@v4" || step.uses === "actions/download-artifact@v4") {
        requireValid(artifact);
        if (artifact.error) return 1;
        if (step.uses === "actions/download-artifact@v4") {
            const path = restore(artifact, index);
            fs.writeFileSync(output, "download-path=" + path + "\n");
        } else if (artifact.id) {
            fs.writeFileSync(output, "artifact-id=" + artifact.id + "\nartifact-url=" +
                artifact.url + "\nartifact-digest=" + artifact.sha256 + "\n");
        } else if (artifact.warning) {
            record(log.stderr, -1);
            log.stderr.bytes = Buffer.byteLength(artifact.warning);
        }
        return 0;
    }
    if (step.uses?.startsWith("actions/checkout@")) {
        // A self-contained shallow pack contains only this approved tree.
        // Disable templates, local filters and network fallback.
        const { commit } = first.source;
        requireValid(index === 0 && /^[0-9a-f]{40}$/.test(commit));
        const directory = parts(step.with?.path ?? ".");
        // Checkout runs first in a new workspace, before any workflow code.
        if (directory.length) fs.mkdirSync(join(workspace, ...directory), { recursive: true });
        gitDirectory = join(...directory, ".git");
        const git = async args => requireValid(await run("/usr/bin/git", args, {
            ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null",
            GIT_ALLOW_PROTOCOL: "", GIT_TERMINAL_PROMPT: "0",
        }, directory) === 0);
        await git(["init", "--quiet", "--template=", "--object-format=sha1"]);
        await git(["index-pack", installPack(first.source)]);
        fs.writeFileSync(join(workspace, gitDirectory, "shallow"), commit + "\n");
        await git(["checkout", "--quiet", "--detach", commit]);
        fs.writeFileSync(output, "commit=" + commit + "\n");
        return 0;
    }
    const env = { ...process.env, ...step.env, ...first.github_env, GITHUB_WORKSPACE: workspace,
        RUNNER_OS: runner.os, RUNNER_ARCH: runner.arch, RUNNER_ENVIRONMENT: runner.environment,
        RUNNER_TEMP: runnerTemp, RUNNER_TOOL_CACHE: "/probe/cache/tool_cache",
        GITHUB_OUTPUT: output, GITHUB_ENV: environment };
    if (prepended.size) {
        const prefix = [...prepended].reverse();
        if (env.PATH) prefix.push(env.PATH);
        env.PATH = prefix.join(":");
    }
    const path = join(root, "path-" + index);
    fs.writeFileSync(path, "", {flag: "wx"});
    env.GITHUB_PATH = path;
    // Workflows expect both files in every step. Nothing reads them: a shell
    // step has no post phase, and summaries bypass the approved log lines.
    for (const name of ["GITHUB_STATE", "GITHUB_STEP_SUMMARY"]) {
        env[name] = join(root, name + "-" + index);
        fs.writeFileSync(env[name], "", {flag: "wx"});
    }
    if (step.uses?.startsWith("actions/setup-node@")) {
        requireValid(String(step.with["node-version"]) === "22");
        const status = await run("/probe/runtime/bin/node", ["/probe/setup-node/dist/setup/index.js"], {
            ...env,
            "INPUT_NODE-VERSION": "22", INPUT_ARCHITECTURE: process.arch,
        });
        if (status === 0) {
            const tool = "/probe/cache/tool_cache/node/22.24.0/" + process.arch + "/bin";
            requireValid(read(path, 512).toString().trim() === tool);
            const value = read(output, 2048).toString();
            const version = /^node-version<<(ghadelimiter_[a-f0-9-]+)\n(v22\.24\.0)\n\1\n$/.exec(value);
            requireValid(version);
            addPath(tool);
            fs.writeFileSync(output, "node-version=" + version[2] + "\n");
        }
        return status;
    }
    const shell = step.shell || "bash";
    requireValid(typeof step.run === "string" && (shell === "bash" || shell === "sh"));
    const args = step.shell === "bash" ? ["--noprofile", "--norc", "-eo", "pipefail"] : ["-e"];
    const directory = parts(step["working-directory"] ?? ".");
    const status = await run("/bin/" + shell, [...args, "-c", step.run], env, directory);
    for (const entry of commandLines(path)) {
        if (entry) addPath(entry);
    }
    return status;
}

async function collect() {
    let failed = false;
    const steps = Object.create(null);
    const env = Object.create(null);
    requireValid(Number.isInteger(first.count) && first.count >= 1 && first.count <= 8);
    for (let index = 0; index < first.count; index++) {
        const { step, id, file_suffixes, artifact } = index === 0 ? first : receive(index);
        totals = { stdout: 0, stderr: 0 };
        log = { part: 0, exit: null, stdout: emptyStream(), stderr: emptyStream() };
        if (!step) {
            if (id) steps[id] = { outcome: "skipped", conclusion: "skipped", outputs: {} };
        } else {
            const output = join(root, "output-" + index);
            const environment = join(root, "env-" + index);
            fs.writeFileSync(output, "", {flag: "wx"});
            fs.writeFileSync(environment, "", {flag: "wx"});
            const minutes = step["timeout-minutes"] ?? 60;
            requireValid(Number.isInteger(minutes) && minutes >= 1 && minutes <= 60);
            stepDeadline = performance.now() + minutes * 60000;
            const status = await execute(step, index, output, environment, artifact);
            log.exit = status;
            stepDeadline = Infinity;
            const outcome = status === 0 ? "success" : "failure";
            const conclusion = status !== 0 && !step["continue-on-error"] ? "failure" : "success";
            failed ||= conclusion === "failure";
            const outputs = entries(output);
            if (id) steps[id] = { outcome, conclusion, outputs };
            for (const [key, value] of Object.entries(entries(environment))) {
                requireValid(!/^(GITHUB_|RUNNER_|NODE_OPTIONS$)/i.test(key));
                env[key] = value;
            }
        }
        files = Object.create(null);
        count = bytes = hashed = 0;
        inventory("", 0, file_suffixes);
        const observation = { failed, steps, env, runner, files, file_suffixes };
        const body = JSON.stringify(observation);
        remaining();
        requireValid(Buffer.byteLength(body) <= 32768 && Buffer.byteLength(JSON.stringify({failed, steps, env, runner, files:null})) <= 2048);
        requireValid(Buffer.byteLength(JSON.stringify(log)) < 4096);
        emit({ ...observation, log });
    }
}
collect().catch(() => { process.exitCode = 1; });
