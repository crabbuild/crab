import { maxBytes, schema, terminalArgs } from "./terminal-api.mjs";
import { createHmac, randomBytes } from "node:crypto";
import { createReadStream, readFileSync, statSync, writeFileSync, renameSync, unlinkSync, watch } from "node:fs";
import { createServer } from "node:http";
import path from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { WebSocket, WebSocketServer } from "ws";

const types = {
  ".js": "text/javascript", ".mjs": "text/javascript", ".css": "text/css", ".json": "application/json",
  ".svg": "image/svg+xml", ".png": "image/png", ".wasm": "application/wasm",
  ".woff": "font/woff", ".woff2": "font/woff2", ".ttf": "font/ttf",
};

function paneRequest({ view, cleanup }, channel, args) {
  if (view.kind === "terminal") {
    return args[0] === view.id && channel === (view.ssh ? "ssh:terminal-write" : "crab:term-write");
  }
  if (channel === "crab:open-url") return true;
  if (channel !== "crab:rpc") return false;
  const [method, params] = args;
  if (view.kind === "activity") return ["activity_file_transfers", "activity_file_sources"].includes(method);
  if (method === "media_close") return cleanup.has("media:" + params.media_id);
  if (!view.repo || params?.repo_id !== view.repo.repo_id) return false;
  if (method === "rpc/cancel") return cleanup.has("op:" + params.op_id);
  if (params.file_id && !cleanup.has("file:" + params.file_id)) return false;
  return ["file_diff", "file_open", "file_close", "read_range", "read_bytes", "read_text",
    "media_open", "git_status_porcelain", "stat", "file_chunks", "preview_hdf5", "preview_npy",
    "preview_npz", "preview_onnx", "preview_parquet", "preview_protobuf", "preview_safetensors",
    "preview_sqlite", "preview_stl", "preview_torch_checkpoint", "preview_zip"].includes(method);
}

function readSettings(file) {
  try { return JSON.parse(readFileSync(file, "utf8")); }
  catch (error) { if (error.code === "ENOENT") return {}; throw error; }
}

// The WebView gets one private entry URL over the owner's pipe. Never grant
// an IPC session to an arbitrary page that happens to know the TCP port.
export async function serve({ directory, profile, invoke, media, disconnected }) {
  let entry = randomBytes(32).toString("hex");
  let socketKey;
  const settings = path.join(profile, "renderer.json");
  const index = readFileSync(path.join(directory, "index.html"), "utf8");
  const sockets = new WebSocketServer({ noServer: true, maxPayload: 32 * 1024 * 1024 });
  // A terminal gets a scoped capability for this launch. The WebView's
  // single-use page URL and privileged IPC key must never enter a shell.
  const terminalKey = randomBytes(32);
  const endpointFile = path.join(profile, "terminal-endpoint");
  const attached = new Map();
  const tokenForLaunch = id => createHmac("sha256", terminalKey).update(id).digest("hex");
  const terminalToken = id => attached.get(id) ?? tokenForLaunch(id);
  let nextRequest = 0;
  const pending = new Map();
  const recent = new Set();
  let foreground;
  let client;
  // A pane has its own one-use bootstrap, never the primary reload key.
  // Keep its PTY backlog only until the second WebView starts listening.
  const panes = new Map();
  // Closing a webview can skip React cleanup. Release only this view's
  // handles and include opens that complete after its socket disappeared.
  async function release(args) {
    try { await invoke("crab:rpc", args); } catch { /* service already stopped */ }
  }
  async function paneRpc(pane, args) {
    const [method, { repo_id, native_session_id, op_id, media_id, file_id }] = args;
    const scope = { repo_id, native_session_id };
    const track = (key, close) => {
      if (pane.ws.readyState === 1) pane.cleanup.set(key, close);
      else void release(close);
    };
    const pending = op_id && method !== "rpc/cancel";
    if (pending) track("op:" + op_id, ["rpc/cancel", { ...scope, op_id }]);
    try {
      const result = await invoke("crab:rpc", args);
      if (result?.ok) {
        if (method === "file_open") track("file:" + result.value.file_id, ["file_close", { ...scope, file_id: result.value.file_id }]);
        if (method === "media_open") track("media:" + result.value.media_id, ["media_close", { media_id: result.value.media_id }]);
        if (method === "file_close") pane.cleanup.delete("file:" + file_id);
        if (method === "media_close") pane.cleanup.delete("media:" + media_id);
      }
      return result;
    } finally {
      if (pending) pane.cleanup.delete("op:" + op_id);
    }
  }
  function removePane(key) {
    const pane = panes.get(key);
    if (!pane) return;
    clearTimeout(pane.timer);
    panes.delete(key);
    pane.ws?.terminate();
    for (const args of pane.cleanup.values()) void release(args);
    pane.cleanup.clear();
  }
  function clearPanes() {
    for (const key of panes.keys()) removePane(key);
  }
  let origin;
  const server = createServer(async (request, response) => {
    const refuse = () => response.writeHead(404).end();
    if (request.headers.host !== origin.host) return refuse();
    if (request.method === "POST") {
      if (client?.readyState !== WebSocket.OPEN || request.headers.origin !== undefined ||
          request.headers["sec-fetch-site"] !== undefined) return refuse();
      const api = request.url === "/terminal/v1";
      if (api || request.url === "/terminal/helper") {
        const id = request.headers["x-crab-terminal"];
        const size = Number(request.headers["content-length"]);
        if (!id || request.headers.authorization !== "Bearer " + terminalToken(id)) return refuse();
        if (api) {
          response.setHeader("Content-Type", "application/json");
          response.setHeader("Cache-Control", "no-store");
        }
        const reject = (status, code, message) => api
          ? response.writeHead(status).end(JSON.stringify({ code, message, retryable: status === 429 }))
          : refuse();
        if (!(size > 0 && size <= maxBytes)) return reject(400, "INVALID_REQUEST", "Expected 1–8192 bytes of JSON");
        let args;
        let discovery = false;
        try {
          const chunks = [];
          for await (const chunk of request) chunks.push(chunk);
          args = JSON.parse(Buffer.concat(chunks).toString());
        } catch { return reject(400, "INVALID_REQUEST", "Invalid JSON"); }
        const requestId = api && args?.requestId;
        if (api) {
          try { args = terminalArgs(args); }
          catch (error) { return reject(400, "INVALID_REQUEST", error.message); }
          // Require a live owning tab even for discovery, just like --skill.
          discovery = !args;
          if (discovery) args = ["context"];
        }
        if (!Array.isArray(args) || !args.length || args.length > 16 ||
            args.some(arg => typeof arg !== "string" || /[\p{Cc}\p{Bidi_Control}]/u.test(arg))) {
          return reject(400, "INVALID_REQUEST", "Invalid terminal arguments");
        }
        if (["provider", "retry", "review-handoff", "steer", "focus", "peek", "worktree", "checks", "capabilities", "follow-up", "run", "continue", "resume", "history", "review", "merge", "cherry-pick", "discard", "show", "workflow", "storage", "conflicts"].includes(args[0]) && id !== foreground) {
          return reject(409, "NOT_SELECTED", "Select the local parent terminal");
        }
        if (pending.size >= 64) return reject(429, "BUSY", "Too many pending requests");
        if (client?.readyState !== WebSocket.OPEN) return refuse();
        if (requestId) {
          response.setHeader("X-Crab-Request-Id", requestId);
          const identity = id + ":" + requestId;
          if (recent.has(identity)) return reject(409, "DUPLICATE_REQUEST", "Already submitted. Check status before retrying.");
          recent.add(identity);
          if (recent.size > schema.requestId.recent) recent.delete(recent.values().next().value);
        }
        const key = ++nextRequest;
        const timer = setTimeout(() => api ? reject(408, "TIMEOUT", "Check status before retrying") :
          response.writeHead(408).end("Terminal unavailable or timed out"),
          ["steer", "delegate", "retry", "review-handoff", "follow-up", "run", "continue", "resume", "merge", "cherry-pick", "discard"].includes(args[0]) || (args[0] === "workflow" && args[1] === "run") ? 180000 :
            args[0] === "wait" ? 605000 : ["provider", "checks", "context", "conflicts", "storage", "events", "changes", "review", "commits", "diff", "show", "workflow"].includes(args[0]) ? 35000 : 5000);
        const renderer = client;
        response.on("close", () => {
          // A cancelled wait must not consume the next message. A launch
          // whose CLI has disappeared must not leave an actionable prompt.
          if (pending.delete(key) && renderer.readyState === WebSocket.OPEN) {
            renderer.send(JSON.stringify({ channel: "crab:term-cancel", args: [key] }));
          }
          clearTimeout(timer);
        });
        pending.set(key, result => {
          if (result.error !== undefined) response.writeHead(400).end(result.error);
          else response.writeHead(200).end(JSON.stringify(discovery ? schema : result.value ?? null));
        });
        client.send(JSON.stringify({ channel: "crab:term-helper", args: [key, id, args] }));
        return;
      }
      const match = /^\/terminal\/(changes|history|branches|worktrees|large-files)$/.exec(request.url);
      if (!match || !foreground ||
          request.headers.authorization !== "Bearer " + terminalToken(foreground)) return refuse();
      client.send(JSON.stringify({ channel: "crab:term-show", args: [foreground, match[1]] }));
      foreground = undefined;
      return response.writeHead(202).end();
    }
    if (!["GET", "HEAD"].includes(request.method)) return refuse();
    response.setHeader("Referrer-Policy", "no-referrer");
    response.setHeader("X-Content-Type-Options", "nosniff");
    response.setHeader("Cross-Origin-Resource-Policy", "same-origin");
    response.setHeader("Cache-Control", "no-store");
    try {
      const url = new URL(request.url, origin);
      if (url.origin !== origin.origin) return refuse();
      const key = url.pathname.slice(1);
      const pane = panes.get(key);
      if (request.method === "GET" && (key === entry || (pane && !pane.loaded))) {
        // Reload gets a fresh one-use URL. Never reopen a spent launch URL
        // or overwrite newer in-memory settings with the last disk snapshot.
        const state = Buffer.from(JSON.stringify(pane ? pane.settings : socketKey ? {} : readSettings(settings))).toString("base64");
        const descriptor = pane ? Buffer.from(JSON.stringify(pane.view)).toString("base64") : "";
        if (pane) {
          pane.loaded = true;
          delete pane.settings;
          delete pane.view.snapshot;
        } else {
          foreground = undefined;
          clearPanes();
          client?.terminate();
          client = undefined;
          socketKey = entry;
          entry = randomBytes(32).toString("hex");
        }
        const nonce = randomBytes(18).toString("base64");
        response.setHeader("Content-Security-Policy", [
          "default-src 'none'", "base-uri 'none'", "frame-ancestors 'none'", "form-action 'none'",
          "script-src 'self' 'nonce-" + nonce + "' 'wasm-unsafe-eval'",
          "style-src 'self' 'unsafe-inline'", "worker-src 'self' blob:", "font-src 'self' data:",
          "img-src 'self' blob: data: https:", "media-src 'self' blob: data:",
          "connect-src 'self' ws://" + origin.host + " https: blob: data:",
        ].join("; "));
        response.setHeader("Content-Type", "text/html; charset=utf-8");
        return response.end(index.replaceAll("<script>", '<script nonce="' + nonce + '">')
          .replace("<head>", '<head><script src="/bridge.js" data-reload="' + (pane ? "" : entry) + '" data-pane="' + descriptor + '" data-settings="' + state + '"></script>'));
      }
      if (url.pathname.startsWith("/media/")) {
        const destination = request.headers["sec-fetch-dest"];
        if (!client || (destination && !["image", "audio", "video", "empty"].includes(destination)) ||
            (request.headers.origin && request.headers.origin !== origin.origin) ||
            request.headers["sec-fetch-site"] === "cross-site") return refuse();
        const controller = new AbortController();
        response.on("close", () => controller.abort());
        const result = await media(new Request("crab-content://media/" + url.pathname.slice(7), {
          method: request.method, signal: controller.signal,
          headers: request.headers.range ? { Range: request.headers.range } : {},
        }));
        const headers = Object.fromEntries(result.headers);
        delete headers["access-control-allow-origin"];
        response.setHeader("Content-Security-Policy", "sandbox; default-src 'none'");
        response.writeHead(result.status, headers);
        if (result.body) await pipeline(Readable.fromWeb(result.body), response);
        else response.end();
        return;
      }
      const file = path.resolve(directory, "." + decodeURIComponent(url.pathname));
      if (!file.startsWith(directory + path.sep) || /\.html?$/i.test(file) || !statSync(file).isFile()) return refuse();
      response.setHeader("Content-Type", types[path.extname(file)] ?? "application/octet-stream");
      await pipeline(createReadStream(file), response);
    } catch {
      if (!response.headersSent) return refuse();
      response.destroy();
    }
  });

  // Consume a single coalesced request only once a WebView can take focus.
  function activate() {
    if (client?.readyState !== 1) return;
    try { unlinkSync(path.join(profile, "activate")); }
    catch (error) {
      if (error.code !== "ENOENT") console.error("Cannot consume activation request", error);
      return;
    }
    client.send(JSON.stringify({ channel: "native:activate", args: [] }));
  }
  const watcher = watch(profile, (_, name) => {
    if (!name || name === "activate") activate();
  });

  server.on("upgrade", (request, socket, head) => {
    const key = request.headers["sec-websocket-protocol"];
    const pane = panes.get(key);
    const admitted = pane ? pane.loaded && !pane.ws && client?.readyState === 1 : socketKey && key === socketKey && !client;
    if (!admitted || request.headers.host !== origin.host || request.headers.origin !== origin.origin || request.url !== "/ipc") {
      return socket.destroy();
    }
    sockets.handleUpgrade(request, socket, head, ws => {
      if (pane) {
        clearTimeout(pane.timer);
        pane.ws = ws;
        ws.on("close", () => removePane(key));
      } else {
        client = ws;
        activate();
        ws.on("close", disconnected);
      }
      ws.on("error", () => ws.terminate());
      ws.on("message", async data => {
        let message;
        try { message = JSON.parse(data.toString()); } catch { return ws.close(1007); }
        if (!Number.isSafeInteger(message?.id) || !Array.isArray(message.args)) return ws.close(1007);
        const { id, channel, args, omitted = [] } = message;
        if (!Array.isArray(omitted) || omitted.some(i => !Number.isSafeInteger(i) || i < 0 || i >= args.length)) return ws.close(1007);
        for (const i of omitted) args[i] = undefined;
        try {
          let value;
          if (pane && channel === "native:ready") {
            value = pane.replay;
            pane.replay = null;
          } else if (channel === "native:detach") {
            if (pane || ws !== client || panes.size >= 12) throw new Error("Close a detached window first.");
            const token = randomBytes(32).toString("hex");
            const [view, settings] = args;
            const timer = setTimeout(() => removePane(token), 30000);
            panes.set(token, { view, settings, timer, cleanup: new Map(), replay: view.kind === "terminal" ? "" : null });
            value = token;
          } else if (!pane && ws === client && channel === "native:terminal-focus") {
            foreground = typeof args[0] === "string" ? args[0] : undefined;
          } else if (!pane && ws === client && channel === "native:terminal-reply") {
            pending.get(args[0])?.(args[1]);
            pending.delete(args[0]);
          } else if (channel === "native:settings") {
            if (pane) throw new Error("Only the workspace saves settings.");
            writeFileSync(settings + ".tmp", JSON.stringify(args[0]), { mode: 0o600 });
            renameSync(settings + ".tmp", settings);
          } else {
            if (pane && !paneRequest(pane, channel, args)) throw new Error("Use the main workspace for this action.");
            value = pane && channel === "crab:rpc" ? await paneRpc(pane, args) : await invoke(channel, args);
          }
          if (channel === "crab:rpc" && args[0] === "media_open" && value?.ok) {
            value.value.url = "/media/" + encodeURIComponent(value.value.media_id);
          }
          ws.send(JSON.stringify({ id, value }));
        } catch (error) {
          ws.send(JSON.stringify({ id, error: error.message ?? String(error) }));
        }
      });
    });
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  origin = new URL("http://127.0.0.1:" + server.address().port);
  // A daemon shell can outlive the endpoint. Only the public address and
  // challenge go on disk. Proofs from an earlier launch expire on restart.
  const challenge = origin.port + ":" + randomBytes(32).toString("hex");
  writeFileSync(endpointFile + ".tmp", challenge, { mode: 0o600 });
  renameSync(endpointFile + ".tmp", endpointFile);
  return {
    url: origin.href + entry,
    challenge,
    registerProof(id, proof) {
      if (proof) attached.set(id, proof);
      else attached.delete(id);
    },
    terminalEnv(id) {
      const token = tokenForLaunch(id);
      const daemon = id.startsWith("term-d-");
      if (daemon) attached.set(id, createHmac("sha256", token).update(challenge).digest("base64"));
      return {
        ...(daemon ? { CRAB_DESKTOP_ENDPOINT: endpointFile } : {}),
        CRAB_DESKTOP_PORT: origin.port, CRAB_DESKTOP_TOKEN: token,
        CRAB_DESKTOP_TERMINAL_ID: id,
      };
    },
    send(channel, ...args) {
      const message = JSON.stringify({ channel, args });
      client?.send(message);
      for (const pane of panes.values()) {
        const view = pane.view;
        if (view.kind === "terminal") {
          const terminal = args[0];
          if (view.id !== (view.ssh ? terminal?.terminalId : terminal?.id)) continue;
          const events = view.ssh ? ["ssh:terminal-data", "ssh:terminal-closed"] : ["crab:term-data", "crab:term-exit"];
          if (!events.includes(channel)) continue;
          if (pane.replay !== null) {
            pane.replay = (pane.replay + (terminal.data ?? "\r\n[Session ended]")).slice(-262144);
            continue;
          }
        } else if (channel !== "crab:event" || view.kind !== "activity") continue;
        if (pane.ws?.readyState === 1) pane.ws.send(message);
      }
    },
    close() {
      clearPanes();
      watcher.close();
      server.close();
      client?.terminate();
      sockets.close();
    },
  };
}
