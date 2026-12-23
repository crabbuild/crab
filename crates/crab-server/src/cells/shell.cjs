// Runs inside the enrolled image. Only a bounded observation goes to the
// managed stdout stream. The command never receives the signing key.
"use strict";
const fs = require("node:fs");
const { constants: { signals } } = require("node:os");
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
const inside = path => path === workspaceRoot || path.startsWith(workspaceRoot + "/");
// Any other error ends the job without another observation.
function requireValid(condition) {
    if (!condition) throw new Error("incomplete Actions observation");
}
// The lease or the job's time limit ended.
class Expired extends Error {}
// A step can break its own limits or files. Fail only that step, and send
// a fixed code. The host owns the text that explains it.
class Fault extends Error {}
function allow(condition, code) {
    if (!condition) throw new Fault(code);
}
function attempt(code, action) {
    try { return action(); }
    catch (error) {
        throw error instanceof Fault || error instanceof Expired ? error : new Fault(code);
    }
}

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

// The outcome, outputs and environment that steps pass on to later steps.
const STATE_BYTES = 16 * 1024;
function commandLines(path) {
    const text = new TextDecoder("utf8", { fatal: true }).decode(read(path, STATE_BYTES));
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
function addPaths(paths) {
    requireValid(paths.every(path => path.startsWith("/") && !/[:\x00-\x1f\x7f-\x9f]/.test(path)));
    for (const path of paths) {
        prepended.delete(path);
        prepended.add(path);
    }
}

// A wall clock rollback must not give a disconnected process extra time.
// Never revive a missed deadline, even with a valid delayed heartbeat.
function remaining() {
    const now = Math.max(Date.now(), epoch + performance.now() - started);
    requireValid(Number.isSafeInteger(until));
    if (now >= until - 5000) throw new Expired();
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
    allow(performance.now() < stepDeadline, "timeout");
    return until - now - 5000;
}

let files, visited, bytes;
function hash(file) {
    if (file in files) return;
    const target = fs.realpathSync.native(join(workspace, file));
    if (fs.lstatSync(target).isDirectory()) return;
    requireValid(inside(target) && !/[\\:\x00-\x1f\ufffd]/.test(file) && Object.keys(files).length < 160);
    const data = read(target, 52 * 1024 * 1024 - bytes);
    bytes += data.length;
    files[file] = [...createHash("sha256").update(data).digest()];
}
// Selecting a directory selects everything below it. A linked file counts
// as its target's content. Never enter a linked directory from here.
function walk(dir, suffix, selected) {
    remaining();
    const stream = fs.opendirSync(join(workspace, dir));
    try {
        let entry;
        while ((entry = stream.readSync())) {
            if (entry.name.toLowerCase() === ".git") continue;
            requireValid(++visited <= 32768);
            const file = join(dir, entry.name);
            const match = selected || file.endsWith(suffix);
            if (entry.isDirectory()) walk(file, suffix, match);
            else if (match) hash(file);
        }
    } finally {
        stream.closeSync();
    }
}
// Each pair holds the literal path where a hashFiles pattern starts and the
// ending of every path it selects. No pairs need no walk. A computed pattern
// has no pairs to send and needs every file.
function inventory(scope) {
    files = Object.create(null);
    visited = bytes = 0;
    for (const [start, suffix] of scope ?? [["", ""]]) {
        const path = join(workspace, start);
        if (!fs.lstatSync(path, { throwIfNoEntry: false })) continue;
        const target = fs.realpathSync.native(path);
        requireValid(inside(target));
        if (fs.lstatSync(target).isDirectory()) walk(start, suffix, false);
        else hash(start);
    }
}

// A slot is written only after the parent persists the previous observation
// and verifies the lease again. Each rename publishes a complete slot.
async function receive(index) {
    const slot = join(process.env.TMPDIR, "step-" + index);
    for (;;) {
        remaining();
        if (fs.existsSync(slot)) {
            const data = read(slot, 65536);
            if (data.at(-1) === 10) return JSON.parse(data);
        }
        // Keep the event loop running for output of background processes.
        await new Promise(resolve => setTimeout(resolve, 100));
    }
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
        return { bytes: this.bytes, omitted: this.omitted,
            lines: { epoch, data: Buffer.concat(this.lines).toString("base64") } };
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
// Returns a function that records an unfinished line and ends the capture.
function capture(stream, name, reject) {
    const channel = log[name];
    let open = true;
    let length = 0;
    let pending = Buffer.alloc(0);
    let oversized = false;
    const finish = () => {
        channel.bytes += length;
        length = 0;
        record(channel, oversized ? -1 : (first.log_lines ?? []).findIndex(line => pending.equals(Buffer.from(line))));
        // Flush one full stream only. The other pipe can still hold an
        // incomplete line, which must not be matched or counted twice.
        if (channel.lines.length === 256 && log.part === 7) {
            // The last page keeps approved lines, then the newest others.
            const oldest = channel.lines.findIndex(line => line[0] === 255);
            channel.lines.splice(Math.max(oldest, 0), 1);
            channel.omitted = (channel.omitted ?? 0) + 1;
        } else if (channel.lines.length === 256) {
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
        allow(totals[name] <= 4 * 1024 * 1024 && jobBytes <= 16 * 1024 * 1024, "output");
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
        // Output that arrives after its step belongs to no record. Read it
        // anyway, or a background process would block on a full pipe.
        if (!open) return;
        try { consume(chunk); } catch (error) { open = false; reject(error); }
    });
    stream.on("error", reject);
    return () => {
        if (open && length) finish();
        open = false;
    };
}

function parts(path) {
    requireValid(typeof path === "string" && path === path.trim() && Buffer.byteLength(path) <= 512);
    const names = path.split("/");
    requireValid(names.length <= 16 && names.every(s => s && Buffer.byteLength(s) <= 255 && s !== ".." &&
        s.toLowerCase() !== ".git" && !/[\\:\x00-\x1f\x7f-\x9f]/.test(s)));
    return names.filter(s => s !== ".");
}

// Every command leads its own session. If the parent or Repository
// disappears, stop them all locally without waiting for a cancel RPC.
const leaders = new Set();
function stop(leader) {
    leaders.delete(leader);
    // The group can be gone already.
    try { process.kill(-leader, "SIGKILL"); } catch {}
    // gVisor can lose the ID of a group that still runs, and a shell with
    // job control puts its jobs in other groups. Find both by session.
    for (const pid of fs.existsSync("/proc/self") ? fs.readdirSync("/proc") : []) {
        try {
            const stat = fs.readFileSync("/proc/" + pid + "/stat", "latin1");
            const session = stat.slice(stat.lastIndexOf(")") + 2).split(" ")[3];
            if (session === String(leader)) process.kill(Number(pid), "SIGKILL");
        } catch {}
    }
}

async function run(command, args, env, directory = []) {
    remaining();
    // Inherit the checked directory itself. Passing its name to spawn would
    // resolve it again after a background process could replace a parent.
    attempt("directory", () => {
        process.chdir(join(workspaceRoot, ...directory));
        requireValid(inside(process.cwd()));
    });
    const child = spawn(command, args, {
        env, detached: true,
        stdio: ["ignore", "pipe", "pipe"],
    });
    if (child.pid) leaders.add(child.pid);
    let captures = [];
    let timer, grace;
    try {
        const status = await new Promise((resolve, reject) => {
            // Report a signal the way a shell does.
            const settle = (code, signal) => resolve(code ?? 128 + signals[signal]);
            child.on("error", reject);
            child.on("close", settle);
            // A step may leave a server running for the next steps. It can
            // hold the output open, so do not wait for it.
            child.on("exit", (...status) => { grace = setTimeout(settle, 5000, ...status); });
            captures = ["stdout", "stderr"].map(name => capture(child[name], name, reject));
            timer = setInterval(() => {
                try { remaining(); } catch (error) { reject(error); }
            }, 200);
        });
        remaining();
        return status;
    } catch (error) {
        if (child.pid) stop(child.pid);
        throw error;
    } finally {
        clearInterval(timer);
        clearTimeout(grace);
        for (const close of captures) close();
    }
}

let gitDirectory;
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
    log.notice = artifact?.error ?? artifact?.warning;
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
        if (artifact.files) attempt("restore", () => restore(artifact, index));
        if (typeof artifact.hit === "boolean") lines.push("cache-hit=" + artifact.hit);
        if (lines.length) fs.writeFileSync(output, lines.join("\n") + "\n");
        return artifact.error ? 1 : 0;
    }
    if (step.uses === "actions/upload-artifact@v4" || step.uses === "actions/download-artifact@v4") {
        requireValid(artifact);
        if (artifact.error) return 1;
        if (step.uses === "actions/download-artifact@v4") {
            const path = attempt("restore", () => restore(artifact, index));
            fs.writeFileSync(output, "download-path=" + path + "\n");
        } else if (artifact.id) {
            fs.writeFileSync(output, "artifact-id=" + artifact.id + "\nartifact-url=" +
                artifact.url + "\nartifact-digest=" + artifact.sha256 + "\n");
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
        const git = async args => allow(await run("/usr/bin/git", args, {
            ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null",
            GIT_ALLOW_PROTOCOL: "", GIT_TERMINAL_PROMPT: "0",
        }, directory) === 0, "checkout");
        await git(["init", "--quiet", "--template=", "--object-format=sha1"]);
        await git(["index-pack", installPack(first.source)]);
        fs.writeFileSync(join(workspace, gitDirectory, "shallow"), commit + "\n");
        await git(["checkout", "--quiet", "--detach", commit]);
        fs.writeFileSync(output, "commit=" + commit + "\n");
        return 0;
    }
    // As on GitHub, a workflow can replace CI but none of the other defaults.
    const env = { ...process.env, CI: "true", ...step.env, ...first.github_env,
        GITHUB_ACTIONS: "true", GITHUB_WORKSPACE: workspace,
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
            addPaths([tool]);
            fs.writeFileSync(output, "node-version=" + version[2] + "\n");
        }
        return status;
    }
    const shell = step.shell || "bash";
    requireValid(typeof step.run === "string" && (shell === "bash" || shell === "sh"));
    const args = step.shell === "bash" ? ["--noprofile", "--norc", "-eo", "pipefail"] : ["-e"];
    const directory = parts(step["working-directory"] ?? ".");
    log.exit = await run("/bin/" + shell, [...args, "-c", step.run], env, directory);
    attempt("commands", () => addPaths(commandLines(path).filter(Boolean)));
    return log.exit;
}

async function collect() {
    let failed = false;
    let env = {};
    const steps = Object.create(null);
    // The host reserves room for the outcomes of later named steps.
    const fits = (steps, env, reserve) => reserve +
        Buffer.byteLength(JSON.stringify({ failed, steps, env, runner, files: null })) <= STATE_BYTES;
    requireValid(Number.isInteger(first.count) && first.count >= 1 && first.count <= 8);
    for (let index = 0; index < first.count; index++) {
        const { step, id, file_scope, artifact, error, reserve = 0 } =
            index === 0 ? first : await receive(index);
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
            let outputs = {};
            try {
                // The host logs why it could not prepare the step.
                log.exit = error ? 1 : await execute(step, index, output, environment, artifact);
                const [found, next] = attempt("commands", () => {
                    const values = entries(environment);
                    requireValid(!Object.keys(values).some(key => /^(GITHUB_|RUNNER_|NODE_OPTIONS$)/i.test(key)));
                    return [entries(output), { ...env, ...values }];
                });
                const result = { outcome: "success", conclusion: "success", outputs: found };
                allow(fits(id ? { ...steps, [id]: result } : steps, next, reserve), "state");
                outputs = found;
                env = next;
            } catch (error) {
                // Discard everything this step tried to pass on.
                if (!(error instanceof Fault)) throw error;
                log.notice = error.message;
                log.exit ||= 1;
            } finally {
                stepDeadline = Infinity;
            }
            const outcome = log.exit === 0 ? "success" : "failure";
            const conclusion = log.exit !== 0 && !step["continue-on-error"] ? "failure" : "success";
            failed ||= conclusion === "failure";
            if (id) steps[id] = { outcome, conclusion, outputs };
        }
        // Missing evidence fails the next hashFiles call. Never send part of it.
        try { inventory(file_scope); } catch { files = null; }
        const observation = { failed, steps, env, runner, files, file_scope };
        if (Buffer.byteLength(JSON.stringify(observation)) > 32768) observation.files = null;
        remaining();
        requireValid(fits(steps, env, 0));
        requireValid(Buffer.byteLength(JSON.stringify(log)) < 4096);
        emit({ ...observation, log });
    }
}
// Background processes end with the job. Records are written synchronously,
// so nothing is lost here. The host tells the exit codes apart.
collect().then(() => 0, error => error instanceof Expired ? 2 : 1).then(code => {
    for (const leader of leaders) stop(leader);
    process.exit(code);
});
