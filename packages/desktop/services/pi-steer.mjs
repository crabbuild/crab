import { createHmac } from "node:crypto";
import { readFileSync, unlinkSync, watch, writeFileSync } from "node:fs";
import { join } from "node:path";

// Only explicit, approved steering crosses into Pi's native turn queue.
// Normal messages remain available to the agent through receive.
export default function steering(pi) {
  const dir = process.env.CRAB_DESKTOP_MAILBOX;
  if (!dir) return;
  let watcher;
  pi.on("agent_start", () => {
    watcher?.close();
    watcher = watch(dir, (_, name) => {
      const id = name?.match(/^([0-9a-f-]{36})\.steer$/)?.[1];
      if (!id) return;
      try {
        const path = join(dir, name);
        const { text, proof } = JSON.parse(readFileSync(path, "utf8"));
        unlinkSync(path);
        if (createHmac("sha256", process.env.CRAB_DESKTOP_TOKEN).update(id).update(text).digest("base64url") !== proof) return;
        pi.sendUserMessage(text, { deliverAs: "steer" });
        writeFileSync(join(dir, id + ".accepted"), "", { flag: "wx", mode: 0o600 });
      } catch { /* Duplicate notifications or expired requests receive no receipt. */ }
    });
    watcher.on("error", () => watcher?.close());
    watcher.unref();
  });
  pi.on("agent_end", () => watcher?.close());
}
