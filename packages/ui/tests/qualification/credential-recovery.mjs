import assert from "node:assert/strict";
import { createInterface } from "node:readline";
import { chromium, expect } from "@playwright/test";

const [, , originValue, peerValue] = process.argv;
const [origin, peer] = [originValue, peerValue].map((value) => new URL(value));
for (const url of [origin, peer]) {
  assert.equal(url.protocol, "http:");
  assert.equal(url.hostname, "127.0.0.1");
}
const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ baseURL: origin.origin });
  page.setDefaultTimeout(20_000);
  const posts = [];
  page.on("request", (request) => {
    if (
      request.method() === "POST" &&
      ["/api/personal-access-tokens", "/api/s3-access-keys"].includes(
        new URL(request.url()).pathname,
      )
    )
      posts.push(request.postData());
  });
  await page.goto("/-/settings/tokens");
  await page
    .getByRole("link", { name: "Continue to sign in", exact: true })
    .click();
  for (const family of ["personal-access-tokens", "s3-access-keys"]) {
    const token = family === "personal-access-tokens";
    const route = token ? "/-/settings/tokens" : "/-/settings/s3-keys";
    const api = `/api/${family}`;
    const create = (request) =>
      request.method() === "POST" && new URL(request.url()).pathname === api;
    await page.goto(route);
    await page.getByLabel("Note", { exact: true }).fill(`Recovery ${family}`);
    const devtools = await page.context().newCDPSession(page);
    let secret;
    let access;
    let captureError;
    // endpoint() can retain an empty query delimiter. Keep the suffix match
    // paired with the exact creation-POST guard before losing any response.
    await devtools.send("Fetch.enable", {
      patterns: [
        { urlPattern: `${origin.origin}${api}*`, requestStage: "Response" },
      ],
    });
    devtools.on(
      "Fetch.requestPaused",
      async ({ requestId, request, responseStatusCode }) => {
        try {
          if (
            request.method !== "POST" ||
            new URL(request.url).pathname !== api
          ) {
            await devtools.send("Fetch.continueRequest", { requestId });
            return;
          }
          assert.equal(responseStatusCode, 201);
          const body = await devtools.send("Fetch.getResponseBody", {
            requestId,
          });
          let result;
          try {
            result = JSON.parse(
              body.base64Encoded
                ? Buffer.from(body.body, "base64").toString()
                : body.body,
            );
          } catch {
            throw new Error("Invalid credential issuance JSON");
          }
          assert.equal(result.state, "issued");
          secret = token
            ? result.credential.token
            : result.credential.secret_access_key;
          access = token
            ? result.credential.id
            : result.credential.access_key_id;
          assert.equal(typeof secret, "string");
          await devtools.send("Fetch.failRequest", {
            requestId,
            errorReason: "Failed",
          });
        } catch (error) {
          captureError = error;
          await devtools.send("Fetch.failRequest", {
            requestId,
            errorReason: "Failed",
          });
        }
      },
    );
    const before = posts.length;
    const lost = page.waitForEvent("requestfailed", {
      predicate: create,
      timeout: 45_000,
    });
    await page
      .getByRole("button", {
        name: token ? "Generate token" : "Generate key",
        exact: true,
      })
      .click();
    const raw = (await lost).postData();
    if (captureError) throw captureError;
    await devtools.detach();
    const input = JSON.parse(raw);
    // Recovery waits behind a header chip named by its panel title.
    const title = token ? "Saved token request" : "Saved S3 key request";
    const chip = page.getByRole("button", { name: title, exact: true });
    const saved = page.getByRole("region", { name: title, exact: true });
    await chip.click();
    await expect(
      saved.getByRole("button", {
        name: "Inspect original credential request",
        exact: true,
      }),
    ).toBeEnabled();
    const journals = await page.evaluate(
      (prefix) =>
        Object.entries(sessionStorage)
          .filter(([key]) => key.startsWith(prefix))
          .map(([, content]) => content),
      `crab.${token ? "personal-tokens" : "s3-keys"}.submission.v1:`,
    );
    assert.equal(journals.length, 1);
    assert.ok(!journals[0].includes(secret), "Secret entered browser storage");
    const journal = JSON.parse(journals[0]);
    assert.deepEqual(Object.keys(journal).sort(), ["format", "intent"]);
    assert.deepEqual(Object.keys(journal.intent).sort(), [
      "account",
      "body",
      "family",
      "prepared",
    ]);
    assert.deepEqual(journal.intent.body, input);
    assert.equal(journal.intent.prepared, raw);
    async function inspectPeer() {
      const session = await (
        await page.request.get(`${origin.origin}/api/session`)
      ).json();
      const response = await page.request.post(
        `${peer.origin}${api}/requests/status`,
        {
          headers: {
            "Content-Type": "application/json",
            Origin: peer.origin,
            "X-CSRF-Token": session.csrf,
          },
          data: raw,
        },
      );
      assert.equal(response.status(), 200);
      const status = await response.json();
      assert.deepEqual(Object.keys(status).sort(), [
        "credential_id",
        "request_id",
        "state",
      ]);
      assert.equal(status.request_id, input.request_id);
      return status;
    }
    const active = await inspectPeer();
    assert.equal(active.state, "active");
    assert.equal(
      token ? access : access.slice(4).toLowerCase(),
      token ? active.credential_id : active.credential_id.replaceAll("-", ""),
    );
    async function checkpoint(phase) {
      console.log(
        JSON.stringify({
          phase,
          family,
          request_id: input.request_id,
          credential_id: active.credential_id,
        }),
      );
      const next = await Promise.race([
        lines.next(),
        new Promise((_, reject) => {
          const timer = setTimeout(
            () => reject(new Error("Restart controller timed out")),
            150_000,
          );
          timer.unref();
        }),
      ]);
      assert.equal(next.done, false);
      assert.equal(next.value, `continue-${phase}`);
    }
    await checkpoint("reply-lost");
    // A fresh real sign-in must retain account-owned recovery without becoming
    // the issuer of this earlier request. No creation is replayed by the UI.
    await page.goto(`/auth/login?return_to=${encodeURIComponent(route)}`);
    const current = await (
      await page.request.get(`${origin.origin}/api/session`)
    ).json();
    assert.notEqual(current.sign_in_id, input.expected_sign_in_id);
    await page.reload();
    await chip.click();
    await expect(
      saved.getByRole("button", {
        name: "Inspect original credential request",
        exact: true,
      }),
    ).toBeEnabled();
    assert.equal(posts.length, before + 1, "Reload/sign-in replayed issuance");
    for (const [action, label, state] of [
      ["status", "Inspect original credential request", "active"],
      ["cancel", "Cancel or revoke original credential", "revoked"],
    ]) {
      const reply = page.waitForResponse(
        (response) =>
          response.request().method() === "POST" &&
          new URL(response.url()).pathname === `${api}/requests/${action}`,
      );
      await saved.getByRole("button", { name: label, exact: true }).click();
      const response = await reply;
      assert.equal(response.status(), 200);
      assert.equal(response.request().postData(), raw);
      const status = await response.json();
      assert.equal(status.credential_id, active.credential_id);
      assert.equal(status.state, state);
      await expect(
        saved.getByRole("status").getByText(`Original request: ${state}`, {
          exact: true,
        }),
      ).toBeVisible();
    }
    await checkpoint("revoked");
    assert.equal((await inspectPeer()).state, "revoked");
    const inventory = await (
      await page.request.get(`${peer.origin}${api}`)
    ).json();
    assert.equal(inventory.state, "ready");
    assert.ok(
      !(token ? inventory.items : inventory.keys).some((item) =>
        token ? item.id === access : item.access_key_id === access,
      ),
    );
    assert.equal(posts.length, before + 1);
    assert.ok(
      !(
        await page.evaluate(() =>
          JSON.stringify(Object.entries(sessionStorage)),
        )
      ).includes(secret),
    );
    secret = undefined;
  }
  console.log(JSON.stringify({ phase: "complete" }));
} finally {
  await browser.close();
  process.stdin.destroy();
}
