import assert from "node:assert/strict";
import { createInterface } from "node:readline";
import { chromium, expect } from "@playwright/test";

const [, , originValue, head] = process.argv;
const origin = new URL(originValue);
assert.equal(origin.protocol, "http:");
assert.equal(origin.hostname, "127.0.0.1");
assert.match(head, /^[0-9a-f]{40}$/);
const api = "/api/repos/team/private/releases";
const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ baseURL: origin.origin });
  page.setDefaultTimeout(20_000);
  page.on("dialog", (dialog) =>
    dialog.type() === "beforeunload" ? dialog.accept() : dialog.dismiss(),
  );
  const requests = [];
  const isCreate = (request) =>
    request.method() === "POST" && new URL(request.url()).pathname === api;
  page.on("request", (request) => {
    if (isCreate(request)) requests.push(request.postData());
  });
  await page.goto("/team/private/releases/new");
  await page
    .getByRole("link", { name: "Continue to sign in", exact: true })
    .click();
  const receipts = [];
  for (const draft of [true, false]) {
    const kind = draft ? "draft" : "publish";
    const tag = `recovery-${kind}`;
    const title = `Recovered ${kind} release`;
    const notes = `Retained ${kind} notes after restart.`;
    await page.goto("/team/private/releases/new");
    await page.getByLabel("Tag name", { exact: true }).fill(tag);
    await page.getByLabel("Release title", { exact: true }).fill(title);
    await page
      .getByRole("textbox", { name: "Release notes", exact: true })
      .fill(notes);
    await page.reload();
    await expect(page.getByLabel("Tag name", { exact: true })).toHaveValue(tag);
    await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
      title,
    );
    await expect(
      page.getByRole("textbox", { name: "Release notes", exact: true }),
    ).toHaveValue(notes);
    const before = requests.length;
    const devtools = await page.context().newCDPSession(page);
    let committed;
    let interceptionError;
    // endpoint() retains an empty query delimiter; accept its suffix here,
    // while the handler below still requires the exact POST path.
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
          committed = JSON.parse(
            body.base64Encoded
              ? Buffer.from(body.body, "base64").toString()
              : body.body,
          );
          // Only the real committed reply is lost; no request or effect is mocked.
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
      predicate: isCreate,
      timeout: 45_000,
    });
    await page
      .getByRole("button", {
        name: draft ? "Save draft" : "Publish release",
        exact: true,
      })
      .click();
    const raw = (await failed).postData();
    if (interceptionError) throw interceptionError;
    assert.ok(committed);
    assert.equal(requests.length, before + 1);
    const input = JSON.parse(raw);
    assert.deepEqual(input, {
      // Publishing checks the fresh repository's initial policy. Drafts do not.
      ...(draft ? {} : { policy_version: 0 }),
      request_id: input.request_id,
      tag_name: tag,
      target_oid: head,
      title,
      body: notes,
      prerelease: false,
      draft,
    });
    assert.match(input.request_id, /^[0-9a-f-]{36}$/);
    assert.equal(committed.tag_name, tag);
    assert.equal(committed.target_oid, head);
    assert.equal(committed.draft, draft);
    await devtools.detach();
    // Recovery waits behind a header chip named by its panel title.
    const chip = page.getByRole("button", {
      name: "Saved release work",
      exact: true,
    });
    const recovery = page.getByRole("region", {
      name: "Saved release work",
      exact: true,
    });
    await chip.click();
    await expect(
      recovery.getByRole("button", {
        name: "Retry saved release submission",
        exact: true,
      }),
    ).toBeEnabled();
    console.log(
      JSON.stringify({
        phase: "reply-lost",
        kind,
        raw,
        number: committed.number,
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
    assert.equal(
      resumed.done,
      false,
      "Restart controller closed before recovery",
    );
    assert.equal(resumed.value, `continue-${kind}`);
    await page.reload();
    await chip.click();
    await expect(
      recovery.getByRole("button", {
        name: "Retry saved release submission",
        exact: true,
      }),
    ).toBeEnabled();
    assert.equal(
      requests.length,
      before + 1,
      "Reload must not replay automatically",
    );
    const reply = page.waitForResponse((response) =>
      isCreate(response.request()),
    );
    await recovery
      .getByRole("button", {
        name: "Retry saved release submission",
        exact: true,
      })
      .click();
    const response = await reply;
    assert.equal(response.status(), 201);
    assert.equal(response.request().postData(), raw);
    const recovered = await response.json();
    assert.equal(recovered.number, committed.number);
    assert.equal(recovered.created_at, committed.created_at);
    assert.equal(recovered.tag_name, tag);
    assert.equal(recovered.target_oid, head);
    assert.equal(recovered.draft, draft);
    assert.equal(requests.length, before + 2);
    await expect(recovery.getByRole("status")).toContainText("Confirmed");
    await expect(recovery.getByRole("status")).toContainText(
      `Release #${committed.number} · ${tag}`,
    );
    await expect(
      recovery.getByRole("button", {
        name: "Retry saved release submission",
        exact: true,
      }),
    ).toHaveCount(0);
    receipts.push({ kind, raw, number: committed.number });
  }
  // A CAS edit has no historical receipt: retain its exact proposal instead of
  // turning matching current state into a claim that this request succeeded.
  await page.goto("/team/private/releases/edit/recovery-draft");
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Edited draft after reply loss");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("Original CAS notes retained through restart.");
  await page.reload();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "Edited draft after reply loss",
  );
  const patches = [];
  page.on("request", (request) => {
    if (
      request.method() === "PATCH" &&
      new URL(request.url()).pathname === `${api}/${receipts[0].number}`
    )
      patches.push(request.postData());
  });
  const devtools = await page.context().newCDPSession(page);
  let edited;
  let editFailure;
  await devtools.send("Fetch.enable", {
    patterns: [
      {
        urlPattern: `${origin.origin}${api}/${receipts[0].number}*`,
        requestStage: "Response",
      },
    ],
  });
  devtools.on(
    "Fetch.requestPaused",
    async ({ requestId, request, responseStatusCode }) => {
      try {
        if (request.method !== "PATCH") {
          await devtools.send("Fetch.continueRequest", { requestId });
          return;
        }
        assert.equal(responseStatusCode, 200);
        const value = await devtools.send("Fetch.getResponseBody", {
          requestId,
        });
        edited = JSON.parse(
          value.base64Encoded
            ? Buffer.from(value.body, "base64").toString()
            : value.body,
        );
        await devtools.send("Fetch.failRequest", {
          requestId,
          errorReason: "Failed",
        });
      } catch (error) {
        editFailure = error;
        await devtools.send("Fetch.failRequest", {
          requestId,
          errorReason: "Failed",
        });
      }
    },
  );
  const lostEdit = page.waitForEvent("requestfailed", {
    predicate: (request) => request.method() === "PATCH",
    timeout: 45000,
  });
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  const raw = (await lostEdit).postData();
  if (editFailure) throw editFailure;
  assert.equal(edited.version, 2);
  assert.equal(patches.length, 1);
  await devtools.detach();
  const chip = page.getByRole("button", {
    name: "Saved release work",
    exact: true,
  });
  const recovery = page.getByRole("region", {
    name: "Saved release work",
    exact: true,
  });
  await chip.click();
  await expect(
    recovery.getByRole("button", {
      name: "Compare current release",
      exact: true,
    }),
  ).toBeEnabled();
  const saved = await page.evaluate(
    () =>
      Object.entries(sessionStorage).find(([key]) =>
        key.startsWith("crab.releases.submission.v1:"),
      )?.[1],
  );
  assert.ok(saved);
  assert.equal(JSON.parse(saved).intent.prepared, raw);
  console.log(
    JSON.stringify({ phase: "edit-reply-lost", raw, number: edited.number }),
  );
  const resumed = await Promise.race([
    lines.next(),
    new Promise((_, reject) => {
      const timer = setTimeout(
        () => reject(new Error("Edit restart controller timed out")),
        90000,
      );
      timer.unref();
    }),
  ]);
  assert.equal(resumed.done, false);
  assert.equal(resumed.value, "continue-edit");
  await page.reload();
  await chip.click();
  await recovery
    .getByRole("button", { name: "Compare current release", exact: true })
    .click();
  await expect(recovery.getByRole("status")).toContainText(
    "This read cannot confirm the outcome",
  );
  await expect(recovery.getByRole("button", { name: /Retry/ })).toHaveCount(0);
  assert.equal(
    patches.length,
    1,
    "Reload and comparison must never replay PATCH",
  );
  assert.equal(
    await page.evaluate(
      () =>
        Object.entries(sessionStorage).find(([key]) =>
          key.startsWith("crab.releases.submission.v1:"),
        )?.[1],
    ),
    saved,
  );
  const current = await page.request.get(`${api}/${edited.number}`);
  assert.equal(current.status(), 200);
  const actual = await current.json();
  assert.equal(actual.version, 2);
  for (const key of ["title", "body", "prerelease", "draft"])
    assert.equal(actual[key], JSON.parse(raw)[key]);
  console.log(JSON.stringify({ phase: "complete", receipts }));
} finally {
  await browser.close();
  process.stdin.destroy();
}
