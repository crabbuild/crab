// Isolated CloudFront harness: real gate/origin HTTP, with fixture-sized bodies.
import { createServer } from "node:http";
import { createHandler } from "../../deploy/downloads/edge.mjs";

const [origin, port] = process.argv.slice(2);
const cache = new Map();
let bodies = 0;
let checks = 0;
const handler = createHandler("https://fixture.invalid", async (url, request) => {
  checks++;
  return fetch(origin + url.pathname + url.search, { method: "HEAD", redirect: "manual", headers: {
    "x-crab-download-probe": "1",
    ...(request.headers.range?.length === 1 ? { range: request.headers.range[0].value } : {}),
    ...(request.headers["if-range"] ? { "if-range": request.headers["if-range"].map((header) => header.value).join(",") } : {}),
  } });
});
const event = (eventType, request, response) => ({ Records: [{ cf: {
  config: { eventType }, request, response,
} }] });
const headers = (source) => Object.fromEntries([...source].map(([name, value]) => [name, [{ key: name, value }]]));
const server = createServer(async (incoming, outgoing) => {
  try {
    const url = new URL(incoming.url, "http://fixture.invalid");
    if (url.pathname === "/stats") {
      outgoing.end(JSON.stringify({ bodies, checks }));
      return;
    }
    const request = { method: incoming.method, uri: url.pathname, querystring: url.search.slice(1), headers: headers(new Headers(incoming.headers)) };
    const admitted = await handler(event("viewer-request", request));
    if (admitted.status) {
      outgoing.writeHead(Number(admitted.status), Object.fromEntries(Object.entries(admitted.headers).map(([name, values]) => [name, values[0].value])));
      outgoing.end();
      return;
    }
    let cached = cache.get(url.pathname);
    if (!cached) {
      const response = await fetch(origin + url.pathname + url.search, { redirect: "manual" });
      const body = Buffer.from(await response.arrayBuffer());
      if (body.length > 8 * 1024 * 1024) throw new Error("Fixture body exceeds its budget");
      bodies++;
      const tagged = await handler(event("origin-response", request, { status: String(response.status), headers: headers(response.headers) }));
      cached = { status: tagged.status, headers: tagged.headers, body };
      if (tagged.headers["cache-control"][0].value.includes("s-maxage=")) cache.set(url.pathname, cached);
    }
    const response = await handler(event("viewer-response", request, { status: cached.status, headers: structuredClone(cached.headers) }));
    outgoing.writeHead(Number(response.status), Object.fromEntries(Object.entries(response.headers).map(([name, values]) => [name, values[0].value])));
    outgoing.end(cached.body);
  } catch {
    outgoing.writeHead(502);
    outgoing.end();
  }
});
server.listen(Number(port), "127.0.0.1", () => process.stdout.write("ready\n"));
