import test from "node:test";
import assert from "node:assert/strict";
import { createHandler } from "./edge.mjs";

const uri = `/downloads/cached/00000000-0000-0000-0000-000000000001/0/${"a".repeat(40)}/6d6f64656c`;
const event = (eventType = "viewer-request", overrides = {}) => ({ Records: [{ cf: {
  config: { eventType },
  request: { method: "GET", uri, querystring: "ticket=opaque", headers: {}, ...overrides },
  response: { status: "200", headers: { "x-crab-download-authorized": [{ value: "1" }], etag: [{ value: '"hash"' }], "content-length": [{ value: "32" }] } },
} }] });

test("every request authorizes before a shared cache hit, including after revocation", async () => {
  let allowed = true;
  let probes = 0;
  let bodyReads = 0;
  const cache = new Map();
  const handler = createHandler("https://crab.example", async (url) => {
    probes++;
    assert.equal(url.origin, "https://crab.example");
    assert.equal(url.search, "?ticket=opaque");
    return new Response(null, { status: allowed ? 200 : 403, headers: { "x-crab-download-authorized": "1", etag: '"hash"', "content-length": "13", "x-crab-download-range": "full" } });
  });
  async function download() {
    const admitted = await handler(event());
    if (admitted.status) return admitted.status;
    if (!cache.has(admitted.uri)) {
      bodyReads++;
      cache.set(admitted.uri, "verified file");
    }
    return cache.get(admitted.uri);
  }
  assert.equal(await download(), "verified file");
  assert.equal(await download(), "verified file");
  allowed = false;
  assert.equal(await download(), "403");
  assert.deepEqual({ probes, bodyReads }, { probes: 3, bodyReads: 1 });
});

test("range and HEAD requests retain semantics without forwarding browser credentials", async () => {
  let selected = "bytes=10-20";
  const handler = createHandler("https://crab.example", async () => new Response(null, { headers: { "x-crab-download-authorized": "1", etag: '"hash"', "content-length": "32", "x-crab-download-range": selected } }));
  for (const method of ["GET", "HEAD"]) {
    const request = (await handler(event("viewer-request", { method, headers: {
      range: [{ value: "bytes=10-20" }], "if-range": [{ value: '"hash"' }],
      cookie: [{ value: "browser-session" }], authorization: [{ value: "secret" }],
    } })));
    assert.equal(request.method, method);
    assert.equal(request.headers.range?.[0]?.value, method === "GET" ? "bytes=10-20" : undefined);
    assert.equal(request.headers["if-range"]?.[0]?.value, method === "GET" ? '"hash"' : undefined);
    assert.equal(request.headers.cookie, undefined);
    assert.equal(request.headers.authorization, undefined);
  }
  selected = "full";
  const mismatched = await handler(event("viewer-request", { headers: {
    range: [{ value: "bytes=10-20" }], "if-range": [{ value: '"other"' }],
  } }));
  assert.equal(mismatched.headers.range, undefined);
  assert.equal(mismatched.headers["if-range"], undefined);
});

test("malformed tickets, unrelated paths and unavailable authority never reach cache lookup", async () => {
  let probes = 0;
  const handler = createHandler("https://crab.example", async () => { probes++; throw new Error("offline"); });
  for (const overrides of [
    { method: "POST" }, { uri: "/api/repos" }, { querystring: "" },
    { querystring: "ticket=a&ticket=b" }, { querystring: "ticket=a&other=b" },
    { querystring: "ticket=%2Fbad" }, { uri: uri.replace("6d6f64656c", "%36d6f64656c") },
    { uri: uri.replace("/0/", "/00/") },
  ]) assert.equal((await handler(event("viewer-request", overrides))).status, "403");
  assert.equal(probes, 0);
  assert.equal((await handler(event())).status, "503");
  for (const status of [429, 500, 503, 504]) {
    const busy = createHandler("https://crab.example", async () => new Response(null, { status }));
    assert.equal((await busy(event())).status, "503");
  }
});

test("incomplete authorization responses never admit a warm representation", async () => {
  for (const fields of [
    {}, { etag: '"hash"' }, { "content-length": "32" },
    { etag: '"hash"', "content-length": "-1" },
  ]) {
    const handler = createHandler("https://crab.example", async () => new Response(null, {
      headers: { "x-crab-download-authorized": "1", "x-crab-download-range": "full", ...fields },
    }));
    assert.equal((await handler(event())).status, "503");
  }
});

test("the production authority probe bypasses intermediary caches", async (t) => {
  const probe = t.mock.method(globalThis, "fetch", async (_url, options) => {
    assert.equal(options.method, "HEAD");
    assert.equal(options.redirect, "manual");
    assert.equal(options.cache, "no-store");
    assert.equal(options.headers["cache-control"], "no-store");
    assert.equal(options.headers["x-crab-download-probe"], "1");
    return new Response(null, { headers: {
      "x-crab-download-authorized": "1", etag: '"hash"', "content-length": "0", "x-crab-download-range": "full",
    } });
  });
  const handler = createHandler("https://crab.example");
  assert.equal((await handler(event())).uri, uri);
  assert.equal(probe.mock.callCount(), 1);
});

test("only admitted complete origin bodies enter the CDN cache; browsers always receive no-store", async () => {
  const handler = createHandler("https://crab.example");
  for (const status of ["200", "206", "403", "404", "503"]) {
    const origin = event("origin-response");
    origin.Records[0].cf.response.status = status;
    const cached = await handler(origin);
    assert.equal(cached.headers["cache-control"][0].value.includes("s-maxage"), status === "200");
    const viewer = event("viewer-response");
    viewer.Records[0].cf.response = cached;
    const response = await handler(viewer);
    assert.equal(response.headers["cache-control"][0].value, "private, no-store");
    assert.equal(response.headers["x-crab-download-authorized"], undefined);
  }
  const unproven = event("origin-response");
  unproven.Records[0].cf.response.headers = {};
  assert.equal((await handler(unproven)).headers["cache-control"][0].value, "private, no-store");
  const streaming = event("origin-response", { uri: uri.replace("/cached/", "/stream/") });
  assert.equal((await handler(streaming)).headers["cache-control"][0].value, "private, no-store");
});

test("metadata-only, unframed, encoded and oversized responses cannot seed the cache", async () => {
  const handler = createHandler("https://crab.example");
  for (const change of [
    (cf) => { cf.request.method = "HEAD"; },
    (cf) => { delete cf.response.headers["content-length"]; },
    (cf) => { delete cf.response.headers.etag; },
    (cf) => { cf.response.headers.etag[0].value = ""; },
    (cf) => { cf.response.headers["content-length"][0].value = "50000000001"; },
    (cf) => { cf.response.headers["content-encoding"] = [{ value: "gzip" }]; },
    (cf) => { cf.response.headers["content-range"] = [{ value: "bytes 0-31/32" }]; },
  ]) {
    const input = event("origin-response");
    change(input.Records[0].cf);
    assert.equal((await handler(input)).headers["cache-control"][0].value, "private, no-store");
  }
});

test("the gate applies authoritative range failures and rejects an incomplete range policy", async () => {
  for (const [fields, status, expected] of [
    [{ "content-range": "bytes */32" }, 416, "416"],
    [{ "content-range": "broken" }, 416, "503"],
    [{}, 200, "503"],
    [{ "x-crab-download-range": "bytes=1-2,4-5" }, 200, "503"],
  ]) {
    const handler = createHandler("https://crab.example", async () => new Response(null, { status, headers: {
      "x-crab-download-authorized": "1", etag: '\"hash\"', "content-length": "32", ...fields,
    } }));
    const result = await handler(event("viewer-request", { headers: { range: [{ value: "bytes=32-" }] } }));
    assert.equal(result.status, expected);
    if (expected === "416") assert.equal(result.headers["content-range"][0].value, "bytes */32");
  }
});
