import { createHmac, timingSafeEqual } from "node:crypto";
import { closeSync, constants, fstatSync, mkdtempSync, openSync, readdir, readSync, renameSync, rmSync, unlinkSync, watch, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Agent sandboxes can permit temporary files while denying loopback.
// Only this helper's two mailbox operations reach the existing terminal API.
export function openMailbox(env: Record<string, string>, failed: () => void, local?: (args: string[]) => unknown) {
  const dir = mkdtempSync(join(tmpdir(), "crab-mail-"));
  const lifetime = new AbortController();
  const token = env.CRAB_DESKTOP_TOKEN;
  const cleanup = () => rmSync(dir, { recursive: true, force: true });
  async function deliver(body: string) {
    const args: unknown = JSON.parse(body);
    if (!Array.isArray(args) || !(args.length === 1 && args[0] === "receive" ||
        args.length === 3 && args[0] === "send" && args[1] === "parent" && typeof args[2] === "string")) {
      throw new Error("Invalid mailbox operation");
    }
    if (local) return { value: local(args) };
    const response = await fetch("http://127.0.0.1:" + env.CRAB_DESKTOP_PORT + "/terminal/helper", {
      method: "POST", redirect: "error", body,
      headers: { authorization: "Bearer " + token, "x-crab-terminal": env.CRAB_DESKTOP_TERMINAL_ID },
      signal: AbortSignal.any([lifetime.signal, AbortSignal.timeout(7000)]),
    });
    const text = await response.text();
    if (!response.ok) throw new Error(text || "Desktop rejected the message");
    return { value: JSON.parse(text) };
  }

  async function accept(id: string) {
    const request = join(dir, id + ".request");
    let fd;
    try {
      fd = openSync(request, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    } catch { return; } // A single rename can generate several watch events.
    // The CLI prefixes the JSON with a base64url SHA-256 tag and a newline.
    const bytes = Buffer.alloc(44 + 8192);
    let body: string;
    try {
      unlinkSync(request);
      const stat = fstatSync(fd);
      if (!stat.isFile() || stat.size > bytes.length || stat.size <= 44 ||
          readSync(fd, bytes, 0, stat.size, 0) !== stat.size) return;
      body = bytes.toString("utf8", 44, stat.size);
      const proof = createHmac("sha256", token).update(id).update(body).digest("base64url");
      if (!timingSafeEqual(bytes.subarray(0, 43), Buffer.from(proof))) return;
    } finally {
      closeSync(fd);
    }
    const result = await deliver(body).catch(error => {
      failed();
      return { error: { code: "REQUEST_FAILED", message: error.message, retryable: false } };
    });
    if (lifetime.signal.aborted) return;
    const file = join(dir, id);
    writeFileSync(file, JSON.stringify(result), { mode: 0o600, flag: "wx" });
    renameSync(file, file + ".reply");
  }

  try {
    function dispatch(name: string | null) {
      const match = name?.match(/^([a-f0-9]{32})\.request$/);
      if (match) void accept(match[1]).catch(failed);
    }
    const watcher = watch(dir, (_, name) => dispatch(name)).on("error", failed);
    // File notifications can coalesce or omit names. Reconcile only this running
    // helper's inbox within the CLI's 10s deadline, leaving 7s for delivery.
    // accept unlinks the request before awaiting delivery, so it runs once.
    const reconcile = setInterval(() => {
      readdir(dir, (error, names) => {
        if (lifetime.signal.aborted) return;
        if (error) return failed();
        names.forEach(dispatch);
      });
    }, 2000);
    reconcile.unref();
    env.CRAB_DESKTOP_MAILBOX = dir;
    return () => {
      lifetime.abort();
      clearInterval(reconcile);
      watcher.close();
      // Cleanup failure must not suppress the PTY exit event.
      try { cleanup(); } catch { console.warn("Cannot remove terminal mailbox"); }
    };
  } catch (error) {
    cleanup();
    throw error;
  }
}
