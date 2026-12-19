import { EventEmitter } from "node:events";
import { execFile } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { promisify } from "node:util";
import { serve } from "../native-shell/transport.mjs";
import { profileVault } from "../native-shell/vault.mjs";

const [, , executable, profile] = process.argv;
const root = path.dirname(process.execPath);
const run = promisify(execFile);
let window: BrowserWindow | undefined;
let closing = false;
let install = false;
let finishUpdate: ((install: boolean) => Promise<number>) | undefined;
let bootstrap: NodeJS.Timeout;

async function action(kind: string, value: string, signal?: AbortSignal) {
  const { stdout } = await run(executable, ["--desktop-" + kind, value], { windowsHide: true, signal });
  return stdout;
}

export class WebContents extends EventEmitter {
  readonly id = 1;
  readonly mainFrame = Object.freeze({});
  isDestroyed() { return window?.webContents !== this; }
  send(channel: string, ...args: unknown[]) {
    if (!this.isDestroyed()) window?.transport?.send(channel, ...args);
  }
}

export interface IpcMainInvokeEvent { sender: WebContents; senderFrame: object }
type Handle<A extends unknown[]> = (event: IpcMainInvokeEvent, ...args: A) => unknown;
const handlers = new Map<string, Handle<unknown[]>>();
export const ipcMain = {
  handle<A extends unknown[]>(channel: string, listener: Handle<A>) {
    if (handlers.has(channel)) throw new Error("Duplicate service: " + channel);
    handlers.set(channel, listener as Handle<unknown[]>);
  },
  removeHandler(channel: string) { handlers.delete(channel); },
};

export const app = Object.assign(new EventEmitter(), {
  getPath: (_name: "userData") => profile,
  getAppPath: () => root,
  getVersion: (): string => JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")).version,
  quit() {
    if (closing) return;
    closing = true;
    window?.close();
    app.emit("before-quit");
    app.emit("will-quit", { preventDefault() {} });
  },
  onExit(finalize: (install: boolean) => Promise<number>) { finishUpdate = finalize; },
  exit(code: number) {
    if (!finishUpdate) process.exit(code);
    void finishUpdate(install && code === 0).then(
      result => process.exit(code || result),
      error => { console.error("Update finalization failed", error); process.exit(1); },
    );
  },
});
export type App = typeof app;

export function startServices(start: () => Promise<void>) {
  // The Rust owner holds stdin open until its window exits. Bound startup
  // so a failed service never leaves the host waiting for its initial URL.
  bootstrap = setTimeout(() => process.exit(1), 60_000);
  process.stdin.once("data", chunk => { install = chunk.toString() === "I"; });
  process.stdin.resume();
  process.stdin.on("end", app.quit);
  process.on("SIGTERM", app.quit);
  void start().catch(error => {
    console.error(error);
    app.quit();
  });
}

export const shell = {
  openExternal(url: string) {
    if (!["http:", "https:", "mailto:"].includes(new URL(url).protocol)) throw new Error("Unsupported external URL");
    return action("open", url);
  },
  openPath: (file: string) => action("open", file),
  showItemInFolder: (file: string) => action("open", path.dirname(file)),
  trashItem: (file: string) => action("trash", file),
};

export const safeStorage = profileVault(profile);
export type SafeStorage = typeof safeStorage;
export interface MessageBoxOptions {
  type: string; title?: string; message: string; detail?: string; buttons?: string[];
  defaultId?: number; cancelId?: number; checkboxLabel?: string; checkboxChecked?: boolean; signal?: AbortSignal;
}
export interface MessageBoxReturnValue { response: number; checkboxChecked: boolean }
export const dialog = {
  async showOpenDialog(_parent: BrowserWindow, options: { title: string; properties: string[]; filters?: unknown[] }) {
    const picked = await action(options.properties.includes("openDirectory") ? "folder" : "file", options.title);
    return { canceled: !picked, filePaths: picked ? [picked] : [] };
  },
  async showMessageBox(parent: BrowserWindow | MessageBoxOptions, options?: MessageBoxOptions): Promise<MessageBoxReturnValue> {
    const body = options ?? parent;
    if (body instanceof BrowserWindow) throw new Error("Missing dialog options");
    const { message, detail, buttons, checkboxLabel, signal } = body;
    const text = [message, detail, buttons?.[1]].filter(Boolean).join("\n\n");
    const accepted = await action(buttons ? "confirm" : "error", text, signal) === "true";
    // A changed host key requires a second, explicit acknowledgement.
    const checked = accepted && checkboxLabel && await action("confirm", checkboxLabel, signal) === "true";
    return { response: accepted ? 1 : 0, checkboxChecked: Boolean(checked) };
  },
  showErrorBox(title: string, message: string) { void action("error", title + "\n" + message).catch(console.error); },
};

export class BrowserWindow extends EventEmitter {
  static getAllWindows() { return window ? [window] : []; }
  readonly webContents = new WebContents();
  transport?: Awaited<ReturnType<typeof serve>>;
  constructor() { super(); window = this; }
  isDestroyed() { return window !== this; }
  async open(directory: string, media: (request: Request) => Promise<Response>) {
    const sender = this.webContents;
    this.transport = await serve({
      directory, profile, media,
      invoke(channel: string, args: unknown[]) {
        const handler = handlers.get(channel);
        if (!handler) throw new Error("No handler registered for " + channel);
        return handler({ sender, senderFrame: sender.mainFrame }, ...args);
      },
      disconnected: () => sender.emit("render-process-gone"),
    });
    clearTimeout(bootstrap);
    process.stdout.write(this.transport.url + "\n");
  }
  close() {
    if (this.isDestroyed()) return;
    this.transport?.close();
    window = undefined;
    this.webContents.emit("destroyed");
    this.emit("closed");
  }
}
