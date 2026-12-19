import { execFile } from "node:child_process";
import { createInterface } from "node:readline";
import { serverOrigin, type ServerCommand, type ServerAccount, type ServerCatalog } from "./crab-server";

export function serverArguments(command: ServerCommand) {
  const origin = new URL(serverOrigin(command.origin));
  if (origin.protocol !== "https:") throw new Error("Git sign-in requires HTTPS.");
  const args = ["--hostname", origin.host, "--json"];
  switch (command.action) {
    case "status": case "logout":
      return ["auth", command.action, ...args];
    case "login":
      return ["auth", "login", "--headless", ...args];
    case "list": {
      const { owner, after } = command;
      if (typeof owner !== "string" || (owner && !/^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,99}$/.test(owner))) throw new Error("Invalid owner.");
      if (after !== undefined && (typeof after !== "string" || after.length > 8192)) throw new Error("Invalid repository cursor.");
      return ["repo", "list", ...args, ...(after ? ["--after=" + after] : []), ...(owner ? [owner] : [])];
    }
    default: throw new Error("Unknown Crab Server command.");
  }
}

export async function serverCommand(binary: string, command: ServerCommand, signal: AbortSignal, showCode: (code: string) => void) {
  const args = serverArguments(command);
  const login = command.action === "login";
  return new Promise<ServerAccount | ServerCatalog>((resolve, reject) => {
    const child = execFile(binary, args, {
      signal, timeout: login ? 660_000 : 60_000, windowsHide: true, maxBuffer: 4 * 1024 * 1024,
    }, (error, output) => {
      // Only the CLI's structured result crosses IPC. Never send process
      // diagnostics or device authorization responses to the renderer.
      try {
        const result = JSON.parse(output);
        if (error || result.error || result.version !== "1.0" || !result.data) {
          reject(new Error(result.error?.message ?? "Crab Server request failed."));
          return;
        }
        resolve(result.data);
      } catch {
        reject(new Error(signal.aborted ? "Sign-in cancelled." : "Crab Server did not return a result. Check the address and connection."));
      }
    });
    child.stdin?.end();
    if (login && child.stderr) {
      const prompt = "Open " + serverOrigin(command.origin) + "/-/login/device and enter code ";
      createInterface({ input: child.stderr }).on("line", line => {
        if (line.startsWith(prompt) && /^[A-Z0-9]{5}-[A-Z0-9]{5}$/.test(line.slice(prompt.length))) showCode(line.slice(prompt.length));
      });
    }
  });
}
