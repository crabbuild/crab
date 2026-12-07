import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { request as httpRequest } from "node:http";
import { createInterface } from "node:readline";
import { chromium, expect } from "@playwright/test";

const [, , value, head] = process.argv;
const origin = new URL(value);
assert.equal(origin.protocol, "http:");
assert.equal(origin.hostname, "127.0.0.1");
assert.match(head, /^[0-9a-f]{40}$/);
const root = "/api/repos/team/private/releases";
const payload = Buffer.from("Original release asset bytes\n".repeat(512));
const sha256 = createHash("sha256").update(payload).digest("hex");
const file = {
  name: "recovery.bin",
  mimeType: "application/octet-stream",
  buffer: payload,
};
const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const browser = await chromium.launch();
let unfinished;
try {
  const page = await browser.newPage({ baseURL: origin.origin });
  page.setDefaultTimeout(20_000);
  page.on("dialog", (dialog) => dialog.accept());
  await page.goto("/team/private/releases/new");
  await page
    .getByRole("link", { name: "Continue to sign in", exact: true })
    .click();
  await page.getByLabel("Tag name", { exact: true }).fill("asset-recovery");
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Asset recovery");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("Original notes");
  await page
    .getByRole("button", { name: "Publish release", exact: true })
    .click();
  await expect(page).toHaveURL(/\/releases\/tag\/asset-recovery$/);
  await page
    .getByRole("button", { name: "Edit Asset recovery", exact: true })
    .click();
  const requests = [];
  const isUpload = (request) =>
    request.method() === "POST" &&
    new URL(request.url()).pathname === `${root}/1/assets`;
  page.on("request", (request) => {
    if (isUpload(request)) requests.push(new URL(request.url()).search);
  });
  const devtools = await page.context().newCDPSession(page);
  await devtools.send("Fetch.enable", {
    patterns: [
      {
        urlPattern: `${origin.origin}${root}/1/assets?*`,
        requestStage: "Response",
      },
    ],
  });
  let committed;
  let interceptionError;
  devtools.on(
    "Fetch.requestPaused",
    async ({ requestId, request, responseStatusCode }) => {
      try {
        if (
          request.method !== "POST" ||
          new URL(request.url).pathname !== `${root}/1/assets`
        )
          return await devtools.send("Fetch.continueRequest", { requestId });
        assert.equal(responseStatusCode, 201);
        const body = await devtools.send("Fetch.getResponseBody", {
          requestId,
        });
        committed = JSON.parse(
          body.base64Encoded
            ? Buffer.from(body.body, "base64").toString()
            : body.body,
        );
        await devtools.send("Fetch.failRequest", {
          requestId,
          errorReason: "Failed",
        });
      } catch (error) {
        interceptionError = error;
        await devtools.send("Fetch.failRequest", {
          requestId,
          errorReason: "Failed",
        });
      }
    },
  );
  const failed = page.waitForEvent("requestfailed", {
    predicate: isUpload,
    timeout: 45_000,
  });
  await page
    .locator(".release-assets-editor input[type=file]")
    .setInputFiles(file);
  await failed;
  if (interceptionError) throw interceptionError;
  assert.equal(committed.assets.length, 1);
  assert.equal(committed.assets[0].digest, `sha256:${sha256}`);
  const query = requests[0];
  const id = new URLSearchParams(query).get("request_id");
  assert.equal(committed.assets[0].id, id);
  await devtools.detach();
  console.log(JSON.stringify({ phase: "reply-lost", id, query }));
  const resumed = await Promise.race([
    lines.next(),
    new Promise((_, reject) => {
      const timer = setTimeout(
        () => reject(new Error("Restart controller timed out")),
        90_000,
      );
      timer.unref();
    }),
  ]);
  assert.equal(resumed.value, "continue-assets");
  await page.reload();
  assert.equal(requests.length, 1, "Reload must not replay an upload");
  const session = await (await page.request.get("/api/session")).json();
  const catalog = await (await page.request.get("/api/repos")).json();
  const repo = catalog.repositories.find(
    (item) => item.owner === "team" && item.name === "private",
  );
  assert.ok(repo);
  const headers = {
    Origin: origin.origin,
    "X-CSRF-Token": session.csrf,
    "X-Crab-Repository-Id": repo.id,
  };
  const before = await (await page.request.get(`${root}/1`)).json();
  const advanced = await page.request.patch(`${root}/1`, {
    headers,
    data: {
      version: before.version,
      title: before.title,
      body: "Later notes",
      prerelease: false,
      draft: false,
    },
  });
  assert.equal(advanced.status(), 200);
  // Recovery waits behind a header chip named by its panel title.
  await page
    .getByRole("button", { name: "Saved release work", exact: true })
    .click();
  const recovery = page.getByRole("region", {
    name: "Saved release work",
    exact: true,
  });
  await recovery
    .getByLabel("Reselect original release assets")
    .setInputFiles({ ...file, buffer: Buffer.alloc(payload.length, 7) });
  await recovery
    .getByRole("button", { name: "Retry original asset uploads", exact: true })
    .click();
  await expect(
    recovery.getByRole("alert").filter({ hasText: "SHA256" }),
  ).toBeVisible();
  assert.equal(requests.length, 1);
  await recovery
    .getByLabel("Reselect original release assets")
    .setInputFiles(file);
  const retry = page.waitForResponse((response) =>
    isUpload(response.request()),
  );
  await recovery
    .getByRole("button", { name: "Retry original asset uploads", exact: true })
    .click();
  const response = await retry;
  assert.equal(response.status(), 200);
  assert.equal(requests.length, 2);
  assert.equal(requests[1], query);
  const recovered = await response.json();
  assert.equal(recovered.assets.length, 1);
  assert.equal(recovered.assets[0].id, id);
  assert.equal(recovered.body, "Later notes");
  const download = await page.request.get(`${root}/1/assets/${id}`);
  assert.equal(download.status(), 200);
  assert.deepEqual(await download.body(), payload);

  // A real partial HTTP body reserves a current-version Pending ID without any
  // tab checkpoint. The writer discovers it through the actual native snapshot.
  const pendingId = randomUUID();
  const pendingSha = createHash("sha256").update("alpha").digest("hex");
  const pendingQuery = new URLSearchParams({
    request_id: pendingId,
    name: "unfinished.bin",
    version: String(recovered.version),
    size: "5",
    sha256: pendingSha,
  });
  const cookies = (await page.context().cookies(origin.origin))
    .map((cookie) => `${cookie.name}=${cookie.value}`)
    .join("; ");
  const delayed = new Promise((resolve, reject) => {
    unfinished = httpRequest(
      new URL(`${root}/1/assets?${pendingQuery}`, origin),
      {
        method: "POST",
        headers: {
          ...headers,
          Cookie: cookies,
          "Content-Type": "application/octet-stream",
          "Content-Length": "5",
        },
      },
      (reply) => {
        reply.resume();
        reply.on("end", () => resolve(reply.statusCode));
      },
    );
    unfinished.on("error", reject);
    unfinished.setTimeout(30_000, () =>
      unfinished.destroy(new Error("Owned partial upload timed out")),
    );
    unfinished.flushHeaders();
    unfinished.write("al");
  });
  // Observe rejections immediately even if a preceding assertion ends this phase.
  delayed.catch(() => {});
  await expect
    .poll(async () =>
      (await (await page.request.get(`${root}/1`)).json()).pending_assets?.some(
        (item) => item.id === pendingId,
      ),
    )
    .toBe(true);
  await page.reload();
  const negative = page.waitForResponse(
    (reply) =>
      reply.request().method() === "DELETE" &&
      new URL(reply.url()).pathname === `${root}/1/assets/${pendingId}`,
  );
  await page
    .getByRole("button", {
      name: "Cancel or remove unfinished.bin",
      exact: true,
    })
    .click();
  const cancelled = await negative;
  assert.equal(cancelled.status(), 200);
  assert.equal((await cancelled.json()).version, recovered.version);
  unfinished.end("pha");
  assert.equal(await delayed, 410);
  const final = await (await page.request.get(`${root}/1`)).json();
  assert.equal(final.version, recovered.version);
  assert.equal(final.assets.length, 1);
  assert.deepEqual(final.pending_assets, []);
  const repeat = await page.request.post(`${root}/1/assets?${pendingQuery}`, {
    headers: { ...headers, "Content-Type": "application/octet-stream" },
    data: "alpha",
  });
  assert.equal(repeat.status(), 410);
  await expect(
    page.getByRole("button", {
      name: "Cancel or remove unfinished.bin",
      exact: true,
    }),
  ).toHaveCount(0);
  console.log(
    JSON.stringify({
      phase: "complete",
      id,
      request_count: requests.length,
      cancelled: pendingId,
      version: final.version,
      asset_count: final.assets.length,
      sha256,
    }),
  );
} finally {
  unfinished?.destroy();
  await browser.close();
  process.stdin.destroy();
}
