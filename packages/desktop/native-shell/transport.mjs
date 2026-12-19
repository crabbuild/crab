import { randomBytes } from "node:crypto";
import { createReadStream, readFileSync, statSync, writeFileSync, renameSync, unlinkSync, watch } from "node:fs";
import { createServer } from "node:http";
import path from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { WebSocketServer } from "ws";

const types = {
  ".js": "text/javascript", ".mjs": "text/javascript", ".css": "text/css", ".json": "application/json",
  ".svg": "image/svg+xml", ".png": "image/png", ".wasm": "application/wasm",
  ".woff": "font/woff", ".woff2": "font/woff2", ".ttf": "font/ttf",
};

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
  let client;
  let origin;
  const server = createServer(async (request, response) => {
    const refuse = () => response.writeHead(404).end();
    if (request.headers.host !== origin.host || !["GET", "HEAD"].includes(request.method)) return refuse();
    response.setHeader("Referrer-Policy", "no-referrer");
    response.setHeader("X-Content-Type-Options", "nosniff");
    response.setHeader("Cross-Origin-Resource-Policy", "same-origin");
    response.setHeader("Cache-Control", "no-store");
    try {
      const url = new URL(request.url, origin);
      if (url.origin !== origin.origin) return refuse();
      if (request.method === "GET" && url.pathname === "/" + entry) {
        // Reload gets a fresh one-use URL. Never reopen a spent launch URL
        // or overwrite newer in-memory settings with the last disk snapshot.
        const state = Buffer.from(JSON.stringify(socketKey ? {} : readSettings(settings))).toString("base64");
        client?.terminate();
        client = undefined;
        socketKey = entry;
        entry = randomBytes(32).toString("hex");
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
          .replace("<head>", '<head><script src="/bridge.js" data-reload="' + entry + '" data-settings="' + state + '"></script>'));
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
    if (!socketKey || client || request.headers.host !== origin.host || request.headers.origin !== origin.origin ||
        request.url !== "/ipc" || request.headers["sec-websocket-protocol"] !== socketKey) {
      return socket.destroy();
    }
    sockets.handleUpgrade(request, socket, head, ws => {
      client = ws;
      activate();
      ws.on("error", () => ws.terminate());
      ws.on("close", disconnected);
      ws.on("message", async data => {
        let message;
        try { message = JSON.parse(data.toString()); } catch { return ws.close(1007); }
        if (!Number.isSafeInteger(message?.id) || !Array.isArray(message.args)) return ws.close(1007);
        const { id, channel, args, omitted = [] } = message;
        if (!Array.isArray(omitted) || omitted.some(i => !Number.isSafeInteger(i) || i < 0 || i >= args.length)) return ws.close(1007);
        for (const i of omitted) args[i] = undefined;
        try {
          let value;
          if (channel === "native:settings") {
            writeFileSync(settings + ".tmp", JSON.stringify(args[0]), { mode: 0o600 });
            renameSync(settings + ".tmp", settings);
          } else {
            value = await invoke(channel, args);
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
  return {
    url: origin.href + entry,
    send(channel, ...args) { client?.send(JSON.stringify({ channel, args })); },
    close() {
      watcher.close();
      server.close();
      client?.terminate();
      sockets.close();
    },
  };
}
