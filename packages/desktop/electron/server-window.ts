import { app, dialog, BrowserWindow, ipcMain, net, session, type Session } from "electron";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { isIP } from "node:net";
import path from "node:path";
import { serverCommand } from "./server-account";
import { nativeBinaries } from "./native-binaries";
import { serverURL, validRepository, type ServerCommand, type ServerTarget } from "./crab-server";

const contentTypes: Record<string, string> = {
  ".js": "text/javascript", ".mjs": "text/javascript", ".css": "text/css",
  ".wasm": "application/wasm", ".woff2": "font/woff2", ".svg": "image/svg+xml",
  ".json": "application/json", ".zip": "application/zip", ".html": "text/html",
};
const pagePolicy = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self' https://extensions.duckdb.org; style-src 'self' 'unsafe-inline'; worker-src 'self' blob:; img-src 'self' data: blob:; media-src 'self' blob:; frame-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
const sessions = new Map<string, Promise<Session>>();

// session.fetch cancels manual redirects. For interactive sign-in the
// browser must follow each hop so callbacks return to the bundled screens.
function navigate(session: Session, request: Request): Promise<Response> {
  return new Promise((resolve, reject) => {
    const outgoing = net.request({
      url: request.url, method: request.method, session, redirect: "manual",
      bypassCustomProtocolHandlers: true, credentials: "include",
      headers: Object.fromEntries(request.headers),
    });
    outgoing.once("error", reject);
    outgoing.once("redirect", (status, _method, destination) => {
      resolve(new Response(null, { status, headers: { Location: destination } }));
    });
    outgoing.once("response", response => {
      const headers = new Headers();
      for (const [name, values] of Object.entries(response.headers)) {
        for (const value of values) headers.append(name, value);
      }
      const status = response.statusCode;
      const body = new ReadableStream({
        start(controller) {
          response.on("data", chunk => controller.enqueue(chunk));
          response.once("end", () => controller.close());
          response.once("error", error => controller.error(error));
        },
        cancel() { outgoing.abort(); },
      });
      resolve(new Response([204, 205, 304].includes(status) ? null : body, { status, headers }));
    });
    if (request.body) void request.arrayBuffer().then(data => outgoing.end(Buffer.from(data)), reject);
    else outgoing.end();
  });
}

async function screenSession(origin: string) {
  const key = createHash("sha256").update(origin).digest("hex");
  const root = app.isPackaged ? path.join(process.resourcesPath, "server-ui") : path.join(app.getAppPath(), "server/dist");
  const index = await readFile(path.join(root, "index.html"));
  const native = session.fromPartition("persist:crab-server-" + key);
  native.setPermissionRequestHandler((_contents, _permission, answer) => answer(false));
  native.setPermissionCheckHandler(() => false);
  // Keep browser authentication, CSRF and uploads on the server's own origin.
  // Only the application shell and its build assets come from the installation.
  native.protocol.handle(new URL(origin).protocol.slice(0, -1), async request => {
    const url = new URL(request.url);
    const html = request.headers.get("accept")?.includes("text/html");
    if (url.origin === origin && request.method === "GET") {
      const asset = url.pathname.startsWith("/assets/");
      const navigation = html &&
        !/^\/(api|auth|git|login)(\/|$)/.test(url.pathname);
      if (asset || navigation) {
        const name = asset ? url.pathname.slice(1) : "index.html";
        if (!name.split("/").every(part => /^[\w.-]+$/.test(part) && part !== "." && part !== "..")) {
          return new Response(null, { status: 404 });
        }
        const headers = {
          "Content-Type": contentTypes[path.extname(name)] ?? "application/octet-stream",
          "X-Content-Type-Options": "nosniff",
          "Referrer-Policy": "same-origin",
          "Content-Security-Policy": pagePolicy,
        };
        // Python packages must never be able to fetch the authenticated API.
        if (/^assets\/python-worker-[\w-]+\.js$/.test(name)) {
          // Match the server's worker policy. CSP host sources only match
          // DNS names and 127.0.0.1, so other IPs use the pinned CDN runtime.
          const cdn = "https://cdn.jsdelivr.net/pyodide/";
          const host = url.hostname.replace(/^\[|\]$/g, "");
          const assets = isIP(host) && host !== "127.0.0.1" ? cdn : origin + "/assets/";
          headers["Content-Security-Policy"] = `default-src 'none'; script-src ${assets} 'wasm-unsafe-eval'; connect-src ${assets} https://pypi.org https://files.pythonhosted.org ${cdn}`;
        }
        try {
          return new Response(asset ? await readFile(path.join(root, name)) : index, { headers });
        } catch { return new Response(null, { status: 404 }); }
      }
    }
    // Chromium normally adds Origin after the protocol handler. Forward
    // same-origin mutations with the initiating page's verified origin.
    if (url.origin === origin && !["GET", "HEAD"].includes(request.method) &&
        request.referrer.startsWith(origin + "/") && !request.headers.has("Origin")) {
      request.headers.set("Origin", origin);
    }
    if (html) return navigate(native, request);
    return native.fetch(request, { bypassCustomProtocolHandlers: true });
  });
  return native;
}

export function registerCrabServer(owner: () => BrowserWindow | null) {
  const binary = nativeBinaries({ packaged: app.isPackaged, appPath: app.getAppPath(), resourcesPath: process.resourcesPath, platform: process.platform, arch: process.arch }).crab;
  let login: AbortController | undefined;
  app.on("before-quit", () => login?.abort());
  ipcMain.handle("server:command", async (event, command: ServerCommand | null) => {
    if (!event.senderFrame || event.senderFrame !== owner()?.webContents.mainFrame) throw new Error("Use the Desktop window.");
    if (!command) { login?.abort(); return; }
    const controller = new AbortController();
    if (command.action === "login") {
      if (login) throw new Error("A sign-in is already in progress.");
      login = controller;
    }
    try {
      return await serverCommand(binary, command, controller.signal, code => {
        if (!event.sender.isDestroyed()) event.sender.send("server:code", code);
      });
    } finally {
      if (login === controller) login = undefined;
    }
  });
  ipcMain.handle("server:open", async (event, target: ServerTarget) => {
    if (!event.senderFrame || event.senderFrame !== owner()?.webContents.mainFrame) throw new Error("Open Crab Server from Desktop.");
    const url = new URL(serverURL(target));
    let pending = sessions.get(url.origin);
    if (!pending) {
      pending = screenSession(url.origin).catch(error => { sessions.delete(url.origin); throw error; });
      sessions.set(url.origin, pending);
    }
    const isolated = await pending;
    const open = async (destination: string) => {
      const win = new BrowserWindow({
        width: 1320, height: 880, minWidth: 680, minHeight: 480, title: "Crab Server",
        webPreferences: { session: isolated, sandbox: true, contextIsolation: true, nodeIntegration: false, webviewTag: false },
      });
      const contents = win.webContents;
      const allowed = (value: string) => {
        const next = new URL(value);
        return next.origin === url.origin || next.protocol === "https:";
      };
      contents.on("will-navigate", (e, value) => {
        if (!allowed(value)) return e.preventDefault();
        // The isolated renderer can only propose a repository on its own
        // server. The main window still requires a destination and confirmation.
        const next = new URL(value);
        const prefix = "/-/desktop/clone/";
        if (next.origin !== url.origin || !next.pathname.startsWith(prefix)) return;
        e.preventDefault();
        const repository = next.pathname.slice(prefix.length);
        const desktop = owner();
        if (!desktop || !validRepository(repository) || new URL(contents.getURL()).origin !== url.origin) return;
        desktop.webContents.send("server:clone", url.origin + "/" + repository + ".git");
        desktop.show();
      });
      contents.on("will-redirect", (e, value) => { if (!allowed(value)) e.preventDefault(); });
      contents.setWindowOpenHandler(({ url: next }) => {
        if (allowed(next)) void open(next).catch(() => dialog.showErrorBox("Crab Server", "Could not open this page."));
        return { action: "deny" };
      });
      contents.on("page-title-updated", e => e.preventDefault());
      contents.on("did-navigate", (_e, location) => win.setTitle("Crab Server — " + new URL(location).origin));
      contents.on("before-input-event", (e, key) => {
        if (key.type !== "keyDown" || !(key.meta || key.control)) return;
        if (key.key === "[") { e.preventDefault(); contents.navigationHistory.goBack(); }
        if (key.key === "]") { e.preventDefault(); contents.navigationHistory.goForward(); }
      });
      try { await win.loadURL(destination); }
      catch (error) { if (!win.isDestroyed()) win.destroy(); throw error; }
    };
    await open(url.href);
  });
}
