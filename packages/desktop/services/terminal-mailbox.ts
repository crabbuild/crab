import { randomUUID, createHmac, timingSafeEqual } from "node:crypto";
import { closeSync, constants, fstatSync, mkdtempSync, openSync, readdir, readSync, renameSync, rmSync, unlinkSync, watch, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Agent sandboxes can permit temporary files while denying loopback.
// Only this helper's mailbox operations reach the existing terminal API.
export function openMailbox(env: Record<string, string>, failed: () => void, local?: (args: string[]) => unknown, target?: () => Record<string, string> | undefined) {
  const dir = mkdtempSync(join(tmpdir(), "crab-mail-"));
  const lifetime = new AbortController();
  const token = env.CRAB_DESKTOP_TOKEN;
  const cleanup = () => rmSync(dir, { recursive: true, force: true });
  async function deliver(body: string) {
    const args: unknown = JSON.parse(body);
    if (!Array.isArray(args) || !(args.length === 1 && args[0] === "receive" ||
        args.length === 2 && args[0] === "ack" && typeof args[1] === "string" ||
        args.length === 3 && ["send", "ask"].includes(args[0]) && args[1] === "parent" && typeof args[2] === "string")) {
      throw new Error("Invalid mailbox operation");
    }
    if (local) return { value: local(args) };
    // A warm adapter has a mailbox-only key. Use the current tab's credentials
    // for a single delivery and never hand those credentials to the adapter.
    const route = target ? target() : env;
    if (!route) throw new Error("No active turn");
    const response = await fetch("http://127.0.0.1:" + route.CRAB_DESKTOP_PORT + "/terminal/helper", {
      method: "POST", redirect: "error", body,
      headers: { authorization: "Bearer " + route.CRAB_DESKTOP_TOKEN, "x-crab-terminal": route.CRAB_DESKTOP_TERMINAL_ID },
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

  let pending: { id: string; accept: () => void } | undefined;
  function steer(text: string) {
    if (pending || lifetime.signal.aborted || typeof text !== "string" || !text.trim() || text.length > 4096) throw new Error("Steering unavailable");
    const id = randomUUID();
    const proof = createHmac("sha256", token).update(id).update(text).digest("base64url");
    const file = join(dir, id + ".steer");
    writeFileSync(file + ".tmp", JSON.stringify({ text, proof }), { mode: 0o600, flag: "wx" });
    renameSync(file + ".tmp", file);
    return new Promise<{ accepted: boolean }>((resolve, reject) => {
      const timer = setTimeout(() => {
        pending = undefined;
        try { rmSync(file, { force: true }); } catch { failed(); }
        reject(new Error("Pi did not confirm steering. Check task output before retrying."));
      }, 4000);
      pending = { id, accept() {
        clearTimeout(timer);
        pending = undefined;
        resolve({ accepted: true });
      } };
    });
  }

  try {
    function dispatch(name: string | null) {
      if (pending && name === pending.id + ".accepted") {
        pending.accept();
        try { unlinkSync(join(dir, name)); } catch { failed(); }
      }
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
    return Object.assign(() => {
      lifetime.abort();
      clearInterval(reconcile);
      watcher.close();
      // Cleanup failure must not suppress the PTY exit event.
      try { cleanup(); } catch { console.warn("Cannot remove terminal mailbox"); }
    }, { steer });
  } catch (error) {
    cleanup();
    throw error;
  }
}
