import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer, request as forward } from "node:http";
import { createInterface } from "node:readline";
import { chromium, expect } from "@playwright/test";

const upstream = new URL(process.argv[2]);
assert.equal(upstream.protocol, "http:");
assert.equal(upstream.hostname, "127.0.0.1");
const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
async function next() {
  const result = await Promise.race([
    lines.next(),
    new Promise((_, reject) => {
      setTimeout(
        () => reject(new Error("Controller timed out")),
        150_000,
      ).unref();
    }),
  ]);
  assert.equal(result.done, false);
  return result.value;
}
let armed;
const proxy = createServer((incoming, outgoing) => {
  // Host, request target and payload remain signed exactly as the child sent
  // them; only the TCP destination changes. No credential headers are logged.
  const request = forward(
    {
      hostname: upstream.hostname,
      port: upstream.port,
      method: incoming.method,
      path: incoming.url,
      headers: incoming.headers,
    },
    (response) => {
      const fault =
        incoming.method === "PUT" &&
        new URL(incoming.url, upstream).pathname === armed?.path;
      if (!fault) {
        outgoing.writeHead(response.statusCode, response.headers);
        response.pipe(outgoing);
        return;
      }
      response.resume();
      response.on("end", () => {
        armed.committed =
          response.statusCode >= 200 && response.statusCode < 300;
        armed.etag = response.headers.etag;
        // A real successful PUT acknowledgement is replaced by a fatal403.
        // object_store maps it to PermissionDenied; Store does not retry it.
        outgoing.writeHead(403, { "content-type": "application/xml" });
        outgoing.end("<Error><Code>AccessDenied</Code></Error>");
      });
    },
  );
  request.on("error", () => {
    outgoing.writeHead(502);
    outgoing.end();
  });
  incoming.pipe(request);
});
let browser;
try {
  proxy.listen(0, "127.0.0.1");
  await once(proxy, "listening");
  console.log(
    JSON.stringify({
      phase: "proxy-ready",
      endpoint: `http://127.0.0.1:${proxy.address().port}`,
    }),
  );
  const config = JSON.parse(await next());
  const origin = new URL(config.origin);
  assert.equal(origin.protocol, "http:");
  assert.equal(origin.hostname, "127.0.0.1");
  browser = await chromium.launch();
  const page = await browser.newPage({ baseURL: origin.origin });
  page.setDefaultTimeout(20_000);
  await page.goto("/-/settings/tokens");
  await page
    .getByRole("link", { name: "Continue to sign in", exact: true })
    .click();
  for (const family of ["personal-access-tokens", "s3-access-keys"]) {
    const token = family === "personal-access-tokens";
    const api = `/api/${family}`;
    const route = token ? "/-/settings/tokens" : "/-/settings/s3-keys";
    const journalPrefix = `crab.${token ? "personal-tokens" : "s3-keys"}.submission.v1:`;
    const name = `Pending ${family}`;
    let raw;
    let cid;
    let posts = 0;
    let captureError;
    await page.route(`${origin.origin}${api}*`, async (interception) => {
      const request = interception.request();
      if (
        request.method() !== "POST" ||
        new URL(request.url()).pathname !== api
      )
        return interception.continue();
      posts++;
      try {
        raw = request.postData();
        const session = await (await page.request.get("/api/session")).json();
        const status = await page.request.post(`${api}/requests/status`, {
          headers: { Origin: origin.origin, "X-CSRF-Token": session.csrf },
          data: JSON.parse(raw),
        });
        assert.equal(status.status(), 200);
        const absent = await status.json();
        assert.equal(absent.state, "absent");
        cid = absent.credential_id;
        const record = token ? "personal-tokens" : "s3-keys";
        const path =
          `/${config.bucket}/${config.prefix}/.crab/http-server/v1/auth/${record}/${cid.replaceAll("-", "")}.json`
            .split("/")
            .map(encodeURIComponent)
            .join("/");
        armed = { path, committed: false };
        await interception.continue();
      } catch (error) {
        captureError = error;
        await interception.abort();
      }
    });
    await page.goto(route);
    await page.getByLabel("Note", { exact: true }).fill(name);
    const response = page.waitForResponse(
      (reply) =>
        reply.request().method() === "POST" &&
        new URL(reply.url()).pathname === api,
    );
    await page
      .getByRole("button", {
        name: token ? "Generate token" : "Generate key",
        exact: true,
      })
      .click();
    const creation = await response;
    if (captureError) throw captureError;
    assert.equal(creation.status(), 503);
    assert.equal(armed.committed, true);
    assert.equal(typeof armed.etag, "string");
    armed = undefined;
    // Delete only the exact public intent, simulating a lost tab checkpoint.
    const removed = await page.evaluate((prefix) => {
      const keys = Object.keys(sessionStorage).filter((key) =>
        key.startsWith(prefix),
      );
      for (const key of keys) sessionStorage.removeItem(key);
      return keys.length;
    }, journalPrefix);
    assert.equal(removed, 1);
    await page.reload();
    const section = page.getByRole("region", {
      name: token ? "Unfinished token requests" : "Unfinished S3 key requests",
      exact: true,
    });
    const access = token ? cid : `CRAB${cid.replaceAll("-", "").toUpperCase()}`;
    await expect(section.getByText(access, { exact: true })).toBeVisible();
    await expect(section).toContainText(name);
    await expect(
      page.getByLabel(token ? "Personal access token" : "Secret access key", {
        exact: true,
      }),
    ).toHaveCount(0);
    assert.equal(posts, 1);
    const input = JSON.parse(raw);
    const checkpoint = async (phase) => {
      console.log(
        JSON.stringify({
          phase,
          family,
          request_id: input.request_id,
          credential_id: cid,
        }),
      );
      assert.equal(await next(), `continue-${phase}`);
    };
    await checkpoint("pending");
    const cancelled = page.waitForResponse(
      (reply) =>
        reply.request().method() === "DELETE" &&
        new URL(reply.url()).pathname === `${api}/${access}`,
    );
    await section
      .getByRole("button", { name: "Cancel or revoke", exact: true })
      .click();
    assert.equal((await cancelled).status(), 204);
    await expect(section).toHaveCount(0);
    await checkpoint("cancelled");
    await page.reload();
    await expect(section).toHaveCount(0);
    const session = await (await page.request.get("/api/session")).json();
    const terminal = await page.request.post(`${api}/requests/status`, {
      headers: { Origin: origin.origin, "X-CSRF-Token": session.csrf },
      data: JSON.parse(raw),
    });
    assert.equal(terminal.status(), 200);
    const status = await terminal.json();
    assert.equal(status.state, "cancelled");
    assert.equal(status.credential_id, cid);
    assert.equal(status.request_id, input.request_id);
    assert.equal(posts, 1);
    await page.unroute(`${origin.origin}${api}*`);
  }
  console.log(JSON.stringify({ phase: "complete" }));
} catch (error) {
  console.error(error);
  console.log(JSON.stringify({ phase: "failed" }));
  process.exitCode = 1;
} finally {
  await browser?.close();
  // Keep storage available while Rust drains its owned server, even on an
  // assertion failure. Closing controller stdin then releases the proxy.
  while (!(await lines.next()).done) {}
  proxy.closeAllConnections();
  await new Promise((resolve) => proxy.close(resolve));
  process.stdin.destroy();
}
