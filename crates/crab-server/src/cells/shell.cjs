// Runs inside the enrolled image. Only a bounded observation goes to the
// managed stdout stream. The command never receives the signing key.
"use strict";
const fs = require("node:fs");
const { constants: { signals } } = require("node:os");
const { join } = require("node:path");
const { createHash } = require("node:crypto");
const { spawn } = require("node:child_process");
const { stripVTControlCharacters } = require("node:util");
const { first, runner, until: initial, inbox, image } = JSON.parse(process.argv[1]);
const started = performance.now();
const epoch = Date.now();
let until = initial;
let stepDeadline = Infinity;
const ticket = inbox + "lease";
const root = fs.mkdtempSync(join(process.env.TMPDIR, "crab-"));
// The host's isolated artifact reader addresses the same per-job workspace.
const workspace = join(process.env.TMPDIR, "workspace");
// Keep workflow temporary files away from the file commands of the steps.
// Both roots live only for this sandbox generation.
const runnerTemp = join(process.env.TMPDIR, "temp");
const home = join(process.env.TMPDIR, "home");
fs.mkdirSync(home, { mode: 0o700 });
process.env.HOME = home;
// Steps get the variables of the runner image. The runner starts without them,
// so that none can change how it works. The sandbox host adds names of its own.
const defaults = Object.fromEntries(fs.readFileSync(image, "utf8").split("\0")
    .map(entry => /^([^=]+)=(.*)$/s.exec(entry)?.slice(1))
    .filter(entry => entry && !/^(CELLAR|CLOUDFLARE)_/.test(entry[0])));
// The files of shared actions, in a folder for each commit.
const actions = join(process.env.TMPDIR, "actions");
fs.mkdirSync(runnerTemp);
fs.mkdirSync(workspace);
fs.mkdirSync(actions);
const [workspaceRoot, actionsRoot] = [workspace, actions].map(path => fs.realpathSync.native(path));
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
        if (error instanceof Fault || error instanceof Expired) throw error;
        throw new Fault(error.code === "ENOSPC" ? "disk" : code);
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
            requireValid(++visited <= 262144);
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
    const slot = inbox + "step-" + index;
    for (;;) {
        remaining();
        if (fs.existsSync(slot)) {
            const data = read(slot, 96 * 1024);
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

// A log shows all output if the operator allows it. Otherwise it only says
// which approved line a line equals, and no other text leaves the sandbox.
const readable = first.visible === "text";
const approved = (first.visible?.lines ?? []).map(line => Buffer.from(line));
// The host opens the approved servers to a proxy beside the job.
const network = first.proxy ? {
    HTTPS_PROXY: first.proxy, https_proxy: first.proxy,
    NO_PROXY: "localhost,127.0.0.1", no_proxy: "localhost,127.0.0.1",
} : {};
// A readable line shows this many characters. The collector keeps at least
// twice as many, so it finds every value to hide that starts among them.
const LINE = 4096;
const LINE_BYTES = readable ? 6 * LINE : 128;
// Leaves room in a 32 KiB page for its other fields.
const PAGE_BYTES = 31 * 1024;
const clock = () => epoch + Math.floor(performance.now() - started);
// The pages this job has filled, and how many its current step can fill.
let pages = 0, share;
// When the oldest visible line arrived that no reader can see yet.
let waiting;

// The count and size cover a whole page, also its lines that were sent.
function emptyStream() {
    return { bytes: 0, lines: [], count: 0, size: 0, toJSON() {
        return { bytes: this.bytes, omitted: this.omitted,
            lines: this.lines.map(line => line.value), times_ms: this.lines.map(line => line.at) };
    } };
}
// Keep the object. A step assigns its result to it when its command ends.
function turnPage() {
    emit({ chunk: log });
    Object.assign(log, { part: log.part + 1, stdout: emptyStream(), stderr: emptyStream() });
    pages++;
    waiting = undefined;
}
// Send the new lines of a page that has room for more. The host joins them.
// Only a complete page says how its step ended.
function send() {
    const { part, stdout, stderr } = log;
    if (!stdout.lines.length && !stderr.lines.length) return;
    emit({ open: { part, exit: null, stdout, stderr } });
    for (const stream of [stdout, stderr]) Object.assign(stream, { bytes: 0, lines: [] });
    waiting = undefined;
}
// Readers see a line within seconds. Every record costs the host requests, so
// a longer job sends fewer. The last page waits, because it can drop lines.
function show() {
    const now = clock();
    if (now - waiting >= Math.max(3000, (now - epoch) / 100) && log.part + 1 < share) send();
}
// The last page of a step keeps approved lines, then the newest others.
function drop(stream) {
    const oldest = readable ? 0 : Math.max(stream.lines.findIndex(line => line.value === null), 0);
    stream.size -= stream.lines.splice(oldest, 1)[0].size;
    stream.count--;
    stream.omitted = (stream.omitted ?? 0) + 1;
}
function record(name, bytes, value) {
    // The encoded line and time, and their commas.
    const line = { value, at: clock(), size: Buffer.byteLength(JSON.stringify(value)) + 15 };
    const long = () => log[name].count === 256;
    const full = () => long() || log.stdout.size + log.stderr.size + line.size > PAGE_BYTES;
    if (full() && log.part + 1 < share) turnPage();
    while (full()) drop(long() ? log[name] : log.stdout.size > log.stderr.size ? log.stdout : log.stderr);
    const stream = log[name];
    stream.lines.push(line);
    stream.bytes += bytes;
    stream.count++;
    stream.size += line.size;
    if (value !== null) waiting ??= line.at;
}

// Values that a step hid with add-mask. They stay hidden in later steps.
const hidden = new Set();
const clean = text => /[\x00-\x08\x0a-\x1f\x7f-\x9f]/.test(text)
    ? stripVTControlCharacters(text).replace(/[\x00-\x08\x0a-\x1f\x7f-\x9f]/g, "") : text;
// Show what a terminal would: no control characters, and only the last state
// of a line that redraws itself.
function textOf(data, cut) {
    const raw = data.toString().replace(/\r+$/, "");
    const text = clean(raw.slice(raw.lastIndexOf("\r") + 1));
    const mask = /^\s*::add-mask::(.*)$/is.exec(text);
    if (mask) {
        const value = mask[1].replace(/%0D/gi, "\r").replace(/%0A/gi, "\n").replaceAll("%25", "%");
        for (const line of value.split(/[\r\n]/)) {
            const secret = clean(line).trim().slice(0, LINE);
            if (secret) hidden.add(secret);
        }
        return "::add-mask::***";
    }
    // Nobody knows if a value starts where a cut line ends.
    const end = Math.min(LINE, cut ? Math.max(text.length - LINE, 0) : text.length);
    const spans = [];
    for (const secret of hidden) {
        for (let at = text.indexOf(secret); at >= 0 && at < end; at = text.indexOf(secret, at + 1)) {
            spans.push([at, at + secret.length]);
        }
    }
    let shown = "", last = 0;
    for (const [from, to] of spans.sort((a, b) => a[0] - b[0])) {
        // Values that touch or overlap must not reveal parts of each other.
        if (from > last || !shown) shown += text.slice(last, from) + "***";
        last = Math.max(last, to);
    }
    shown += text.slice(last, end);
    return (cut || end < text.length ? shown + " [cut]" : shown).toWellFormed();
}
// Records complete lines, including partial writes across pipe reads.
// Returns a function that records an unfinished line and ends the capture.
function capture(stream, name, reject) {
    let open = true;
    let length = 0;
    let pending = Buffer.alloc(0);
    let cut = false;
    const finish = () => {
        const index = readable || cut ? -1 : approved.findIndex(line => pending.equals(line));
        record(name, length, readable ? textOf(pending, cut) : index < 0 ? null : index);
        length = 0;
        pending = Buffer.alloc(0);
        cut = false;
    };
    function consume(chunk) {
        totals[name] += chunk.length;
        jobBytes += chunk.length;
        allow(totals[name] <= 4 * 1024 * 1024 && jobBytes <= 16 * 1024 * 1024, "output");
        for (let start = 0; start < chunk.length;) {
            const end = chunk.indexOf(10, start);
            const part = chunk.subarray(start, end < 0 ? chunk.length : end);
            length += part.length + Number(end >= 0);
            const room = LINE_BYTES - pending.length;
            cut ||= part.length > room;
            if (room) pending = Buffer.concat([pending, part.subarray(0, room)]);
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

async function run(command, args, env, directory = workspaceRoot) {
    remaining();
    // Inherit the checked directory itself. Passing its name to spawn would
    // resolve it again after a background process could replace a parent.
    attempt("directory", () => {
        process.chdir(directory);
        const path = process.cwd();
        requireValid(inside(path) || path.startsWith(actionsRoot + "/"));
    });
    const child = attempt("spawn", () => spawn(command, args, {
        env, detached: true,
        stdio: ["ignore", "pipe", "pipe"],
    }));
    // A job at its process limit gets a child without a process.
    child.on("error", () => {});
    allow(child.pid, "spawn");
    leaders.add(child.pid);
    let captures = [];
    let timer, grace;
    try {
        const status = await new Promise((resolve, reject) => {
            // Report a signal the way a shell does.
            const settle = (code, signal) => resolve(code ?? 128 + signals[signal]);
            child.on("close", settle);
            // A step may leave a server running for the next steps. It can
            // hold the output open, so do not wait for it.
            child.on("exit", (...status) => { grace = setTimeout(settle, 5000, ...status); });
            captures = ["stdout", "stderr"].map(name => capture(child[name], name, reject));
            timer = setInterval(() => {
                try { remaining(); show(); } catch (error) { reject(error); }
            }, 200);
        });
        remaining();
        return status;
    } catch (error) {
        stop(child.pid);
        throw error;
    } finally {
        clearInterval(timer);
        clearTimeout(grace);
        for (const close of captures) close();
    }
}

// Makes a repository from the two files that the host left under a name: a pack
// with everything that the job asks for, and what a repository keeps beside its
// objects. Disable templates, local filters and network fallback.
async function unpack(name, commit, directory) {
    requireValid(/^[0-9a-f]{40}$/.test(commit));
    fs.mkdirSync(directory, { recursive: true });
    const git = async args => {
        const status = await run("/usr/bin/git", args, {
            ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null",
            GIT_ALLOW_PROTOCOL: "", GIT_TERMINAL_PROMPT: "0",
        }, directory);
        // Git leaves the file behind that did not fit.
        allow(status === 0, fs.statfsSync(workspace).bavail < 256 ? "disk" : "checkout");
    };
    await git(["init", "--quiet", "--template=", "--object-format=sha1"]);
    const source = join(process.env.TMPDIR, name);
    const metadata = JSON.parse(fs.readFileSync(source + ".json", "utf8"));
    fs.rmSync(source + ".json");
    const file = name => join(directory, ".git", name);
    // Move the pack, because there can be no room for a copy. Git checks
    // each object while it indexes the pack in place.
    const pack = file("objects/pack/pack-" + commit + ".pack");
    fs.renameSync(source + ".pack", pack);
    await git(["index-pack", pack]);
    attempt("checkout", () => {
        for (const [name, text] of Object.entries(metadata)) {
            if (text) fs.writeFileSync(file(name), text, { flag: name === "config" ? "a" : "w" });
        }
    });
    await git(["reset", "--quiet", "--hard"]);
}

// Returns the code of what went wrong, if anything did.
async function unpackActions(commits) {
    try {
        for (const commit of commits) {
            const directory = join(actionsRoot, commit);
            await unpack("source-" + commit, commit, directory);
            // As on GitHub, an action is a folder and no repository.
            fs.rmSync(join(directory, ".git"), { recursive: true });
        }
    } catch (error) {
        if (!(error instanceof Fault)) throw error;
        return error.message;
    }
}

function restore(artifact, index) {
    const { chunks, sha256, destination } = artifact;
    requireValid(["temp", "home", "workspace"].includes(artifact.root));
    const base = join(process.env.TMPDIR, artifact.root);
    let files = artifact.files;
    if (!Array.isArray(files)) {
        const path = inbox + "artifact-" + index + "-index";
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
        const path = inbox + "artifact-" + index + "-" + i;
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

// The JavaScript actions that started, by their step. At the end of the job each
// cleans up with the settings of that step and the state that it kept.
const programs = new Map();
// Returns the step as its phase runs it, or nothing if there is nothing to run.
function phase(step, index, calls = []) {
    const { program, env } = step;
    if (program.main === undefined) {
        programs.set(index, {
            with: step.with, "timeout-minutes": step["timeout-minutes"],
            "continue-on-error": step["continue-on-error"] || calls.some(call => call.tolerated),
            env: Object.fromEntries(program.env.map(name => [name, env[name]])), state: {},
        });
        return { ...step, state: {} };
    }
    const main = programs.get(program.main);
    return main && { ...step, ...main, env: { ...env, ...main.env } };
}

async function execute(step, index, output, environment, artifact) {
    log.notice = artifact?.error ?? artifact?.warning;
    // Every version that planning accepts behaves alike.
    const action = step.uses?.split("@")[0];
    if (action === "actions/cache/save") {
        requireValid(artifact);
        return artifact.error ? 1 : 0;
    }
    if (action === "actions/cache" || action === "actions/cache/restore") {
        requireValid(artifact);
        const lines = [];
        if (action === "actions/cache/restore" && artifact.primary) {
            lines.push("cache-primary-key=" + artifact.primary);
            if (artifact.matched) lines.push("cache-matched-key=" + artifact.matched);
        }
        if (artifact.files) attempt("restore", () => restore(artifact, index));
        if (typeof artifact.hit === "boolean") lines.push("cache-hit=" + artifact.hit);
        if (lines.length) attempt("restore", () => fs.writeFileSync(output, lines.join("\n") + "\n"));
        return artifact.error ? 1 : 0;
    }
    if (action === "actions/upload-artifact" || action === "actions/download-artifact") {
        requireValid(artifact);
        if (artifact.error) return 1;
        if (action === "actions/download-artifact") {
            attempt("restore", () =>
                fs.writeFileSync(output, "download-path=" + restore(artifact, index) + "\n"));
        } else if (artifact.id) {
            attempt("restore", () => fs.writeFileSync(output, "artifact-id=" + artifact.id +
                "\nartifact-url=" + artifact.url + "\nartifact-digest=" + artifact.sha256 + "\n"));
        }
        return 0;
    }
    if (action === "actions/checkout") {
        // Checkout runs first in a new workspace, before any workflow code.
        requireValid(index === 0);
        const { commit } = first.source;
        await unpack("source", commit, join(workspaceRoot, ...parts(step.with?.path ?? ".")));
        fs.writeFileSync(output, "commit=" + commit + "\n");
        return 0;
    }
    // As on GitHub, a workflow can replace CI but none of the other defaults.
    const env = { ...defaults, HOME: home, TMPDIR: process.env.TMPDIR,
        CI: "true", ...network, ...step.env, ...first.github_env,
        ...(step.action_path ? { GITHUB_ACTION_PATH: step.action_path } : {}),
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
    // Workflows expect both files in every step. Only the post phase of an action
    // reads a state. Nothing reads a summary: it bypasses the approved log lines.
    for (const name of ["GITHUB_STATE", "GITHUB_STEP_SUMMARY"]) {
        env[name] = join(root, name + "-" + index);
        fs.writeFileSync(env[name], "", {flag: "wx"});
    }
    if (action === "actions/setup-node") {
        requireValid(["22", "22.x"].includes(String(step.with["node-version"])));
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
    if (step.program) {
        const { node, file } = step.program;
        allow(fs.existsSync(file), "program");
        for (const [name, value] of Object.entries(step.with)) {
            env["INPUT_" + name.replaceAll(" ", "_").toUpperCase()] = value;
        }
        for (const [name, value] of Object.entries(step.state)) env["STATE_" + name] = value;
        // The image has Node.js 24 beside the version that runs this file.
        log.exit = await run(node === 24 ? "/home/runner/externals/node24/bin/node" : process.execPath, [file], env);
    } else {
        const shell = step.shell || "bash";
        requireValid(typeof step.run === "string" && (shell === "bash" || shell === "sh"));
        const args = step.shell === "bash" ? ["--noprofile", "--norc", "-eo", "pipefail"] : ["-e"];
        // Only the steps of a shared action have an absolute path, to its files.
        const directory = step["working-directory"] ?? ".";
        const shared = directory.startsWith(actions + "/");
        log.exit = await run("/bin/" + shell, [...args, "-c", step.run], env, shared
            ? join(actionsRoot, ...parts(directory.slice(actions.length + 1)))
            : join(workspaceRoot, ...parts(directory)));
    }
    attempt("commands", () => {
        addPaths(commandLines(path).filter(Boolean));
        const main = programs.get(index);
        if (main) main.state = entries(env.GITHUB_STATE);
    });
    return log.exit;
}

async function collect() {
    let env = {};
    let state = { failed: false, steps: {} };
    // The host reserves room for the outcomes of later named steps.
    const fits = (env, reserve) => reserve +
        Buffer.byteLength(JSON.stringify({ ...state, env, runner, files: null })) <= STATE_BYTES;
    requireValid(Number.isInteger(first.count) && first.count >= 1 && first.count <= 32);
    for (let index = 0; index < first.count; index++) {
        const { step: sent, id, file_scope, artifact, error, reserve = 0, state: turned = state } =
            index === 0 ? first : await receive(index);
        // The host opens and closes local actions. A step reports to the last
        // one that is open, or else to the job.
        state = turned;
        const step = sent?.program ? phase(sent, index, state.calls) : sent;
        const scope = state.calls?.at(-1) ?? state;
        const steps = scope.steps = Object.assign(Object.create(null), scope.steps);
        totals = { stdout: 0, stderr: 0 };
        // Every later step keeps a page. Few steps print much, so each can fill
        // half of the others.
        const later = first.count - index - 1;
        share = 64 - pages - later;
        if (later) share = Math.floor(share / 2) + 1;
        if (!readable) share = Math.min(share, 8);
        log = { part: 0, exit: null, stdout: emptyStream(), stderr: emptyStream() };
        waiting = undefined;
        // Any later step can need these files, so without them even a first
        // step fails that its condition skips.
        const fault = index === 0 && !error ? await unpackActions(first.source?.actions ?? []) : undefined;
        if (!step && !error && !fault) {
            if (id) steps[id] = { outcome: "skipped", conclusion: "skipped", outputs: {} };
        } else {
            const output = join(root, "output-" + index);
            const environment = join(root, "env-" + index);
            fs.writeFileSync(output, "", {flag: "wx"});
            fs.writeFileSync(environment, "", {flag: "wx"});
            const minutes = step?.["timeout-minutes"] ?? 60;
            requireValid(Number.isInteger(minutes) && minutes >= 1 && minutes <= 60);
            stepDeadline = performance.now() + minutes * 60000;
            let outputs = {};
            try {
                allow(!fault, fault);
                // The host logs why it could not prepare the step.
                log.exit = error ? 1 : await execute(step, index, output, environment, artifact);
                const [found, next] = attempt("commands", () => {
                    const values = entries(environment);
                    requireValid(!Object.keys(values).some(key => /^(GITHUB_|RUNNER_|NODE_OPTIONS$)/i.test(key)));
                    return [entries(output), { ...env, ...values }];
                });
                if (id) steps[id] = { outcome: "success", conclusion: "success", outputs: found };
                allow(fits(next, reserve), "state");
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
            const conclusion = log.exit !== 0 && !step?.["continue-on-error"] ? "failure" : "success";
            scope.failed ||= conclusion === "failure";
            if (id) steps[id] = { outcome, conclusion, outputs };
        }
        // Missing evidence fails the next hashFiles call. Never send part of it.
        try { inventory(file_scope); } catch { files = null; }
        const observation = { ...state, env, runner, files, file_scope };
        if (Buffer.byteLength(JSON.stringify(observation)) > 32768) observation.files = null;
        remaining();
        requireValid(fits(env, 0));
        emit({ ...observation, log });
        pages++;
        log = undefined;
    }
}
// Background processes end with the job. Records are written synchronously,
// so nothing is lost here. The host tells the exit codes apart.
collect().then(() => 0, error => {
    // Keep what the step printed before its job had to end.
    try { if (log) send(); } catch {}
    return error instanceof Expired ? 2 : 1;
}).then(code => {
    for (const leader of leaders) stop(leader);
    process.exit(code);
});
