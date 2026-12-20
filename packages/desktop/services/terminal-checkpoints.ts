import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import type { AgentResult } from "./terminal-agent-output";

export interface CheckoutSnapshot {
  head: string;
  branch: string;
  files: { path: string; code: string }[];
  truncated: boolean;
}

// Capture HEAD and the two status columns in the same Git invocation.
// Do this in the process owner: the renderer may be gone for hours.
export function checkoutSnapshot(cwd: string): Promise<CheckoutSnapshot | undefined> {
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
            files.push({ path: file, code });
          }
        }
        resolve({ head, branch, files, truncated });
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
    const data = { session: result.session, exitCode, snapshot, report: keepReport ? result.report : undefined };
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
    const { session: id, snapshot, exitCode, report } = JSON.parse(readFileSync(checkpoint(root, session), "utf8"));
    if ((id !== undefined && (typeof id !== "string" || !/^[a-f0-9-]{36}$/i.test(id))) ||
        (exitCode !== undefined && !Number.isInteger(exitCode)) ||
        (report !== undefined && (typeof report !== "string" || report.length > 4096)) ||
        (snapshot && (typeof snapshot.head !== "string" || typeof snapshot.branch !== "string" ||
          !Array.isArray(snapshot.files) || snapshot.files.length > 256 ||
          !snapshot.files.every((file: CheckoutSnapshot["files"][number]) =>
            typeof file?.path === "string" && typeof file.code === "string")))) throw new Error("Invalid agent checkpoint");
    return { session: id, snapshot, exitCode, report, output: report ?? "", recovered: true };
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
    throw error;
  }
}

export function forgetResult(root: string, session: string) {
  rmSync(checkpoint(root, session), { force: true });
}
