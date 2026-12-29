// Only the disposable Rust HTTP fixture supplies this origin and identity provider.
import { chromium, expect } from "@playwright/test";
import { inflateSync } from "node:zlib";

const baseURL = process.argv[2];
if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(baseURL))
  throw new Error("Expected a loopback fixture");
const browser = await chromium.launch();
try {
  const context = await browser.newContext({ baseURL });
  const page = await context.newPage();
  page.setDefaultTimeout(30000);
  let idle;
  const deleteConversation = async () => {
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    await page.getByRole("button", { name: "Delete conversation" }).click();
    await page.waitForURL("/team/private/agents");
  };
  // endpoint() can include an empty query. Match the pathname and
  // prove Chromium lost the reply after the real write succeeded.
  const loseReply = async (operation, submit) => {
    const matches = (url) => url.pathname.endsWith("/" + operation);
    await page.route(
      matches,
      async (route) => {
        const response = await route.fetch();
        expect(response.ok()).toBeTruthy();
        if (operation === "resume") expect(response.status()).toBe(202);
        await route.abort("failed");
      },
      { times: 1 },
    );
    await Promise.all([
      page.waitForEvent(
        "requestfailed",
        (request) =>
          request.method() === "POST" && matches(new URL(request.url())),
      ),
      submit.click(),
    ]);
  };
  const send = () =>
    page.getByRole("button", { name: "Send question" }).click();
  await page.goto("/auth/login?return_to=%2Fteam%2Fprivate");
  const investigate = process.argv[3] === "failure";
  const recover = process.argv[3] === "recover";
  const packed = process.argv[3] === "packed";
  const large = packed || process.argv[3] === "large";
  const guidance = process.argv[3] === "issue";
  const fromIssue = guidance || large;
  const comparison = process.argv[3] === "comparison";
  const restart = ["moved", "occupied"].includes(process.argv[3]);
  if (comparison) {
    await page.goto("/team/private/pull/1");
    await page.getByRole("link", { name: /Files changed/ }).click();
    await page.getByRole("link", { name: "Ask about changes" }).click();
  } else if (fromIssue) {
    await page.goto("/team/private/issues/1");
    await page.getByRole("link", { name: "Implement with Agent" }).click();
    await expect(
      page.getByRole("link", { name: "Issue #1 · version 1" }),
    ).toBeVisible();
    const preview = page.getByRole("region", { name: "Selected issue" });
    await expect(preview).toContainText("Validation message missing");
    await expect(preview).toContainText(
      "Repair the asset and cover the regression.",
    );
    if (guidance) {
      await page.getByRole("button", { name: "Attach file" }).click();
      await page.getByRole("button", { name: "Preview file" }).click();
      await page.getByLabel("From line").fill("2");
      await page.getByLabel("Through line").fill("2");
      const source = page.getByRole("region", { name: "Selected source" });
      await expect(source.locator("code")).toHaveText(
        "Cover the change in test.md.",
      );
      await expect(preview).toContainText("Validation message missing");
    }
  } else if (investigate) {
    await page.goto("/team/private/pull/1");
    await page.getByRole("link", { name: /Tested merge/ }).click();
    await page.getByRole("button", { name: "Jump to failure" }).click();
    await expect(
      page.getByText("missing validation", { exact: true }),
    ).toBeVisible();
    await expect(page.getByText("[redacted]", { exact: true })).toBeVisible();
    await expect(
      page.getByText("withheld output", { exact: true }),
    ).toHaveCount(0);
    await page.getByRole("link", { name: "Investigate failure" }).click();
    await expect(page.getByText(/PR #1 tested merge/)).toBeVisible();
    const preview = page.getByRole("region", { name: "Selected source" });
    await expect(preview.locator("code")).toContainText("[redacted]");
    await expect(preview).not.toContainText("withheld output");
    await page.getByLabel("Share selected log lines only").check();
    await expect(preview.locator("code")).toHaveText("missing validation");
    await expect(preview).not.toContainText("[redacted]");
  } else if (process.argv[3] === "file") {
    await page.goto("/team/private/blob/main/asset");
    await expect(
      page.getByRole("link", { name: "Ask about file" }),
    ).toBeVisible();
    await page.locator('.file-source-code [data-column-number="3"]').click();
    await page.getByRole("link", { name: "Ask about line 3" }).click();
    const limits = page.locator("summary").filter({ hasText: "Limits" });
    await limits.click();
    await expect(page.getByText(/90 minutes from creation/)).toBeVisible();
    await expect(page.getByText(/up to 10 minutes for a worker/)).toBeVisible();
    await limits.click();
    await expect(page.getByLabel("From line")).toHaveValue("3");
    await expect(page.getByLabel("Through line")).toHaveValue("3");
    const question = page.getByLabel("Question", { exact: true });
    await question.fill("\\".repeat(15360));
    await expect(question).toHaveAccessibleDescription(/30 KiB/);
    await expect(
      page.getByRole("button", { name: "Send question" }),
    ).toBeDisabled();
    await question.fill("Find the needle");
    await page.getByLabel("Through line").fill("103");
    await expect(
      page.getByRole("button", { name: "Send question" }),
    ).toBeDisabled();
    await page.getByLabel("Through line").fill("3");
    const preview = page.getByRole("region", { name: "Selected source" });
    await expect(preview.locator("code")).toHaveText("last");
  } else {
    await page.getByRole("link", { name: "Agents", exact: true }).click();
  }
  if (comparison) {
    const preview = page.getByRole("region", { name: "Selected source" });
    await expect(preview).toContainText("only part of the source");
    const files = Array.from(
      { length: 64 },
      (_, i) => "Added  " + String(i).padStart(3, "0") + ".rs",
    );
    await expect(preview.locator("code")).toHaveText(files.join("\n"));
    await page
      .getByLabel("Question", { exact: true })
      .fill("Review the partial list");
    await send();
    await expect(
      page.getByText("I received a partial comparison.", { exact: true }),
    ).toBeVisible({ timeout: 30000 });
  } else if (process.argv[3] === "undo") {
    await page.getByRole("link", { name: /Repair and reconsider/ }).click();
    const approval = page.getByLabel(/I reviewed/);
    await approval.check();
    const followUp = page.getByLabel("Follow-up", { exact: true });
    await followUp.fill("Undo both edits");
    await page.getByRole("button", { name: "Send request" }).click();
    const empty = page.getByText(
      "All edits were undone. There are no changes to publish.",
    );
    await expect(empty).toBeVisible();
    await expect(approval).toHaveCount(0);
    await page.reload();
    await expect(empty).toBeVisible();
    await expect(
      page.getByRole("region", { name: "Review changes" }),
    ).toHaveCount(0);
    await expect(followUp).toBeEditable();
    await expect(page.getByText(/already match the workspace/)).toBeVisible();
    await expect(page.getByText(/Proposal skipped/)).toBeVisible();
    await expect(
      page.getByText("No changes left", { exact: true }),
    ).toBeVisible();
    const current = page
      .locator("summary")
      .filter({ hasText: "asset · Revision 1 · Full file" });
    await current.press("Enter");
    expect(await current.locator("..").locator("pre code").textContent()).toBe(
      "repaired\n",
    );
  } else if (restart) {
    const writes = [];
    page.on("request", (request) => {
      if (request.method() === "POST" && request.url().includes("/agents/"))
        writes.push(request);
    });
    const session = page.waitForResponse((r) =>
      /\/agents\/sessions\/[a-f0-9-]+$/.test(new URL(r.url()).pathname),
    );
    const reply = page.waitForResponse((r) =>
      new URL(r.url()).pathname.endsWith("/changes"),
    );
    await page.getByRole("link", { name: /Find the needle/ }).click();
    const review = await (await reply).json();
    const previous = page.url();
    const { source } = await (await session).json();
    if (process.argv[3] === "moved")
      expect(source.commit).not.toBe(review.current_head);
    const saved = page.getByRole("region", { name: "Attached file" });
    await saved.getByText("Saved attachment · Full file").press("Enter");
    await expect(saved.locator("code")).toHaveText("Original guidance.");
    await expect(
      saved.getByRole("link", { name: "guide.md:1–1" }),
    ).toHaveAttribute(
      "href",
      "/team/private/blob/" + source.commit + "/guide.md#L1-L1",
    );
    const panel = page.getByRole("region", { name: "Review changes" });
    await expect(panel.getByRole("alert")).toContainText(
      process.argv[3] === "occupied"
        ? "proposed branch already exists"
        : "base changed",
    );
    await expect(panel.getByLabel(/I reviewed/)).toHaveCount(0);
    await panel
      .getByRole("link", { name: "Start a new Develop conversation" })
      .click();
    const prompt = page.getByLabel("Development request", { exact: true });
    await expect(prompt).toHaveValue("");
    await expect(saved).toHaveCount(0);
    await expect(
      page.getByRole("link", { name: "Commit " + review.current_head }),
    ).toBeVisible();
    expect(writes).toHaveLength(0);
    await prompt.fill("Review the new tip");
    await page.getByRole("button", { name: "Send request" }).click();
    await expect(
      page.getByText("Ready for review.", { exact: true }),
    ).toBeVisible();
    const approval = page.getByLabel(/I reviewed/);
    await expect(approval).toBeVisible();
    await expect(approval).not.toBeChecked();
    expect(page.url()).not.toBe(previous);
    expect(writes).toHaveLength(1);
    const create = writes[0];
    expect(new URL(create.url()).pathname).toBe(
      "/api/repos/team/private/agents/sessions",
    );
    expect(create.postDataJSON()).toEqual({
      request_id: expect.any(String),
      mode: "develop",
      profile: "team",
      branch: "refs/heads/release/next",
      expected_head: review.current_head,
      prompt: "Review the new tip",
      issue: null,
      issue_version: null,
    });
  } else if (process.argv[3] === "pinned-preview") {
    await page.getByRole("link", { name: /Update the stylesheet/ }).click();
    await page.getByRole("button", { name: "Preview app" }).click();
    const path = page.getByLabel(/HTML path in the pinned checkout/);
    const run = page.getByRole("button", { name: "Run in offline browser" });
    await path.fill("later.html");
    await run.click();
    await expect(page.getByRole("alert")).toContainText("Check the HTML path");
    await page.getByRole("button", { name: "Close live preview" }).click();
    await path.fill("page.htm");
    const opened = page.waitForResponse(
      (r) => r.request().method() === "POST" && r.url().includes("/previews/"),
    );
    await run.click();
    expect((await opened).status()).toBe(202);
    // This host has no signed runner. Admission must never fall back to
    // opening the pinned page in the reviewer's own browser.
    await expect(page.getByTitle("Isolated application preview")).toHaveCount(
      0,
    );
    await page.getByRole("button", { name: "Back to changes" }).click();
  } else if (process.argv[3] === "preview") {
    await page.getByRole("link", { name: /Show one failed check/ }).click();
    const review = page.getByRole("region", { name: "Review changes" });
    await expect(
      review.getByText("Offline commands at revision 1 · Exit 0"),
    ).toBeVisible();
    await review
      .getByRole("button", { name: "View last outdated result" })
      .click();
    const earlier = page
      .getByRole("region", { name: "Conversation history" })
      .getByRole("region", { name: "Command result" })
      .first();
    await expect(earlier).toBeFocused();
    await expect(earlier).toContainText("Failed · Exit 7");
    await expect(earlier).toContainText("Outdated result");
    await page.getByRole("button", { name: "Preview app" }).click();
    const remote = page.getByRole("button", {
      name: "Interact with remote application",
    });
    const pixel = () =>
      page.getByAltText("Remote browser view").evaluate(async (image) => {
        await image.decode();
        const ctx = document.createElement("canvas").getContext("2d");
        ctx.drawImage(image, 0, 0);
        // Sample the background below the label so font rasterization cannot affect the result.
        const [, green, blue] = ctx.getImageData(200, 100, 1, 1).data;
        return [
          image.naturalWidth,
          image.naturalHeight,
          green > 240,
          blue > 240,
        ];
      });
    const control = () =>
      page.waitForResponse(
        (r) =>
          r.request().method() === "POST" && r.url().includes("/previews/"),
      );
    const opened = control();
    await page.getByRole("button", { name: "Run in offline browser" }).click();
    const view = await opened;
    expect(view.status()).toBe(202);
    await expect(remote).toBeVisible({ timeout: 50000 });
    expect(await pixel()).toEqual([768, 480, false, true]);
    const unchanged = await context.request.get(view.url(), {
      params: { after: 0 },
    });
    expect(unchanged.status()).toBe(200);
    expect(unchanged.headers()["cache-control"]).toContain("no-store");
    expect(await unchanged.json()).toMatchObject({ step: 0, jpeg: null });
    const anonymous = await browser.newContext();
    try {
      const denied = await anonymous.request.get(view.url(), {
        maxRedirects: 0,
      });
      expect([401, 403, 404]).toContain(denied.status());
    } finally {
      await anonymous.close();
    }
    await remote.click();
    await expect(page.getByText(/1\/12 clicks/)).toBeVisible();
    expect(await pixel()).toEqual([768, 480, true, false]);
    const closed = control();
    await page.getByRole("button", { name: "Close live preview" }).click();
    expect((await closed).status()).toBe(202);
    const response = await context.request.get(view.url());
    expect(response.status()).toBe(404);
    await page.getByRole("button", { name: "Back to changes" }).click();
    await page.getByLabel(/I reviewed/).check();
    await loseReply(
      "publish",
      page.getByRole("button", { name: "Publish branch and open draft PR" }),
    );
    const pull = page.getByRole("link", { name: /Open pull request #1/ });
    await expect(pull).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(pull).toBeVisible();
  } else if (process.argv[3] === "stop") {
    await page.getByLabel("Question", { exact: true }).fill("Private question");
    const connected = page.waitForResponse(
      (r) =>
        r.headers()["content-type"]?.includes("text/event-stream") && r.ok(),
    );
    await send();
    await connected;
    await expect(
      page.getByText("Private question", { exact: true }).last(),
    ).toBeVisible();
    await page.setViewportSize({ width: 375, height: 740 });
    await page.getByRole("button", { name: "Conversations" }).click();
    const list = page.getByRole("dialog", { name: "Private conversations" });
    await expect(
      list.getByRole("link", { name: /Private question/ }),
    ).toBeVisible();
    const other = await context.newPage();
    await other.goto(page.url());
    await other.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(
      other.getByText("No private conversations yet."),
    ).toBeVisible();
    await expect(
      page
        .getByRole("alert")
        .filter({ hasText: /expired or access was revoked/ }),
    ).toBeVisible({ timeout: 15000 });
    await expect(
      page.getByText("Private question", { exact: true }),
    ).toHaveCount(0);
    await expect(list).toHaveCount(0);
    await expect(page.getByLabel("Follow-up", { exact: true })).toHaveCount(0);
  } else if (process.argv[3] === "qualification") {
    await page
      .getByLabel("Question", { exact: true })
      .fill(
        "Use read_file once to read lines 2 through 2 of asset. Quote that line verbatim and cite the file and line. Do not use other tools.",
      );
    await send();
    const answers = page.getByRole("article", { name: "Crab Agent answer" });
    await expect(answers.first()).toContainText(/needle/i, { timeout: 110000 });
    const source = page.getByRole("link", { name: "asset:2–2" });
    await expect(source).toHaveAttribute(
      "href",
      /\/blob\/[a-f0-9]{40}\/asset#L2-L2$/,
    );
    await page.reload();
    await page
      .getByLabel("Follow-up", { exact: true })
      .fill(
        "Using the saved line, give just the word after 'and'. Use no tools.",
      );
    await send();
    await expect(answers.nth(1)).toContainText(/thread/i, { timeout: 60000 });
    await expect(page.getByLabel("Follow-up", { exact: true })).toBeVisible();
    const id = new URL(page.url()).pathname.split("/").at(-1);
    const path = "/api/repos/team/private/agents/sessions/" + id;
    const [snapshot, history] = await Promise.all([
      page.waitForResponse((r) => new URL(r.url()).pathname === path),
      page.waitForResponse(
        (r) => new URL(r.url()).pathname === path + "/events",
      ),
      page.reload(),
    ]);
    await expect(answers).toHaveCount(2);
    expect(snapshot.ok()).toBeTruthy();
    const { status, usage, revision } = await snapshot.json();
    expect(status).toBe("completed");
    expect(history.ok()).toBeTruthy();
    const { events, next } = await history.json();
    expect(next).toBe(revision);
    const decisions = events.filter((event) => event.usage);
    expect(decisions.map((e) => e.type)).toEqual([
      "tool_call",
      "assistant",
      "assistant",
    ]);
    expect(decisions[0].tool).toBe("read_file");
    for (const field of ["input", "output", "microusd"]) {
      expect(usage[field]).toBeGreaterThan(0);
      expect(usage[field]).toBe(
        decisions.reduce((sum, event) => sum + event.usage[field], 0),
      );
    }
    expect(usage.input).toBeLessThanOrEqual(16000);
    expect(usage.output).toBeLessThanOrEqual(1024);
    expect(usage.microusd).toBeLessThanOrEqual(10000);
    console.log("Synthetic Ask usage", usage);
  } else if (process.argv[3] === "profiles") {
    const question = page.getByLabel("Question", { exact: true });
    await question.fill("Find the needle");
    await send();
    const answer = page.getByText("The needle is at asset line 2.");
    await expect(answer).toBeVisible();
    const session = page.url();
    const reader = await context.newPage();
    await reader.goto(session);
    const prior = reader.getByText("The needle is at asset line 2.");
    await expect(prior).toBeVisible();
    await page.goto("/team/private/agents");
    const manage = page.getByRole("button", { name: "Agent profiles" });
    const team = page.getByRole("checkbox", { name: "team", exact: true });
    const save = page.getByRole("button", { name: "Save profiles" });
    await manage.click();
    await expect(team).toBeChecked();
    await team.uncheck();
    page.once("dialog", (dialog) => dialog.accept());
    await loseReply("profiles", save);
    await page.getByRole("button", { name: "Check saved profiles" }).click();
    const disabled = page.getByText(/disabled by the repository/);
    await expect(disabled).toBeVisible();
    await expect(reader.getByRole("alert")).toBeVisible();
    await expect(prior).toHaveCount(0);
    await reader.close();
    await page.reload();
    await expect(disabled).toBeVisible();
    await expect(question).toHaveCount(0);
    await manage.click();
    await expect(team).not.toBeChecked();
    await team.check();
    await save.click();
    await expect(question).toBeVisible();
    await expect(page.getByText("No private conversations yet.")).toBeVisible();
    await page.goto(session);
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(answer).toHaveCount(0);
  } else if (process.argv[3] === "listing") {
    await page.getByLabel("Mode", { exact: true }).click();
    await page.getByRole("option", { name: "Develop" }).click();
    await page
      .getByLabel("Development request", { exact: true })
      .fill("Inspect the workspace");
    await page.getByRole("button", { name: "Send request" }).click();
    const submit = page.getByRole("button", { name: "Send answer" });
    await expect(submit).toBeDisabled({ timeout: 30000 });
    await page.reload();
    const empty = page.getByText(
      "Repository root · Revision 0 · 0 paths · More available",
    );
    await empty.click();
    await expect(
      page.getByText("No eligible paths on this page."),
    ).toBeVisible();
    await page.getByRole("radio", { name: "All files" }).check();
    await submit.click();
    const answer = page.getByText("Found all 67 paths.", { exact: true });
    await expect(answer).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(answer).toBeVisible();
    await expect(page.getByText(/file list no longer matches/)).toBeVisible();
    await expect(page.locator("body")).not.toContainText(".env.");
    const edits = page.getByText("Saved workspace revision 1", { exact: true });
    await expect(edits.locator("..").getByRole("listitem")).toHaveText([
      "added",
      "between",
      "file-001",
      "last",
    ]);
    const listing = page.getByText("Repository root · Revision 1 · 3 paths", {
      exact: true,
    });
    await listing.click();
    await expect(listing.locator("..").getByRole("listitem")).toHaveText([
      "file-063",
      "file-064",
      "last",
    ]);
    await expect(page.getByText(/Tool attempts/)).toContainText("9 of 10 used");
  } else if (process.argv[3] === "settlement") {
    await page.getByLabel("Question", { exact: true }).fill("Find the needle");
    await send();
    const alert = page
      .getByRole("alert")
      .filter({ hasText: "could not confirm the budget update" });
    await expect(alert).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(alert).toBeVisible();
    const limits = page.locator("summary").filter({ hasText: "Limits" });
    await expect(limits).toContainText("$0.000002 recorded");
    await expect(limits).not.toContainText("Up to");
    await expect(
      page.getByText(/retry the budget update and reuse/),
    ).toBeVisible();
    const resume = page.getByRole("button", { name: "Resume from checkpoint" });
    await loseReply("resume", resume);
    await page.getByRole("button", { name: "Check submission" }).click();
    await expect(page.getByText("The needle is at asset line 2.")).toBeVisible({
      timeout: 30000,
    });
    await page.reload();
    await expect(page.getByText("Resumed from checkpoint")).toHaveCount(1);
    await expect(page.getByRole("link", { name: "asset:2–2" })).toHaveCount(1);
    await expect(limits).toContainText("$0.000004 recorded");
    await expect(alert).toHaveCount(0);
    await expect(resume).toHaveCount(0);
  } else if (process.argv[3] === "question") {
    await page.getByLabel("Question", { exact: true }).fill("Choose a view");
    await send();
    const submit = page.getByRole("button", { name: "Send answer" });
    await expect(submit).toBeDisabled({ timeout: 30000 });
    await page.reload();
    await expect(page.getByText("Which view should I use?")).toBeVisible();
    const usage = page.getByText(/Tool attempts/);
    await expect(usage).toContainText("1 of 1 used · 0 left");
    await expect(submit).toBeDisabled();
    await page.getByRole("radio", { name: "Details" }).check();
    await loseReply("resume", submit);
    await page.getByRole("button", { name: "Check submission" }).click();
    const result = page.getByText("Showing the detailed view.", {
      exact: true,
    });
    await expect(result).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(result).toBeVisible();
    await expect(page.getByText("You chose Details")).toHaveCount(1);
    await expect(usage).toContainText("1 of 1 used · 0 left");
    await expect(submit).toHaveCount(0);
  } else if (
    process.argv[3] === "develop" ||
    investigate ||
    recover ||
    fromIssue
  ) {
    let ask;
    if (investigate) {
      await page.getByLabel("Mode", { exact: true }).click();
      await page.getByRole("option", { name: "Develop" }).click();
    } else if (!fromIssue) {
      await page
        .getByLabel("Question", { exact: true })
        .fill("Explain the repair");
      await send();
      const start = page.getByRole("link", {
        name: "Develop from this answer",
      });
      await expect(start).toBeVisible({ timeout: 30000 });
      ask = page.url();
      await start.click();
      await expect(
        page.getByRole("region", { name: "Selected Ask answer" }),
      ).toContainText("Repair the asset and add a regression test.");
      await expect(page.getByLabel("Branch", { exact: true })).toBeDisabled();
    }
    const prompt = fromIssue
      ? packed
        ? "Repair the long source"
        : guidance
          ? "Repair using guidance"
          : "Repair the selected issue"
      : investigate
        ? "Investigate failure"
        : "Implement this repair";
    await page.getByLabel("Development request", { exact: true }).fill(prompt);
    const create = page.getByRole("button", { name: "Send request" });
    if (ask) {
      await expect(create).toBeDisabled();
      await page.getByLabel(/Copy this answer/).check();
      await loseReply("sessions", create);
      await page.getByRole("button", { name: "Check submission" }).click();
    } else if (fromIssue) {
      const [request] = await Promise.all([
        page.waitForRequest(
          (r) =>
            r.method() === "POST" &&
            new URL(r.url()).pathname.endsWith("/agents/sessions"),
        ),
        create.click(),
      ]);
      expect(request.postDataJSON()).toMatchObject({
        mode: "develop",
        issue: 1,
        issue_version: 1,
        prompt,
      });
      expect(request.postData()).not.toContain("Repair the asset");
      if (guidance) {
        expect(request.postDataJSON().selection).toEqual({
          kind: "file",
          path: "AGENTS.md",
          start: 2,
          end: 2,
        });
        expect(request.postData()).not.toContain("Cover the change");
      }
    } else {
      await create.click();
    }
    await expect(
      page.getByText("Ready for review.", { exact: true }),
    ).toBeVisible({ timeout: 30000 });
    const reviewPages = [];
    const eventPages = [];
    const history = page.getByRole("region", { name: "Conversation history" });
    const excerpt = (revision) =>
      history
        .locator("summary")
        .filter({ hasText: `asset · Revision ${revision} · Excerpt` });
    if (packed) {
      await expect(excerpt(0)).toContainText("More available");
      await expect(excerpt(1)).toBeVisible();
      await expect(
        history.getByText("3 files differ from the base"),
      ).toBeVisible();
      await expect(history.getByText("discarded.md")).toHaveCount(0);
    }
    const captureReview = (response) => {
      if (new URL(response.url()).pathname.endsWith("/changes"))
        reviewPages.push(response);
      if (
        packed &&
        new URL(response.url()).pathname.endsWith("/events") &&
        response.headers()["content-type"]?.startsWith("application/json")
      )
        eventPages.push(response);
    };
    if (fromIssue) {
      await expect(page.getByLabel(/I reviewed/)).toBeVisible();
      page.on("response", captureReview);
    }
    await page.reload();
    if (guidance) {
      const saved = page.getByRole("region", { name: "Attached file" });
      await expect(
        saved.getByRole("link", { name: "AGENTS.md:2–2" }),
      ).toHaveAttribute("href", /\/blob\/[a-f0-9]{40}\/AGENTS.md#L2-L2$/);
      await saved.getByText("Saved attachment · Excerpt").press("Enter");
      await expect(saved.locator("code")).toHaveText(
        "Cover the change in test.md.",
      );
      await expect(saved).not.toContainText("Outside the selection");
    }
    if (ask) {
      const develop = page.url();
      expect(develop).not.toBe(ask);
      await page.goto(ask);
      await expect(
        page.getByRole("link", { name: "Develop from this answer" }),
      ).toBeVisible();
      await deleteConversation();
      await page.goto(develop);
      await page.getByText("Answer copied from Ask").click();
      await expect(
        page.getByText("Repair the asset and add a regression test."),
      ).toBeVisible();
      await expect(
        page.getByRole("link", { name: "Develop from this answer" }),
      ).toHaveCount(0);
    }
    await expect(page.getByText("Repair asset", { exact: true })).toBeVisible({
      timeout: 30000,
    });
    const reviewed = [];
    if (fromIssue) {
      if (packed) await expect(excerpt(1)).toBeVisible();
      page.off("response", captureReview);
      expect(reviewPages).toHaveLength(large ? 3 : 2);
      const url = new URL(reviewPages[0].url());
      const revision = url.searchParams.get("revision");
      expect(revision).toBeTruthy();
      const unpinned = await context.request.get(url.pathname);
      expect(unpinned.status()).toBe(409);
      let digest;
      let original;
      for (const response of reviewPages) {
        const query = new URL(response.url()).searchParams;
        expect(query.get("revision")).toBe(revision);
        expect(Number(query.get("offset"))).toBe(reviewed.length);
        expect((await response.body()).length).toBeLessThanOrEqual(32768);
        const part = await response.json();
        expect(part.file_count).toBe(3);
        expect(part.workspace_revision).toBe(1);
        digest ??= part.digest;
        expect(part.digest).toBe(digest);
        if (part.partial_file) {
          expect(large).toBe(true);
          expect(part.files).toEqual([]);
          const file = part.partial_file;
          expect(file.path).toBe("asset");
          if (query.get("after") === "true") {
            expect(file.before).toBeNull();
            expect(file.expected_blob).toBe(original.expected_blob);
            reviewed.push({ ...original, after: file.after });
          } else {
            expect(file.after).toBeNull();
            original = file;
          }
        } else {
          expect(query.has("after")).toBe(false);
          reviewed.push(...part.files);
        }
      }
      expect(reviewed.map((file) => file.path)).toEqual([
        "asset",
        "notes.md",
        "test.md",
      ]);
      expect(Buffer.byteLength(JSON.stringify(reviewed))).toBeGreaterThan(
        32768,
      );
      await expect(
        page.getByText(
          "Edit skipped. The selected text appears more than once.",
        ),
      ).toBeVisible();
      await expect(
        page.getByText(/Batch skipped.*separate passages/),
      ).toBeVisible();
      await expect(
        page.getByRole("heading", { name: /discarded\.md/ }),
      ).toHaveCount(0);
      const line = '> "✓"\r\n';
      const tail = packed
        ? Array.from({ length: 1550 }, (_, i) => {
            const value = (Math.imul(i, 2654435761) >>> 0)
              .toString(16)
              .padStart(8, "0");
            return `const row${i} = "${value}"; // ✓\r\n\n\n`;
          }).join("")
        : line.repeat(large ? 1500 : 640);
      if (packed) {
        for (const side of ["before", "after"]) {
          const { bytes, zlib } = reviewed[0][side];
          expect(bytes).toBeGreaterThan(52 * 1024);
          const data = inflateSync(Buffer.from(zlib, "base64"), {
            maxOutputLength: 65536,
          });
          expect(data.length).toBe(bytes);
          reviewed[0][side] = data.toString("utf8");
        }
      }
      expect(reviewed[0].before).toBe(
        "first\nneedle and thread\nlast\n" + tail,
      );
      if (packed) {
        const events = [];
        for (const response of eventPages) {
          const bytes = await response.body();
          expect(bytes.length).toBeLessThanOrEqual(32768);
          const body = bytes.toString();
          expect(body).not.toMatch(/workspace_snapshot|zlib|row1500 =/);
          events.push(...JSON.parse(body).events);
        }
        const reads = events.filter(
          (e) => e.type === "workspace_read" && e.path === "asset",
        );
        expect(reads).toHaveLength(2);
        const [first, last] = reads;
        expect(first.offset).toBe(0);
        expect(first.next).toBe(Buffer.byteLength(first.text));
        expect(first.next).toBeLessThanOrEqual(4096);
        expect(first.text).toBe(
          Buffer.from(reviewed[0].before).subarray(0, first.next).toString(),
        );
        expect(last.next).toBeNull();
        expect(last.text).toBe(
          tail.slice(tail.lastIndexOf("const row1549 = ")),
        );
        expect(last.offset).toBe(
          Buffer.byteLength(reviewed[0].after) - Buffer.byteLength(last.text),
        );
        expect(last.version).not.toBe(first.version);
        for (const read of reads) {
          const label = excerpt(read.revision);
          await label.press("Enter");
          const panel = label.locator("..");
          expect(await panel.locator("pre code").textContent()).toBe(read.text);
          await expect(panel).toContainText(read.version);
          await label.press("Enter");
        }
        const saved = events.filter((e) => e.type === "workspace");
        expect(saved).toMatchObject([
          {
            revision: 1,
            edited: ["asset", "notes.md", "test.md"],
            imported: [],
            file_count: 3,
          },
        ]);
      }
      if (large)
        expect(Buffer.byteLength(JSON.stringify(reviewed[0]))).toBeGreaterThan(
          32768,
        );
      for (const [path, expected] of [
        ["asset", "first\nrepaired\nlast\n" + tail],
        ["notes.md", "fixed\n" + line.repeat(large ? 160 : 640)],
      ]) {
        const file = page
          .getByRole("heading", { name: "Edit " + path })
          .locator("..");
        if (packed && path === "asset") {
          await expect(file.getByText(/Showing full text/)).toBeVisible();
          expect(await file.locator("pre code").allTextContents()).toEqual([
            reviewed[0].before,
            expected,
          ]);
        }
        await file.getByText("Exact contents").click();
        await expect(file.locator("details pre").first()).toHaveText(
          JSON.stringify(reviewed.find((item) => item.path === path).before),
        );
        await expect(file.locator("details pre").last()).toHaveText(
          JSON.stringify(expected),
        );
      }
      await page.getByText("Issue text the model can read").click();
      await expect(
        page.getByRole("region", { name: "Selected issue" }),
      ).toContainText("Repair the asset and cover the regression.");
      await expect(page.getByText(/Refs #1/)).toContainText("Proposed fix");
    }
    const submit = page.getByRole("button", {
      name: "Publish branch and open draft PR",
    });
    await expect(submit).toBeDisabled();
    await page.getByLabel(/I reviewed/).check();
    if (recover) {
      // Drop the request before admission. Neither checking nor reloading
      // may silently start a write.
      const isPublish = (url) => url.pathname.endsWith("/publish");
      const attempts = [];
      page.on("request", (request) => {
        if (isPublish(new URL(request.url())))
          attempts.push(request.postDataJSON());
      });
      await page.route(isPublish, (route) => route.abort("failed"), {
        times: 1,
      });
      await submit.click();
      await expect(page.getByText(/Reply lost/)).toBeVisible();
      await page.reload();
      await page.getByRole("button", { name: "Check publication" }).click();
      const retry = page.getByRole("button", {
        name: "Retry approved publication",
      });
      await expect(retry).toBeDisabled();
      expect(attempts).toHaveLength(1);
      await expect(page.getByText(/Published commit/)).toHaveCount(0);
      await page.getByLabel(/I reviewed/).check();
      const [interrupted] = await Promise.all([
        page.waitForResponse((r) => isPublish(new URL(r.url()))),
        retry.click(),
      ]);
      expect(interrupted.status()).toBe(503);
      await page.reload();
      await expect(page.getByText(/Published commit/)).toHaveCount(0);
      await page.getByRole("button", { name: "Check publication" }).click();
      await expect(
        page.getByRole("link", { name: /Published commit/ }),
      ).toBeVisible();
      await expect(
        page.getByRole("link", { name: /Open pull request #/ }),
      ).toHaveCount(0);
      expect(attempts).toEqual([attempts[0], attempts[0]]);
      const draft = page.getByRole("button", { name: "Retry draft PR" });
      await expect(draft).toBeDisabled();
      await page.getByLabel(/I reviewed/).check();
      await loseReply("publish", draft);
      expect(attempts).toEqual([attempts[0], attempts[0], attempts[0]]);
    } else {
      await loseReply("publish", submit);
    }
    const pull = page.getByRole("link", { name: /Open pull request #/ });
    await expect(pull).toBeVisible({ timeout: 30000 });
    const href = await pull.getAttribute("href");
    await page.reload();
    await expect(pull).toHaveAttribute("href", href);
    await expect(
      page.getByRole("link", { name: /Published commit/ }),
    ).toBeVisible();
    if (fromIssue) {
      const response = await context.request.get(
        "/api/repos/team/private/pulls/" + href.split("/").at(-1),
      );
      expect(response.ok()).toBeTruthy();
      const detail = await response.json();
      expect(detail.pull ?? detail).toMatchObject({
        draft: true,
        title: "Repair asset",
        body: "Refs #1\n\nProposed fix",
      });
      for (const file of reviewed) {
        const params = {
          rev: (detail.pull ?? detail).head_oid,
          path_hex: Buffer.from(file.path).toString("hex"),
        };
        const blob = await context.request.get("/api/repos/team/private/blob", {
          params,
        });
        expect(blob.ok()).toBeTruthy();
        expect(await blob.text()).toBe(file.after);
      }
    } else if (investigate) {
      await expect(pull).toHaveText("Open pull request #2");
    } else {
      const publishedSession = page.url();
      await pull.click();
      await page.getByRole("link", { name: /Files changed/ }).click();
      await page.getByRole("link", { name: "Ask about changes" }).click();
      await expect(
        page.getByText(/Share up to 64 changed paths/),
      ).toBeVisible();
      const preview = page.getByRole("region", { name: "Selected source" });
      await expect(preview.locator("code")).toHaveText(
        "Modified  asset\nAdded  test.md",
      );
      await page
        .getByLabel("Question", { exact: true })
        .fill("Compare changes");
      await send();
      await expect(
        page.getByText("Two files changed.", { exact: true }),
      ).toBeVisible({ timeout: 30000 });
      await deleteConversation();
      await page.goto(publishedSession);
      await expect(pull).toHaveAttribute("href", href);
    }
  } else {
    await page.getByLabel("Question", { exact: true }).fill("Find the needle");
    if (process.argv[3] === "file") {
      await loseReply(
        "sessions",
        page.getByRole("button", { name: "Send question" }),
      );
      await page.getByRole("button", { name: "Check submission" }).click();
    } else {
      await send();
    }
    await page.waitForURL(/\/agents\/[a-f0-9-]+$/);
    await expect(page.getByText("The needle is at asset line 2.")).toBeVisible({
      timeout: 30000,
    });
    await expect(page.getByRole("link", { name: "asset:2–2" })).toHaveAttribute(
      "href",
      /\/blob\/[a-f0-9]{40}\/asset#L2-L2$/,
    );
    if (process.argv[3] === "file") {
      const session = page.url();
      await expect(page.getByRole("link", { name: "asset:3–3" })).toBeVisible();
      await page.getByRole("link", { name: "asset:2–2" }).click();
      await page.waitForURL(/#L2-L2$/);
      await expect(
        page.locator('[data-line="2"][data-code-symbol-target="true"]').first(),
      ).toBeVisible({ timeout: 15000 });
      await page.goto(session);
    }
    const id = new URL(page.url()).pathname.split("/").at(-1);
    const path = "/api/repos/team/private/agents/sessions/" + id;
    const [snapshot] = await Promise.all([
      page.waitForResponse((r) => new URL(r.url()).pathname === path),
      page.reload(),
    ]);
    const { last_seq, expires_ms } = await snapshot.json();
    if (process.argv[3] === "file") {
      expect(expires_ms - Date.now()).toBeGreaterThan(89 * 60_000);
      expect(expires_ms - Date.now()).toBeLessThanOrEqual(90 * 60_000);
    }
    const followUp = page.getByLabel("Follow-up", { exact: true });
    await followUp.fill("What is beside it?");
    if (process.argv[3] === "file") {
      const saved = page.getByRole("region", { name: "Attached file" });
      await saved.getByText("Saved attachment · Excerpt").press("Enter");
      await expect(saved.locator("code")).toHaveText("last");
      // Simulate a client that missed the encoded limit. The real server
      // rejection must unlock the same draft without consuming a turn.
      await page.route(
        (url) => url.pathname === path + "/turns",
        (route) =>
          route.continue({
            postData: JSON.stringify({
              ...route.request().postDataJSON(),
              prompt: "\\".repeat(15360),
            }),
          }),
        { times: 1 },
      );
      await send();
      await expect(
        page.getByText("Shorten the prompt before sending again."),
      ).toBeVisible();
      await expect(followUp).toBeEditable();
      await page.setViewportSize({ width: 375, height: 740 });
      const switcher = page.getByRole("button", { name: "Conversations" });
      await switcher.focus();
      await page.keyboard.press("Enter");
      const list = page.getByRole("dialog", { name: "Private conversations" });
      const current = list.getByRole("link", { name: /Find the needle/ });
      await expect(current).toHaveAttribute("aria-current", "page");
      await page.keyboard.press("Escape");
      await expect(switcher).toBeFocused();
      await expect(followUp).toHaveValue("What is beside it?");
    }
    const cursors = [];
    page.on("request", (req) => {
      const url = new URL(req.url());
      if (url.pathname === path + "/events")
        cursors.push(Number(url.searchParams.get("after")));
    });
    await send();
    await expect(page.getByText("The thread is there too.")).toBeVisible({
      timeout: 30000,
    });
    await expect(followUp).toBeVisible();
    expect(cursors[0]).toBe(last_seq);
    expect(cursors.every((after) => after >= last_seq)).toBeTruthy();
    if (process.argv[3] === "file") {
      await page.locator("summary").filter({ hasText: "Limits" }).click();
      await expect(page.getByText(/Tool attempts/)).toContainText(
        "2 of 10 used · 8 left",
      );
      await expect(
        page.locator("time").filter({ hasText: "Expires" }),
      ).toHaveAttribute("datetime", new Date(expires_ms).toISOString());
      await expect(
        page.getByText(/Remaining in this conversation/),
      ).toContainText("18 turns");
      await expect(
        page.getByText(/Remaining in this conversation/),
      ).toContainText("$0.000994 USD");
    }

    // Advance only a disposable reader's clock. The original tab still
    // needs to delete this live session through the server.
    const reader = await browser.newContext({
      baseURL,
      storageState: await context.storageState(),
    });
    try {
      const copy = await reader.newPage();
      await copy.clock.install();
      await copy.goto(page.url());
      const answer = copy.getByText("The thread is there too.");
      await expect(answer).toBeVisible();
      await copy.clock.fastForward(expires_ms - Date.now() + 2000);
      await expect(copy.getByRole("alert")).toContainText("expired");
      await expect(answer).toHaveCount(0);
      await expect(
        copy.getByRole("region", { name: "Attached file" }),
      ).toHaveCount(0);
    } finally {
      await reader.close();
    }
    idle = await context.newPage();
    await idle.goto(page.url());
    await expect(idle.getByLabel("Follow-up", { exact: true })).toBeVisible();
  }
  // Some trials retain the conversation for independent HTTP checks.
  if (
    !restart &&
    !["stop", "profiles", "preview", "pinned-preview", "undo"].includes(
      process.argv[3],
    )
  ) {
    await deleteConversation();
    await expect(page.getByText("No private conversations yet.")).toBeVisible();
    if (idle) {
      await expect(idle.getByRole("alert")).toContainText("access was revoked");
      await expect(idle.getByText("The thread is there too.")).toHaveCount(0);
      await expect(idle.getByLabel("Follow-up", { exact: true })).toHaveCount(
        0,
      );
    }
  }
} finally {
  await browser.close();
}
