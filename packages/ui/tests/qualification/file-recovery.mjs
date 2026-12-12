import assert from "node:assert/strict";
import { createInterface } from "node:readline";
import { chromium, expect } from "@playwright/test";

const [, , originValue, seed] = process.argv;
const origin = new URL(originValue);
assert.equal(origin.protocol, "http:");
assert.equal(origin.hostname, "127.0.0.1");
assert.match(seed, /^[0-9a-f]{40}$/);
const root = "/api/repos/team/private";
const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ baseURL: origin.origin });
  page.setDefaultTimeout(20_000);
  page.on("dialog", (dialog) =>
    dialog.type() === "beforeunload" ? dialog.accept() : dialog.dismiss(),
  );
  await page.goto("/team/private/new/main");
  await page
    .getByRole("link", { name: "Continue to sign in", exact: true })
    .click();
  let head = seed;
  const receipts = [];
  for (const kind of ["text", "upload"]) {
    const path = `${root}/${kind === "text" ? "contents" : "uploads"}`;
    const isCommand = (request) =>
      request.method() === "POST" && new URL(request.url()).pathname === path;
    const requests = [];
    const observe = (request) => {
      if (isCommand(request)) requests.push(request.postData());
    };
    page.on("request", observe);
    await page.goto(`/team/private/${kind === "text" ? "new" : "upload"}/main`);
    const bytes = Buffer.from([0, 255, 10, 128]);
    const file = {
      name: "recovered.bin",
      mimeType: "application/octet-stream",
      buffer: bytes,
    };
    if (kind === "text") {
      await page.getByLabel("File name", { exact: true }).fill("recovered.txt");
      await page
        .getByLabel("File content", { exact: true })
        .fill("Exact file recovery\n");
      await page
        .getByRole("button", { name: "Commit changes…", exact: true })
        .click();
    } else await page.getByLabel("Choose files to upload").setInputFiles(file);
    await page.getByLabel("Commit message").fill(`Original ${kind} command`);
    const devtools = await page.context().newCDPSession(page);
    let committed;
    let interceptionError;
    // endpoint() retains an empty query delimiter; the handler still guards
    // the exact POST path before withholding a real committed response.
    await devtools.send("Fetch.enable", {
      patterns: [
        { urlPattern: `${origin.origin}${path}*`, requestStage: "Response" },
      ],
    });
    devtools.on(
      "Fetch.requestPaused",
      async ({ requestId, request, responseStatusCode }) => {
        try {
          if (
            request.method !== "POST" ||
            new URL(request.url).pathname !== path
          ) {
            await devtools.send("Fetch.continueRequest", { requestId });
            return;
          }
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
      predicate: isCommand,
      timeout: 45_000,
    });
    await page
      .getByRole("button", { name: "Commit changes", exact: true })
      .click();
    const raw = (await failed).postData();
    if (interceptionError) throw interceptionError;
    assert.ok(committed);
    assert.equal(requests.length, 1);
    const input = JSON.parse(raw);
    assert.match(input.request_id, /^[0-9a-f-]{36}$/);
    assert.equal(input.expected_head, head);
    assert.equal(input.branch, "refs/heads/main");
    assert.equal(input.message, `Original ${kind} command`);
    assert.equal(committed.request_id, input.request_id);
    assert.match(committed.commit, /^[0-9a-f]{40}$/);
    if (kind === "text") {
      const review = page.getByRole("dialog");
      await expect(review).toContainText(
        "Recover the original command in Saved file command",
      );
      await review
        .getByRole("button", { name: "Cancel changes", exact: true })
        .click();
    }
    // Recovery waits behind a header chip named by its panel title.
    const chip = page.getByRole("button", {
      name: "Saved file command",
      exact: true,
    });
    const recovery = page.getByRole("region", {
      name: "Saved file command",
      exact: true,
    });
    await chip.click();
    await expect(
      recovery.getByRole("button", { name: "Retry original file command" }),
    ).toBeEnabled();
    await devtools.send("Fetch.disable");
    await devtools.detach();
    page.off("request", observe);
    // A later real publication makes tip/path preconditions obsolete. It must
    // not change the frozen command or authorize a second Git commit.
    const session = await (await page.request.get("/api/session")).json();
    const advance = await page.request.post(`${root}/contents`, {
      headers: {
        "x-csrf-token": session.csrf,
        "x-crab-repository-id": committed.repository_id,
        Origin: origin.origin,
      },
      data: {
        request_id: crypto.randomUUID(),
        branch: input.branch,
        expected_head: committed.commit,
        path_hex: Buffer.from(`advance-${kind}.txt`).toString("hex"),
        content: "Later publication\n",
        message: `Advance after ${kind}`,
      },
    });
    assert.equal(advance.status(), 201);
    const later = await advance.json();
    head = later.commit;
    console.log(
      JSON.stringify({
        phase: "reply-lost",
        kind,
        commit: committed.commit,
        advanced: head,
        request_id: input.request_id,
      }),
    );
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
    assert.equal(resumed.done, false);
    assert.equal(resumed.value, `continue-${kind}`);
    page.on("request", observe);
    await page.reload();
    await chip.click();
    await expect(
      recovery.getByRole("button", { name: "Retry original file command" }),
    ).toBeEnabled();
    assert.equal(requests.length, 1, "Reload must not replay automatically");
    if (kind === "upload")
      await recovery
        .getByLabel("Reselect original upload files")
        .setInputFiles(file);
    const reply = page.waitForResponse((response) =>
      isCommand(response.request()),
    );
    await recovery
      .getByRole("button", { name: "Retry original file command" })
      .click();
    const response = await reply;
    assert.equal(response.status(), 201);
    assert.equal(response.request().postData(), raw);
    assert.deepEqual(await response.json(), committed);
    await expect(recovery.getByRole("status")).toContainText(committed.commit);
    await expect(
      recovery.getByRole("button", { name: "Retry original file command" }),
    ).toHaveCount(0);
    assert.equal(requests.length, 2);
    receipts.push({
      kind,
      commit: committed.commit,
      advanced: head,
      request_id: input.request_id,
    });
    page.off("request", observe);
  }
  console.log(JSON.stringify({ phase: "complete", receipts }));
} finally {
  await browser.close();
  process.stdin.destroy();
}
