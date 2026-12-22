import { randomUUID } from "node:crypto";
import { mkdir, readdir, stat, unlink, writeFile } from "node:fs/promises";
import path from "node:path";

// Context can outlive the window for a durable task. Keep it out of Git,
// shell arguments, the task ledger and terminal scrollback.
const lifetime = 24 * 60 * 60 * 1000;

export function attachmentStore(profile: string) {
  const directory = path.join(profile, "agent-context");
  async function expire() {
    const files = await readdir(directory).catch((error: NodeJS.ErrnoException) => {
      if (error.code === "ENOENT") return [];
      throw error;
    });
    for (const name of files) {
      if (!/^[a-f0-9-]{36}\.json$/.test(name)) continue;
      const file = path.join(directory, name);
      if ((await stat(file)).mtimeMs < Date.now() - lifetime) await unlink(file);
    }
  }
  const sweep = () => expire().catch(error => console.warn("Cannot expire agent attachments", error));
  void sweep();
  setInterval(sweep, 3600000).unref();
  return async (contents: string) => {
    if (typeof contents !== "string" || Buffer.byteLength(contents) > 512 * 1024 || !Array.isArray(JSON.parse(contents))) {
      throw new Error("Expected a context list of up to 512 KiB");
    }
    await mkdir(directory, { recursive: true, mode: 0o700 });
    const file = path.join(directory, randomUUID() + ".json");
    await writeFile(file, contents, { flag: "wx", mode: 0o600 });
    return file;
  };
}
