import { copyFileSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { rolldown } from "rolldown";

const { dependencies } = JSON.parse(readFileSync("package.json", "utf8"));
const out = "dist-services";
rmSync(out, { recursive: true, force: true });
mkdirSync(out);
const entries = ["main", "daemon/daemon-main", "local-file-watcher-worker", "local-file-watcher",
  "agent", "file-transfers", "local-provider", "remote-provider", "ssh-known-hosts", "env/userShellEnv",
  "ssh-manager", "ssh-router", "ssh-capabilities", "ssh-deployer", "storage-connections", "ssh-runtime", "host", "daemon/daemon-server", "daemon/init", "term-router",
  "ssh-terminal", "ssh-ipc", "in-process-bridge", "terminal-reattach", "terminal-persistence", "terminal-agent-command"];
const bundle = await rolldown({
  input: Object.fromEntries(entries.map(name => [name, "services/" + name + ".ts"])),
  platform: "node",
  external: id => Object.hasOwn(dependencies, id),
});
await bundle.write({ dir: out, format: "cjs", entryFileNames: "[name].cjs", chunkFileNames: "[name]-[hash].cjs" });
await bundle.close();
copyFileSync("services/pi-steer.mjs", out + "/pi-steer.mjs");
copyFileSync("services/jupyter-runtime.py", out + "/jupyter-runtime.py");
const preload = await rolldown({ input: "services/preload.ts", platform: "browser" });
await preload.write({ file: out + "/bridge.js", format: "iife" });
await preload.close();
