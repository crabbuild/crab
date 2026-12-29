// A fresh sign-in must resume the saved question and recover the approved draft.
import { readFileSync, writeSync } from "node:fs";
import { createRequire } from "node:module";

const { chromium, expect } = createRequire(
  new URL("../../../packages/ui/package.json", import.meta.url),
)("@playwright/test");
const [, , origin, id, step, interrupt] = process.argv;
const task = ["start", "publish", "recover", "changed-profile"].includes(step)
  ? JSON.parse(readFileSync(0, "utf8"))
  : null;
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ ignoreHTTPSErrors: true });
  if (step === "retry") await page.setViewportSize({ width: 390, height: 760 });
  const path =
    step === "start"
      ? "/alice/restore/issues/1"
      : id === "repository"
        ? "/alice/restore"
        : "/alice/restore/agents/" + id;
  await page.goto(origin + "/auth/login?return_to=" + encodeURIComponent(path));
  const matches = (url) => url.pathname.endsWith("/" + id + "/publish");
  const pull = page.getByRole("link", {
    name: "Open pull request #1",
    exact: true,
  });
  const commit = page.getByRole("link", { name: /Published commit/ });
  if (step === "start") {
    await page.getByRole("link", { name: "Implement with Agent" }).click();
    const preview = page.getByRole("region", { name: "Selected issue" });
    await expect(preview).toContainText(task.issue.title);
    await expect(preview).toContainText(task.issue.body);
    await page
      .getByLabel("Development request", { exact: true })
      .fill(task.prompt);
    const isEvents = (req) => new URL(req.url()).pathname.endsWith("/events");
    const streaming = page.waitForRequest(
      (req) => isEvents(req) && req.headers().accept === "text/event-stream",
    );
    const response = page.waitForResponse(
      (r) =>
        r.request().method() === "POST" &&
        new URL(r.url()).pathname.endsWith("/agents/sessions"),
    );
    await page.getByRole("button", { name: "Send request" }).click();
    const created = await response;
    expect(created.status()).toBe(202);
    const request = created.request().postDataJSON();
    expect(Buffer.byteLength(request.prompt)).toBe(16 * 1024);
    expect(Buffer.byteLength(JSON.stringify(request.prompt))).toBe(30 * 1024);
    expect(request).toMatchObject({
      mode: "develop",
      issue: 1,
      issue_version: 1,
      prompt: task.prompt,
    });
    expect(created.request().postData()).not.toContain(task.issue.body);
    const accepted = await created.json();
    const live = await streaming;
    expect(new URL(live.url()).pathname).toBe(
      "/api/repos/alice/restore/agents/sessions/" +
        accepted.session_id +
        "/events",
    );
    // Release one tool decision after the original snapshot. A buffered
    // stream cannot deliver the activity until the second request returns.
    const retries = [];
    page.on("request", (req) => {
      if (isEvents(req)) retries.push(req.method());
    });
    const released = performance.now();
    writeSync(task.progress, "S");
    await expect(
      page.getByText("Tool activity · 1 call", { exact: true }),
    ).toBeVisible({ timeout: 20000 });
    expect(retries).toEqual([]);
    const tool_ms = Math.round(performance.now() - released);
    writeSync(task.progress, "T");
    await expect(page.getByText(task.question, { exact: true })).toBeVisible({
      timeout: 45000,
    });
    await expect(page).toHaveURL(
      new RegExp("/agents/" + accepted.session_id + "$"),
    );
    console.log(JSON.stringify({ request, accepted, tool_ms }));
  } else if (id === "repository") {
    const tabs = page.getByRole("navigation", {
      name: "Repository",
      exact: true,
    });
    await expect(tabs).toBeVisible({ timeout: 30000 });
    const agents = tabs.getByRole("link", { name: "Agents", exact: true });
    if (step === "enabled") {
      await agents.click();
      await expect(page.getByLabel("Question", { exact: true })).toBeVisible();
    } else {
      expect(step).toBe("disabled");
      await expect(agents).toHaveCount(0);
    }
  } else if (step === "changed-profile") {
    const notice = page.getByRole("alert");
    await expect(notice).toContainText("expired or access was revoked", {
      timeout: 30000,
    });
    await expect(
      notice.getByRole("link", { name: "All conversations" }),
    ).toBeVisible();
    await expect(page.getByText(task.question, { exact: true })).toHaveCount(0);
    await expect(page.getByText(task.title, { exact: true })).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: /publish|draft|resume/i }),
    ).toHaveCount(0);
  } else if (step === "interrupted") {
    const summary = page.locator("summary").filter({ hasText: "Limits" });
    const message = page.getByRole("alert").filter({
      hasText: "Provider usage could not be confirmed",
    });
    await expect(message).toBeVisible({ timeout: 30000 });
    await expect(message).toContainText("No automatic retry was made");
    await expect(
      page.getByRole("heading", { name: "Changes · revision 1" }),
    ).toBeVisible({ timeout: 30000 });
    await expect(
      page.getByRole("button", {
        name: /Resume from checkpoint|Publish branch/,
      }),
    ).toHaveCount(0);
    await page.setViewportSize({ width: 390, height: 760 });
    await page.reload();
    await expect(message).toBeVisible({ timeout: 30000 });
    await expect(summary).toContainText("$0.000004 recorded of $0.001000");
    await expect(summary).toContainText("Up to $0.000239 unconfirmed");
    await expect(page.getByText(/Tool attempts/)).toContainText("2 of 16 used");
    await expect(summary).toBeInViewport();
    await expect(page.getByLabel("Follow-up", { exact: true })).toHaveCount(0);
  } else if (step === "publish") {
    await expect(page.getByText(task.question, { exact: true })).toBeVisible({
      timeout: 30000,
    });
    const answer = page.getByRole("button", { name: "Send answer" });
    await expect(answer).toBeDisabled();
    await page.getByRole("radio", { name: "Keep", exact: true }).check();
    await answer.click();
    await expect(
      page.getByText("Ready for review.", { exact: true }),
    ).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(page.getByText("You chose Keep")).toHaveCount(1);
    await expect(page.getByText(task.title, { exact: true })).toBeVisible();
    expect(Buffer.byteLength(Object.values(task.before)[0])).toBeGreaterThan(
      4096,
    );
    if (task.issue)
      await expect(page.getByText(/Refs #1/)).toContainText(
        "Validate blank names",
      );
    await expect(page.getByText("Exact contents", { exact: true })).toHaveCount(
      Object.keys(task.after).length,
    );
    for (const [path, after] of Object.entries(task.after)) {
      const before = task.before[path];
      const heading = page.getByRole("heading", {
        name: `${before === undefined ? "Add" : "Edit"} ${path} · 100644`,
        exact: true,
      });
      const file = heading.locator("..");
      await file.getByText("Exact contents", { exact: true }).click();
      expect(await file.locator("details pre").allTextContents()).toEqual([
        before === undefined ? "File absent" : JSON.stringify(before),
        JSON.stringify(after),
      ]);
    }
    const publish = page.getByRole("button", {
      name: "Publish branch and open draft PR",
    });
    await expect(publish).toBeDisabled();
    await page.getByLabel(/I reviewed/).check();
    await page.route(
      matches,
      async (route) => {
        const response = await route.fetch();
        const expected = interrupt ? 503 : 200;
        if (response.status() !== expected) {
          const body = await response.json().catch(() => null);
          const code = body?.error?.code;
          console.error(
            "Publish failed",
            response.status(),
            typeof code === "string" && /^[a-z_]{1,64}$/.test(code)
              ? code
              : "unknown",
          );
        }
        expect(response.status()).toBe(expected);
        // Prevent the client from learning the outcome until the servers
        // have all restarted and a fresh browser has signed in.
        await page.route(
          (url) => url.pathname.endsWith("/changes"),
          (route) => route.abort(),
        );
        console.log(JSON.stringify(route.request().postDataJSON()));
        await route.abort("failed");
      },
      { times: 1 },
    );
    await Promise.all([
      page.waitForEvent("requestfailed", (request) =>
        matches(new URL(request.url())),
      ),
      publish.click(),
    ]);
  } else if (step === "check" || step === "retry") {
    // Fresh browser, no local approval ID. Only the restored journal
    // can identify the original request and its reviewed revision.
    const check = page.getByRole("button", { name: "Check publication" });
    const retry = page.getByRole("button", { name: "Retry draft PR" });
    const writes = [];
    page.on("request", (request) => {
      if (matches(new URL(request.url()))) writes.push(request.postDataJSON());
    });
    if (step === "retry")
      await page.getByRole("button", { name: /Review changes/ }).click();
    await expect(check).toBeVisible({ timeout: 30000 });
    await expect(pull).toHaveCount(0);
    await expect(retry).toHaveCount(0);
    const [response] = await Promise.all([
      page.waitForResponse((r) =>
        new URL(r.url()).pathname.endsWith("/" + id + "/publish/check"),
      ),
      check.click(),
    ]);
    expect(response.status()).toBe(200);
    const approval = response.request().postDataJSON();
    const receipt = await response.json();
    await expect(commit).toBeVisible();
    await expect(commit).toContainText(receipt.commit);
    if (receipt.pull === null) {
      await expect(pull).toHaveCount(0);
      await expect(retry).toBeDisabled();
    } else {
      await expect(pull).toBeVisible();
      await expect(check).toHaveCount(0);
      await expect(retry).toHaveCount(0);
    }
    expect(writes).toEqual([]);
    if (step === "retry") {
      expect(receipt.pull).toBeNull();
      // Looking up the session must preserve the checked receipt without
      // retrying the draft or confirming approval on the author's behalf.
      await page.getByRole("button", { name: "Conversations" }).click();
      const list = page.getByRole("dialog", { name: "Private conversations" });
      const current = list.locator('a[aria-current="page"]');
      await expect(current).toHaveAttribute("href", path);
      await current.click();
      await expect(list).toHaveCount(0);
      await expect(commit).toContainText(receipt.commit);
      await expect(retry).toBeDisabled();
      expect(writes).toEqual([]);
      await page.getByLabel(/I reviewed/).check();
      await retry.click();
      await expect(pull).toBeVisible({ timeout: 30000 });
      expect(writes).toEqual([approval]);
    }
    console.log(JSON.stringify({ approval, receipt }));
  } else {
    expect(step).toBe("recover");
    await expect(pull).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(pull).toHaveAttribute("href", "/alice/restore/pull/1");
    await expect(commit).toBeVisible();
    if (task.check_reads) {
      const history = page.getByRole("region", {
        name: "Conversation history",
      });
      for (const [path, before] of Object.entries(task.before)) {
        const summary = history.getByText(`${path} · Revision 0 · Full file`, {
          exact: true,
        });
        await summary.press("Enter");
        const panel = summary.locator("..");
        expect(await panel.locator("pre code").textContent()).toBe(before);
        await panel.getByText("Show escaped text").press("Enter");
        expect(await panel.locator("details pre").textContent()).toBe(
          JSON.stringify(before),
        );
      }
    }
    await expect(page.getByText(/Tool attempts/)).toContainText(
      `${task.attempts} of 16 used`,
    );
  }
} finally {
  await browser.close();
}
