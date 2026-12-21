import { deliveryFailure } from "./terminal-delivery";
import { validSession } from "./terminal-providers";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { open, realpath } from "node:fs/promises";
import { constants, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { pointerVersion } from "../src/lib/pointer-detection";
import type { AgentResult } from "./terminal-agent-output";

export interface CheckoutSnapshot {
  head: string;
  branch: string;
  files: { path: string; code: string; fingerprint?: string; partial?: boolean }[];
  truncated: boolean;
}

// Index identity comes from porcelain. Raw working bytes never go through a
// smudge filter. Metadata-only evidence cannot establish equality.
async function fingerprint(cwd: string, files: CheckoutSnapshot["files"], working?: WorkingFile[]) {
  const root = await realpath(cwd);
  let budget = 8 * 1024 * 1024;
  for (const file of files) {
    const indexed = file.code[1] === " ";
    if ((indexed && !working) || file.code[1] === "D") continue;
    const target = path.resolve(root, file.path);
    if (!indexed) file.partial = true;
    try {
      if (!target.startsWith(root + path.sep) || await realpath(target) !== target) continue;
      const handle = await open(target, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
      try {
        const stat = await handle.stat();
        if (!stat.isFile()) continue;
        const hash = createHash("sha256").update(file.fingerprint ?? "").update(String(stat.mode));
        if (stat.size > Math.min(budget, 1024 * 1024)) {
          if (working && stat.size > 4096) working.push({ path: file.path, kind: "content", size: stat.size });
          if (!indexed) file.fingerprint = hash.update([stat.size, stat.mtimeMs, stat.ctimeMs].join("/")).digest("hex");
          continue;
        }
        budget -= stat.size;
        const buffer = Buffer.alloc(stat.size);
        if ((await handle.read(buffer)).bytesRead !== stat.size) continue;
        const after = await handle.stat();
        if (after.size !== stat.size || after.ctimeMs !== stat.ctimeMs) continue;
        if (working) {
          const lines = file.code === "??" && !buffer.includes(0)
            ? buffer.reduce((count, byte) => count + Number(byte === 10), Number(buffer.length > 0 && buffer.at(-1) !== 10))
            : undefined;
          working.push({ path: file.path, ...workingSize(buffer), lines });
        }
        if (!indexed) file.fingerprint = hash.update(buffer).digest("hex");
        delete file.partial;
      } finally { await handle.close(); }
    } catch { /* Disappeared or unreadable. Keep the partial marker. */ }
  }
}

// The SDK stat defaults to the committed version. Reuse bounded local
// reads during review for modified or newly staged pointer files.
export type WorkingFile = { path: string; lines?: number; kind: "git" | "crab" | "lfs" | "content"; size: number; hash?: string; malformed?: boolean };
export function pointerMetadata(data: Buffer) {
  if (data.length <= 4096) {
    const lines = data.toString("utf8").split(/\r?\n/);
    const kind = pointerVersion(lines[0]);
    const oid = kind === "crab" ? /^file-hash [\da-f]{64}$/ : /^oid sha256:[\da-f]{64}$/;
    const size = Number(lines.find(line => /^size \d+$/.test(line))?.slice(5));
    const hash = lines.find(line => oid.test(line))?.slice(-64);
    if (kind && hash && Number.isSafeInteger(size)) return { kind, size, hash, valid: true };
    if (kind) return { kind, size: data.length, valid: false };
  }
  return { kind: "git" as const, size: data.length };
}

function workingSize(data: Buffer): Omit<WorkingFile, "path"> {
  const { kind, size, valid, hash } = pointerMetadata(data);
  return valid === false ? { kind, size, malformed: true } : { kind, size, hash };
}

// Capture HEAD and the two status columns in the same Git invocation.
// Do this in the process owner: the renderer may be gone for hours.
export function checkoutSnapshot(cwd: string, working?: WorkingFile[]): Promise<CheckoutSnapshot | undefined> {
  return new Promise(resolve => {
    execFile("git", ["--no-optional-locks", "status", "--porcelain=v2", "-z", "--branch", "--no-renames", "-uall"],
      { cwd, timeout: 10000, maxBuffer: 8 * 1024 * 1024, encoding: "utf8", env: { ...process.env, GIT_NO_LAZY_FETCH: "1" } },
      (error, stdout) => {
        if (error) return resolve(undefined);
        let head = "", branch = "", truncated = false;
        const files: CheckoutSnapshot["files"] = [];
        for (const row of stdout.split("\0")) {
          if (row.startsWith("# branch.oid ")) head = row.slice(13);
          else if (row.startsWith("# branch.head ")) branch = row.slice(14);
          else if (row && !row.startsWith("#")) {
            if (files.length >= 256) { truncated = true; break; }
            const code = row[0] === "?" ? "??" : row.slice(2, 4).replaceAll(".", " ");
            const file = row[0] === "?" ? row.slice(2) : row.split(" ").slice(row[0] === "u" ? 10 : 8).join(" ");
            const index = row.startsWith("1 ") ? row.split(" ").slice(4, 8).join(" ") : row;
            files.push({ path: file, code, fingerprint: createHash("sha256").update(index).digest("hex") });
          }
        }
        void fingerprint(cwd, files, working).then(() => resolve({ head, branch, files, truncated }), () => resolve(undefined));
      });
  });
}

function checkpoint(root: string, session: string) {
  return path.join(root, "agent-results", createHash("sha256").update(session).digest("hex") + ".json");
}

export function saveResult(root: string, session: string, result: AgentResult, keepReport: boolean) {
  const file = checkpoint(root, session);
  const dir = path.dirname(file);
  try {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    const { exitCode, snapshot } = result;
    const data = { session: result.session, exitCode, messageFailure: result.messageFailure, messagingFailed: result.messagingFailed, snapshot, report: keepReport ? result.report : undefined };
    writeFileSync(file + ".tmp", JSON.stringify(data), { mode: 0o600 });
    renameSync(file + ".tmp", file);
    const entries = readdirSync(dir).filter(name => /^[a-f0-9]{64}\.json$/.test(name));
    if (entries.length <= 32) return;
    const oldest = entries.map(name => path.join(dir, name)).map(name => ({ name, time: statSync(name).mtimeMs }))
      .sort((a, b) => a.time - b.time);
    for (const entry of oldest.slice(0, -32)) rmSync(entry.name, { force: true });
  } catch (error) {
    console.warn("Cannot save terminal result", (error as NodeJS.ErrnoException).code);
  }
}

export function readResult(root: string, session: string): AgentResult | null {
  try {
    const { session: id, snapshot, exitCode, messagingFailed, messageFailure, report } = JSON.parse(readFileSync(checkpoint(root, session), "utf8"));
    if ((id !== undefined && !validSession(id)) ||
        (exitCode !== undefined && !Number.isInteger(exitCode)) ||
        (report !== undefined && (typeof report !== "string" || report.length > 4096)) ||
        (snapshot && (typeof snapshot.head !== "string" || typeof snapshot.branch !== "string" ||
          !Array.isArray(snapshot.files) || snapshot.files.length > 256 ||
          !snapshot.files.every((file: CheckoutSnapshot["files"][number]) =>
            typeof file?.path === "string" && typeof file.code === "string")))) throw new Error("Invalid agent checkpoint");
    return { session: id, snapshot, exitCode, messageFailure: deliveryFailure(messageFailure), messagingFailed: messagingFailed === true || undefined, report, output: report ?? "", recovered: true };
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
    throw error;
  }
}

export function forgetResult(root: string, session: string) {
  rmSync(checkpoint(root, session), { force: true });
}
