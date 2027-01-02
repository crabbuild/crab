import { expect, test, type Page } from "@playwright/test";
import { deflateSync } from "node:zlib";
import { mockPullRequest } from "./pulls/fixture";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";
import type { AgentEvent, AgentSessionView } from "@/lib/contracts";

async function setup(page: Page) {
  const { lifecycle } = await mockPullRequest(page);
  const session = "01941d40-a8b2-74ee-b639-8d0671d97033";
  const root = "/api/repos/team/project/agents";
  const repo = {
    id: lifecycle.repositoryId,
    owner: "team",
    name: "project",
    description: "Private",
    access: "write",
    visibility: "private",
    archived: false,
    archive_version: 0,
    can_admin: true,
    protected_branches: [],
    agent_enabled: true,
    agent_review_context: true,
  };
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        user: {
          name: "Alice",
          issuer: "https://issuer.test",
          subject: "alice",
        },
        csrf: "fixture-csrf",
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [repo] } }),
  );
  return { lifecycle, session, root, repo };
}

function profiles(develop: boolean) {
  return [
    {
      id: "pilot",
      model_execution: true,
      model: "deepseek-flash",
      destination: "https://api.deepseek.com/chat/completions",
      tools: develop
        ? ["read_file", "edit_files", "run_command", "import_files"]
        : ["read_file"],
      retention: "Fixture retention",
      limits: {
        input_tokens: 16000,
        output_tokens: 2048,
        spend_microusd: 1000,
        organization_spend_microusd: develop ? 25000000 : null,
        organization_actor_spend_microusd: develop ? 5000000 : null,
        tool_calls: 10,
        queued_seconds: 600,
        session_minutes: 10,
        command_seconds: develop ? 90 : null,
        prompt_bytes: 16384,
        page_bytes: 32768,
      },
    },
  ];
}

async function rejectSubmission(page: Page, root: string) {
  await page.route(
    (url) => url.pathname === root + "/capabilities",
    (route) => route.fulfill({ json: { profiles: profiles(true) } }),
  );
  await page.route(
    (url) => url.pathname === root + "/sessions",
    (route) =>
      route.request().method() === "GET"
        ? route.fulfill({ json: [] })
        : route.fulfill({
            status: 409,
            headers: { "x-crab-write-outcome": "rejected" },
          }),
  );
}

test("a draft stays local until sent to a compatible, approved model", async ({
  page,
}) => {
  const { root } = await setup(page);
  const [pilot] = profiles(true);
  const claude = {
    ...profiles(false)[0],
    id: "explain",
    model: "claude-sonnet-4-6",
    destination: "https://api.anthropic.com/v1/messages",
  };
  const codex = {
    ...pilot,
    id: "code",
    model: "gpt-5.3-codex",
    destination: "https://api.openai.com/v1/responses",
  };
  const writes: unknown[] = [];
  await page.route(
    (url) => url.pathname === root + "/capabilities",
    (route) =>
      route.fulfill({
        json: {
          profiles: [
            claude,
            { ...pilot, id: "preview", model_execution: false },
            pilot,
            codex,
          ],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === root + "/sessions",
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({ json: [] });
      writes.push(route.request().postDataJSON());
      return route.fulfill({
        status: 409,
        headers: { "x-crab-write-outcome": "rejected" },
      });
    },
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/team/project/agents");
  const develop = page.getByRole("button", { name: "Develop", exact: true });
  const model = page.getByRole("combobox", { name: "Model and profile" });
  await expect(develop).toBeDisabled();
  await expect(model).toContainText("claude-sonnet-4-6");
  await page.getByRole("button", { name: "Plan a change" }).click();
  const prompt = page.getByLabel("Question", { exact: true });
  await expect(prompt).toBeFocused();
  await expect(prompt).toHaveValue(/implementation plan/);
  const draft = await prompt.inputValue();
  await model.click();
  await expect(page.getByRole("option", { name: /preview/ })).toHaveCount(0);
  await page.getByRole("option", { name: /gpt-5.3-codex/ }).click();
  await develop.click();
  await expect(
    page.getByLabel("Development request", { exact: true }),
  ).toHaveValue(draft);
  await expect(page.getByText(/api.openai.com/)).toBeVisible();
  await model.click();
  await expect(page.getByRole("option", { name: /claude/ })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  expect(writes).toEqual([]);
  await page.getByRole("button", { name: "Send request" }).click();
  await expect(page.getByText(/branch or conversation changed/)).toBeVisible();
  expect(writes).toEqual([
    expect.objectContaining({
      mode: "develop",
      profile: "code",
      expected_model: "gpt-5.3-codex",
      prompt: draft,
    }),
  ]);
});

test("repository admins can narrow profiles and must review a concurrent change", async ({
  page,
}) => {
  const { root, session, lifecycle } = await setup(page);
  const [pilot] = profiles(true);
  const preview = { ...pilot, id: "preview", model_execution: false };
  let revision: string | null = null;
  let selected = ["pilot", "preview"];
  let writes = 0;
  let reads = 0;
  await page.route(
    (url) => url.pathname.startsWith(root),
    async (route) => {
      const request = route.request();
      const path = new URL(request.url()).pathname.slice(root.length);
      const json = (data: unknown) => route.fulfill({ json: data });
      if (path === "/capabilities")
        return json({
          profiles: [pilot, preview].filter((p) => selected.includes(p.id)),
        });
      if (path === "/sessions") return json([]);
      if (path !== "/admin/profiles") return route.fulfill({ status: 404 });
      if (request.method() === "GET") {
        reads++;
        return json({
          revision,
          catalog: "current",
          profiles: [pilot, preview],
          selected,
        });
      }
      expect(request.headers()["x-crab-repository-id"]).toEqual(
        lifecycle.repositoryId,
      );
      expect(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      const body = request.postDataJSON();
      expect(body).toEqual({
        request_id: expect.any(String),
        revision,
        catalog: "current",
        selected: ["pilot"],
      });
      writes++;
      if (writes === 1) {
        revision = session;
        selected = ["preview"];
        return route.fulfill({ status: 409 });
      }
      selected = body.selected;
      revision = body.request_id;
      return route.fulfill({ status: 204 });
    },
  );
  await page.setViewportSize({ width: 390, height: 740 });
  await page.goto("/team/project/agents");
  const trigger = page.getByRole("button", { name: "Agent profiles" });
  await expect(trigger).toBeVisible();
  expect(reads).toBe(0);
  await trigger.click();
  const dialog = page.getByRole("dialog", { name: "Agent profiles" });
  const checkbox = (name: string) =>
    dialog.getByRole("checkbox", { name, exact: true });
  const save = dialog.getByRole("button", { name: "Save profiles" });
  await expect(checkbox("pilot")).toBeChecked();
  await expect(dialog).toContainText("Fixture retention");
  await expect(dialog).toContainText("Up to 90 seconds per offline command");
  await expect(dialog).toContainText("Source preview only");
  await checkbox("preview").uncheck();
  page.once("dialog", (d) => d.dismiss());
  await save.click();
  expect(writes).toBe(0);
  page.once("dialog", (d) => d.accept());
  await save.click();
  await expect(dialog.getByRole("alert")).toContainText(
    "Review the current settings",
  );
  await expect(checkbox("preview")).toBeChecked();
  await expect(checkbox("pilot")).not.toBeChecked();
  await checkbox("pilot").check();
  await checkbox("preview").uncheck();
  page.once("dialog", (d) => d.accept());
  await save.click();
  await expect(dialog).toHaveCount(0);
  await trigger.click();
  await expect(checkbox("pilot")).toBeChecked();
  await expect(checkbox("preview")).not.toBeChecked();
  expect(writes).toBe(2);
});

test("prompt limits keep the draft editable and release only confirmed rejections", async ({
  page,
}) => {
  const { root } = await setup(page);
  await rejectSubmission(page, root);
  const ids: string[] = [];
  await page.route(
    (url) => url.pathname === root + "/sessions",
    (route) => {
      if (route.request().method() === "GET") return route.fallback();
      ids.push(route.request().postDataJSON().request_id);
      return route.fulfill({
        status: 413,
        headers: ids.length === 1 ? { "x-crab-write-outcome": "rejected" } : {},
      });
    },
  );
  await page.goto("/team/project/agents");
  await expect(page.getByText(/Each offline command can run/)).toHaveCount(0);
  const question = page.getByLabel("Question", { exact: true });
  const send = page.getByRole("button", { name: "Send question" });
  await question.fill("🦀".repeat(4096));
  await expect(send).toBeEnabled();
  await question.fill("🦀".repeat(4096) + "a");
  await expect(question).toHaveAccessibleDescription(/16 KiB/);
  await expect(send).toBeDisabled();
  await question.fill("\\".repeat(15360));
  await expect(question).toHaveAccessibleDescription(/30 KiB/);
  await question.press("Control+Enter");
  await expect(send).toBeDisabled();
  expect(ids).toHaveLength(0);

  const draft = "\\".repeat(15359);
  await question.fill(draft);
  await send.click();
  await expect(
    page.getByText("Shorten the prompt before sending again."),
  ).toBeVisible();
  await expect(question).toHaveValue(draft);
  await question.fill("Trace the request");
  await send.click();
  await expect(question).toBeDisabled();
  await page.getByRole("button", { name: "Retry original request" }).click();
  await expect.poll(() => ids.length).toBe(3);
  expect(ids[1]).not.toBe(ids[0]);
  expect(ids[2]).toBe(ids[1]);
});

test("a seven-day conversation keeps the worker queue bounded and waits for explicit resume", async ({
  page,
}) => {
  const { root, session, lifecycle } = await setup(page);
  const available = profiles(false);
  available[0].limits.session_minutes = 7 * 1440;
  const expiry = Date.now() + 7 * 86_400_000;
  const events: AgentEvent[] = [
    { type: "user", seq: 1, request_id: session, text: "Inspect the build" },
    { type: "interrupted", seq: 2, reason: "queue_timeout" },
  ];
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    status: "interrupted",
    model_execution: true,
    tool_calls: 0,
    remaining_turns: 19,
    title: "Inspect the build",
    source: {
      develop: false,
      branch: "refs/heads/main",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    revision: 2,
    last_seq: 2,
    usage: { input: 0, output: 0, microusd: 0 },
    resumable: true,
    updated_ms: Date.now(),
    expires_ms: expiry,
  };
  const writes: string[] = [];
  await page.route(
    (url) => url.pathname.startsWith(root),
    async (route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname.slice(root.length);
      if (req.method() !== "GET") {
        writes.push(path);
        return route.fulfill({
          status: 409,
          headers: { "x-crab-write-outcome": "rejected" },
        });
      }
      if (path === "/capabilities")
        return route.fulfill({ json: { profiles: available } });
      if (path === "/sessions") return route.fulfill({ json: [detail] });
      if (path === "/sessions/" + session)
        return route.fulfill({ json: detail });
      if (path.endsWith("/events"))
        return route.fulfill({ json: { events, next: 2, last_seq: 2 } });
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto("/team/project/agents");
  await page.locator("summary").filter({ hasText: "Limits" }).click();
  await expect(page.getByText(/7 days from creation/)).toBeVisible();
  await expect(page.getByText(/up to 10 minutes for a worker/)).toBeVisible();
  await page.goto("/team/project/agents/" + session);
  await expect(page.getByRole("alert")).toContainText("stopped in the queue");
  const resume = page.getByRole("button", { name: "Resume from checkpoint" });
  await expect(resume).toBeEnabled();
  expect(writes).toEqual([]);
  await resume.click();
  await expect.poll(() => writes).toEqual(["/sessions/" + session + "/resume"]);
});

test("a busy submission waits for explicit recovery and opens only its own receipt", async ({
  page,
}) => {
  await page.clock.install();
  const { root, session } = await setup(page);
  await rejectSubmission(page, root);
  const writes: string[] = [];
  const lookups: string[] = [];
  await page.route(
    (url) => url.pathname === root + "/sessions",
    (route) => {
      if (route.request().method() === "GET") return route.fallback();
      writes.push(route.request().postDataJSON().request_id);
      return route.fulfill({ status: 429, headers: { "retry-after": "3" } });
    },
  );
  await page.route(
    (url) => url.pathname.startsWith(root + "/submissions/"),
    (route) => {
      lookups.push(new URL(route.request().url()).pathname);
      if (lookups.length === 1)
        return route.fulfill({ status: 503, headers: { "retry-after": "2" } });
      return route.fulfill({
        json: {
          request_id: lookups.length === 2 ? session : writes[0],
          session_id: lookups.length === 3 ? "-".repeat(36) : session,
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname === root + "/sessions/" + session,
    (route) => route.fulfill({ status: 404 }),
  );
  await page.goto("/team/project/agents");
  const question = page.getByLabel("Question", { exact: true });
  await question.fill("Trace my request");
  await page.clock.pauseAt(
    await page.evaluate(() => new Date(Date.now() + 100).toISOString()),
  );
  await page.getByRole("button", { name: "Send question" }).click();
  const check = page.getByRole("button", { name: "Check submission" });
  const retry = page.getByRole("button", { name: "Retry original request" });
  await expect(check).toBeDisabled();
  await page.clock.fastForward(2999);
  await expect(retry).toBeDisabled();
  await page.clock.fastForward(1);
  await expect(check).toBeEnabled();
  expect(lookups).toHaveLength(0);
  await check.click();
  await expect(retry).toBeDisabled();
  await page.clock.fastForward(2000);
  await expect(retry).toBeEnabled();
  expect(lookups).toHaveLength(1);
  for (const reason of ["submission ID", "session ID"]) {
    await check.click();
    await expect(page.getByRole("alert")).toContainText(reason);
    await expect(question).toHaveValue("Trace my request");
    await expect(question).toBeDisabled();
  }
  await page.clock.resume();
  await page.reload();
  await check.click();
  await expect(page).toHaveURL("/team/project/agents/" + session);
  expect(writes).toHaveLength(1);
  expect(lookups).toEqual(Array(4).fill(root + "/submissions/" + writes[0]));
});

test("Ask carries the highlighted source lines at the displayed commit", async ({
  page,
}) => {
  const { root } = await setup(page);
  const commit = "a".repeat(40);
  const text = Array.from(
    { length: 120 },
    (_, i) => `// private ${i + 1}\n`,
  ).join("");
  await page.route("**/api/repos/team/project/file-preview?*", (route) =>
    route.fulfill({
      json: {
        oid: "d".repeat(40),
        size: text.length,
        mode: "100644",
        classification: "OrdinaryGit",
        preview: { state: "inline", text },
        commit,
        generation: 1,
      },
    }),
  );
  await rejectSubmission(page, root);
  const previews: unknown[] = [];
  await page.route(
    (url) => url.pathname === root + "/selection",
    (route) => {
      const req = route.request();
      expect(req.method()).toBe("POST");
      expect(req.headers()["x-csrf-token"]).toBe("fixture-csrf");
      const data = req.postDataJSON();
      previews.push(data);
      const { start, end, path } = data.selection;
      return route.fulfill({
        json: {
          commit,
          item: {
            start,
            end,
            path,
            text: text
              .split("\n")
              .slice(start - 1, end)
              .join("\n"),
          },
          truncated: true,
        },
      });
    },
  );
  await page.goto("/team/project/blob/main/README.md#L7-L9");
  const ask = page.getByRole("link", { name: /Ask about/ });
  await expect(ask).toHaveText("Ask about lines 7–9");
  const line = (n: number) =>
    page.locator(`.file-source-code [data-column-number="${n}"]`);
  await line(112).click();
  await expect(ask).toHaveText("Ask about line 112");
  await line(110).click({ modifiers: ["Shift"] });
  await expect(page).toHaveURL(/#L110-L112$/);
  await expect(ask).toHaveText("Ask about lines 110–112");
  await ask.click();
  await expect(page.getByLabel("From line")).toHaveValue("110");
  await expect(page.getByLabel("Through line")).toHaveValue("112");
  const preview = page.getByRole("region", { name: "Selected source" });
  await expect(preview.locator("code")).toHaveText(
    "// private 110\n// private 111\n// private 112",
  );
  expect(previews).toEqual([
    {
      profile: "pilot",
      branch: "refs/heads/main",
      expected_head: commit,
      selection: { kind: "file", path: "README.md", start: 110, end: 112 },
    },
  ]);
  await page.getByLabel("Question", { exact: true }).fill("Explain this");
  const send = page.getByRole("button", { name: "Send question" });
  await page.getByLabel("From line").fill("12");
  await expect(preview).toHaveCount(0);
  await expect(send).toBeDisabled();
  await page.getByLabel("From line").fill("110");
  const request = page.waitForRequest(
    (r) =>
      r.method() === "POST" && new URL(r.url()).pathname === root + "/sessions",
  );
  await send.click();
  const submitted = await request;
  expect(submitted.postDataJSON()).toMatchObject({
    expected_head: commit,
    branch: "refs/heads/main",
    selection: { kind: "file", path: "README.md", start: 110, end: 112 },
  });
  expect(submitted.postData()).not.toContain("// private");
});

test("attaching a guidance file previews only the chosen path and sends coordinates", async ({
  page,
}) => {
  const { root } = await setup(page);
  await rejectSubmission(page, root);
  const commit = "a".repeat(40);
  const path = "crates/AGENTS.md";
  const text = "Run the focused suite.";
  const previews: string[] = [];
  await page.route(
    (url) => url.pathname === root + "/selection",
    (route) => {
      const request = route.request().postDataJSON();
      previews.push(request.selection.path);
      expect(request).toEqual({
        profile: "pilot",
        branch: "refs/heads/main",
        expected_head: commit,
        selection: { kind: "file", path, start: 1, end: 100 },
      });
      const item = { path, text, start: 1, end: 1 };
      return route.fulfill({
        json: {
          commit,
          item: previews.length === 1 ? { ...item, path: "another.md" } : item,
        },
      });
    },
  );
  await page.setViewportSize({ width: 375, height: 740 });
  await page.goto("/team/project/agents");
  const prompt = page.getByLabel("Question", { exact: true });
  await prompt.fill("How should I test this?");
  const send = page.getByRole("button", { name: "Send question" });
  const attach = page.getByRole("button", { name: "Attach file" });
  const preview = page.getByRole("region", { name: "Selected source" });
  const input = page.getByLabel("Repository path");
  await attach.click();
  await expect(input).toHaveValue("AGENTS.md");
  await input.fill("../outside");
  await expect(
    page.getByRole("button", { name: "Preview file" }),
  ).toBeDisabled();
  await input.fill(path);
  await input.press("Escape");
  await expect(attach).toBeFocused();
  expect(previews).toEqual([]);
  await attach.click();
  await input.fill(path);
  await input.press("Enter");
  await expect(page.getByLabel("From line")).toBeFocused();
  await expect(page.getByRole("alert")).toContainText(
    "selection is unavailable",
  );
  await expect(preview).toHaveCount(0);
  await expect(send).toBeDisabled();
  await expect(page.getByLabel("Branch", { exact: true })).toBeDisabled();
  await page.getByRole("button", { name: "Retry source" }).click();
  await expect(preview.locator("code")).toHaveText(text);
  await expect(preview).toContainText("Lines 1–1");
  await page.getByRole("button", { name: "Remove attachment" }).click();
  await expect(preview).toHaveCount(0);
  await expect(prompt).toHaveValue("How should I test this?");
  await expect(send).toBeEnabled();
  await expect(page.getByLabel("Branch", { exact: true })).toBeEnabled();
  await attach.click();
  await input.fill(path);
  await input.press("Enter");
  await expect(preview.locator("code")).toHaveText(text);
  expect(previews).toEqual([path, path, path]);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(375);
  const request = page.waitForRequest(
    (r) =>
      r.method() === "POST" && new URL(r.url()).pathname === root + "/sessions",
  );
  await send.click();
  const submitted = await request;
  expect(submitted.postDataJSON()).toMatchObject({
    mode: "ask",
    branch: "refs/heads/main",
    expected_head: commit,
    selection: { kind: "file", path, start: 1, end: 100 },
  });
  expect(submitted.postData()).not.toContain(text);
  expect(
    await page.evaluate(() => JSON.stringify([localStorage, sessionStorage])),
  ).not.toContain(path);
});

test("changing the range retires private text and blocks sending withheld or stale excerpts", async ({
  page,
}) => {
  const { root } = await setup(page);
  await rejectSubmission(page, root);
  const commit = "a".repeat(40);
  let submissions = 0;
  page.on("request", (req) => {
    if (
      req.method() === "POST" &&
      new URL(req.url()).pathname === root + "/sessions"
    )
      submissions++;
  });
  let reads = 0;
  await page.route(
    (url) => url.pathname === root + "/selection",
    (route) => {
      reads++;
      if (reads === 2)
        return route.fulfill({ json: { omitted: "sensitive_file" } });
      if (reads === 5) return route.fulfill({ status: 409 });
      return route.fulfill({
        json: {
          commit: reads === 3 ? "b".repeat(40) : commit,
          item: {
            path: "README.md",
            start: 1,
            end: 1,
            text: "<img src='https://image.invalid/source'>",
          },
        },
      });
    },
  );
  await page.setViewportSize({ width: 375, height: 740 });
  await page.goto(
    "/team/project/agents?from_file=README.md&from_branch=refs%2Fheads%2Fmain&at=" +
      commit,
  );
  const preview = page.getByRole("region", { name: "Selected source" });
  await expect(preview.locator("code")).toContainText("<img src=");
  await expect(preview.locator("img")).toHaveCount(0);
  const question = page.getByLabel("Question", { exact: true });
  await question.fill("Read this");
  const send = page.getByRole("button", { name: "Send question" });
  await expect(send).toBeEnabled();
  await page.getByLabel("Through line").fill("2");
  await expect(preview).toHaveCount(0);
  await expect(send).toBeDisabled();
  await expect(page.getByRole("alert")).toContainText(
    "may contain credentials",
  );
  await question.press("Control+Enter");
  await page.getByRole("button", { name: "Retry source" }).click();
  await expect(page.getByRole("alert")).toContainText(
    "selection is unavailable",
  );
  await expect(preview).toHaveCount(0);
  await expect(send).toBeDisabled();
  expect(submissions).toBe(0);
  expect(reads).toBe(3);
  await page.getByRole("button", { name: "Retry source" }).click();
  await expect(preview).toBeVisible();
  await expect(send).toBeEnabled();
  const visibility = (hidden: boolean) =>
    page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", {
        value: hidden,
        configurable: true,
      });
      document.dispatchEvent(new Event("visibilitychange"));
    }, hidden);
  await visibility(true);
  await expect(preview).toHaveCount(0);
  await expect(send).toBeDisabled();
  await visibility(false);
  await expect(page.getByRole("alert")).toContainText("The source changed");
  await expect(preview).toHaveCount(0);
  await expect(send).toBeDisabled();
  await expect(question).toHaveValue("Read this");
  expect(reads).toBe(5);
  expect(submissions).toBe(0);
  expect(
    await page.evaluate(() => JSON.stringify([localStorage, sessionStorage])),
  ).not.toContain("image.invalid/source");
});

test("investigating a PR failure binds the rendered attempt to its visible head", async ({
  page,
}) => {
  const { lifecycle, session, root } = await setup(page);
  const run = "**/api/repos/team/project/actions/runs/" + session;
  const tested = "e".repeat(40);
  const branch = "refs/heads/feature/docs";
  const base = "a".repeat(40);
  let queued = true;
  await page.route(run + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key: { run: session, attempt: 2 },
          commit: tested,
          reference: "refs/pull/1/merge",
          path: ".github/workflows/ci.yml",
          queued_ms: Date.now(),
          source_expires_ms: Date.now() + 60000,
          pull: {
            number: 1,
            base_oid: base,
            head_oid: lifecycle.head,
            head_ref: branch,
            activity: queued
              ? { merge_group: { publication: { prefix: tested } } }
              : "opened",
          },
        },
        execution_enabled: true,
        status: "failure",
        jobs: [
          { id: "verify", state: "failure", runner: "ubuntu-24.04", needs: [] },
        ],
      },
    }),
  );
  await page.route(run + "/jobs/verify/logs?*", (route) =>
    route.fulfill({
      json: {
        cursor: 1,
        next: 2,
        complete: true,
        eof: true,
        steps: [[1, 1]],
        step: {
          index: 1,
          part: 0,
          stdout: { lines: ["missing validation", "[redacted]"] },
          stderr: { lines: [] },
          exit: 7,
          partial: false,
        },
      },
    }),
  );
  await rejectSubmission(page, root);
  await page.route(
    (url) => url.pathname === root + "/selection",
    (route) => {
      const { range } = route.request().postDataJSON().selection;
      if (range?.end > 2) return route.fulfill({ status: 400, json: {} });
      if (range?.start === 2 && range.end === 2)
        return route.fulfill({
          json: {
            commit: lifecycle.head,
            lines: "[redacted]",
            annotations: [],
            range,
          },
        });
      return route.fulfill({
        json: {
          commit: lifecycle.head,
          lines: "missing validation\n[redacted]",
          annotations: ["src/code.ts:7"],
        },
      });
    },
  );
  const link = page.getByRole("link", { name: "Investigate failure" });
  await page.goto(
    "/team/project/actions/runs/" + session + "?attempt=2&job=verify&cursor=1",
  );
  await expect(
    page.getByText("missing validation", { exact: true }),
  ).toBeVisible();
  await expect(link).toHaveCount(0);
  queued = false;
  await page.reload();
  await page.getByRole("link", { name: "Link to line 2" }).click();
  await link.click();
  await expect(page.getByText(/PR #1 tested merge/)).toContainText(tested);
  const preview = page.getByRole("region", { name: "Selected source" });
  const limit = page.getByLabel("Share selected log lines only");
  await expect(limit).toBeChecked();
  await expect(preview.locator("code")).toHaveText("[redacted]");
  await expect(preview).not.toContainText("src/code.ts:7");
  expect(page.url()).not.toContain("validation");
  await page
    .getByLabel("Question", { exact: true })
    .fill("Explain this failure");
  const send = page.getByRole("button", { name: "Send question" });
  await limit.uncheck();
  await expect(preview.locator("code")).toContainText("src/code.ts:7");
  await limit.check();
  await expect(send).toBeDisabled();
  const end = page.getByLabel("Through line");
  await end.fill("1");
  await expect(preview).toHaveCount(0);
  await expect(send).toBeDisabled();
  await end.fill("3");
  await expect(page.getByRole("alert")).toContainText("4 KiB");
  await expect(send).toBeDisabled();
  await end.fill("2");
  await page.getByLabel("From line").fill("1");
  // A page-wide response cannot satisfy a narrower preview request.
  await expect(page.getByRole("alert")).toContainText(
    "selection is unavailable",
  );
  await expect(send).toBeDisabled();
  await page.getByLabel("From line").fill("2");
  await expect(preview.locator("code")).toHaveText("[redacted]");
  const request = page.waitForRequest(
    (r) =>
      r.method() === "POST" && new URL(r.url()).pathname === root + "/sessions",
  );
  await page.getByRole("button", { name: "Send question" }).click();
  const input = (await request).postDataJSON();
  expect(input.branch).toBe(branch);
  expect(input.expected_head).toBe(lifecycle.head);
  expect(input.selection).toEqual({
    kind: "failure",
    run: session,
    attempt: 2,
    job: "verify",
    cursor: 1,
    range: { start: 2, end: 2 },
    comparison: { pull: 1, base, tested },
  });
  await expect(page.getByRole("alert")).toContainText(
    "The branch or conversation changed",
  );
});

test("a stale or withheld issue blocks disclosure without hiding submission recovery", async ({
  page,
}) => {
  const { root } = await setup(page);
  const source = {
    number: 1,
    version: 4,
    title: "Fix validation",
    body: "🦀".repeat(1024),
    truncated: false,
  };
  let state: "withheld" | "mismatch" | "ready" | "changed" = "withheld";
  let writes = 0;
  await page.route(
    (url) => url.pathname.startsWith(root),
    (route) => {
      const request = route.request();
      const path = new URL(request.url()).pathname.slice(root.length);
      if (path === "/capabilities")
        return route.fulfill({ json: { profiles: profiles(true) } });
      if (path === "/issues/1") {
        if (state === "changed")
          return route.fulfill({ status: 409, json: {} });
        if (state === "withheld")
          return route.fulfill({
            contentType: "application/json",
            body: "null",
          });
        return route.fulfill({
          json: state === "ready" ? source : { ...source, version: 5 },
        });
      }
      if (path === "/sessions" && request.method() === "GET")
        return route.fulfill({ json: [] });
      if (path === "/sessions" && request.method() === "POST") {
        writes++;
        expect(request.postDataJSON()).toMatchObject({
          issue: 1,
          issue_version: 4,
        });
        state = "changed";
        if (writes === 2) return route.abort("failed");
        return route.fulfill({
          status: 409,
          headers: { "x-crab-write-outcome": "rejected" },
          json: {},
        });
      }
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto(
    "/team/project/agents?mode=develop&from_issue=1&issue_version=4",
  );
  const send = page.getByRole("button", { name: "Send request" });
  const prompt = page.getByLabel("Development request", { exact: true });
  await expect(page.getByText(/Crab withheld this issue/)).toBeVisible();
  await prompt.fill("Fix the issue");
  await prompt.press("Control+Enter");
  await expect(send).toBeDisabled();
  state = "mismatch";
  await page.reload();
  await expect(page.getByText(/Could not verify this issue/)).toBeVisible();
  await expect(page.getByText(source.body)).toHaveCount(0);
  expect(writes).toBe(0);
  state = "ready";
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(page.getByText(source.body)).toBeVisible();
  await expect(page.getByText(/Full issue body shown/)).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await prompt.fill("Fix the issue");
  await send.click();
  await expect(page.getByText(/The issue changed. Reopen/)).toBeVisible();
  await expect(page.getByText(source.body)).toHaveCount(0);
  await expect(prompt).toHaveValue("Fix the issue");
  await expect(send).toBeDisabled();
  const check = page.getByRole("button", { name: "Check submission" });
  await expect(check).toHaveCount(0);
  expect(writes).toBe(1);
  state = "ready";
  await page.reload();
  await prompt.fill("Fix the issue");
  await send.click();
  await expect(check).toBeVisible();
  await page.reload();
  await expect(page.getByText(/The issue changed. Reopen/)).toBeVisible();
  await expect(check).toBeVisible();
  expect(writes).toBe(2);
  expect(
    await page.evaluate(() => JSON.stringify(sessionStorage)),
  ).not.toContain(source.body);
});

for (const scenario of ["ask", "publish", "retryDraft", "interrupted"])
  test(
    scenario === "interrupted"
      ? "an unknown command exit waits for explicit resume and recovers a lost resume reply"
      : scenario === "publish"
        ? "checking a published branch recovers the draft even after the base moves"
        : scenario === "retryDraft"
          ? "an unconfirmed draft requires a receipt check and explicit retry with the same approval"
          : "a lost Ask reply recovers by ID and a committed answer continues at its revision",
    async ({ page }) => {
      const develop = scenario !== "ask";
      const interrupted = scenario === "interrupted";
      const { lifecycle, session, root, repo } = await setup(page);
      const events: AgentEvent[] = [];
      const usage = { input: 15, output: 6, microusd: 3 };
      let detail: AgentSessionView | undefined;
      let requests = 0;
      let approval: string | undefined;
      let previewUnavailable = false;
      let published = false;
      let checks = 0;
      let writes = 0;
      const cursors: number[] = [];
      let missingPage = !develop;
      let unavailable = false;
      let draining = false;
      let original = "";
      let images = 0;
      await page.route("https://image.invalid/**", (route) => {
        images++;
        return route.abort();
      });
      await page.route(
        (url) => url.pathname.startsWith(root),
        (route) => {
          const req = route.request();
          const url = new URL(req.url());
          const path = url.pathname.slice(root.length);
          const json = (body: unknown, status = 200) =>
            route.fulfill({ status, json: body });
          if (req.method() !== "GET") {
            expect(req.headers()["x-csrf-token"]).toEqual("fixture-csrf");
            expect(req.headers()["x-crab-repository-id"]).toEqual(repo.id);
          }
          if (path === "/selection") {
            expect(req.method()).toBe("POST");
            const input = req.postDataJSON();
            expect(input.prompt).toBeUndefined();
            return json({
              commit: input.expected_head,
              ...(interrupted
                ? { changes: [{ kind: "Modified", path: "src/code.ts" }] }
                : develop
                  ? { body: "Please review the validation" }
                  : { lines: "Failed validation" }),
            });
          }
          if (path === "/issues/3") {
            expect(url.searchParams.get("version")).toBe("7");
            if (previewUnavailable) return json({}, 503);
            if (approval) return json({}, 409);
            expect(req.headers()["x-crab-repository-id"]).toBe(repo.id);
            return json({
              number: 3,
              version: 7,
              title: "Fix the message",
              body: 'Validation <img src="https://image.invalid/issue">',
              truncated: true,
            });
          }
          if (path === "/admin/sessions/" + session + "/cancel") {
            expect(req.method()).toBe("POST");
            return route.fulfill({ status: 202 });
          }
          if (path === "/capabilities")
            return json({
              disabled_reason: draining ? "draining" : null,
              profiles: profiles(develop),
            });
          if (path === "/sessions" && req.method() === "GET")
            return json(detail ? [detail] : []);
          if (path === "/sessions" && req.method() === "POST") {
            requests++;
            const input = req.postDataJSON();
            expect(input.branch).toEqual("refs/heads/main");
            expect(input.mode).toBe(develop ? "develop" : "ask");
            expect(input.issue).toBe(3);
            expect(input.issue_version).toBe(7);
            expect(input.selection).toEqual(
              interrupted
                ? { kind: "comparison", pull: 2, base: "b".repeat(40) }
                : develop
                  ? {
                      kind: "review",
                      pull: 2,
                      thread: 1,
                      version: 4,
                      base: "b".repeat(40),
                    }
                  : {
                      kind: "failure",
                      run: session,
                      attempt: 2,
                      job: "test",
                      cursor: 7,
                    },
            );
            original = input.request_id;
            const revision = interrupted ? 6 : develop ? 12 : 4;
            detail = {
              session_id: session,
              status: interrupted ? "interrupted" : "completed",
              source: {
                develop,
                branch: input.branch,
                commit: input.expected_head,
                issue: 3,
                issue_version: 7,
              },
              title: input.prompt,
              profile: "pilot",
              model_execution: true,
              tool_calls: interrupted ? 2 : develop ? 4 : 1,
              remaining_turns: scenario === "retryDraft" ? 0 : 19,
              revision,
              last_seq: revision,
              resumable: interrupted,
              usage,
              updated_ms: Date.now(),
              expires_ms: Date.now() + 600000,
            };
            events.push(
              {
                type: "user",
                request_id: original,
                seq: 1,
                text: input.prompt,
              },
              {
                type: "tool_result",
                seq: 2,
                sources: [
                  {
                    label: "src/code.ts:7",
                    url:
                      "/team/project/blob/" +
                      input.expected_head +
                      "/src/code.ts#L7",
                  },
                ],
                truncated: false,
                omitted: null,
              },
              interrupted
                ? { type: "reserved", seq: 3, maximum: usage }
                : {
                    type: "assistant",
                    text: "**Found the source** ![image](https://image.invalid/a) <img src='https://image.invalid/b'>",
                    seq: 3,
                    usage,
                  },
              ...(develop
                ? ([
                    {
                      type: "command_call",
                      seq: 4,
                      revision: 0,
                      command: "npm test",
                      usage,
                    },
                    {
                      type: "command_result",
                      seq: 5,
                      revision: 0,
                      exit: interrupted ? null : 7,
                      outputs: [],
                      output: interrupted
                        ? null
                        : "<img src='https://image.invalid/command'>",
                      truncated: !interrupted,
                      timeout: false,
                      omitted: interrupted ? "command_unknown" : null,
                    },
                  ] satisfies AgentEvent[])
                : []),
            );
            if (interrupted)
              events.push({
                type: "interrupted",
                seq: 6,
                reason: "command_unknown",
              });
            else if (develop)
              events.push(
                {
                  type: "command_call",
                  seq: 6,
                  command: "npm run format",
                  revision: 0,
                  usage,
                },
                {
                  type: "command_result",
                  seq: 7,
                  exit: 0,
                  revision: 0,
                  outputs: ["src/code.ts", "temp.ts"],
                  output: null,
                  timeout: false,
                  truncated: false,
                  omitted: null,
                },
                { type: "tool_call", seq: 8, tool: "import_files", usage },
                {
                  type: "workspace",
                  seq: 9,
                  revision: 1,
                  file_count: 1,
                  edited: [],
                  imported: ["src/code.ts"],
                },
                {
                  type: "command_call",
                  seq: 10,
                  command: "npm test",
                  revision: 1,
                  usage,
                },
                {
                  type: "command_result",
                  seq: 11,
                  revision: 1,
                  exit: 1,
                  outputs: [],
                  output: null,
                  timeout: false,
                  truncated: false,
                  omitted: null,
                },
              );
            if (!interrupted) events.push({ type: "completed", seq: revision });
            return route.abort("failed");
          }
          if (path === "/submissions/" + original)
            return json({ session_id: session, request_id: original });
          if (path === "/sessions/" + session && req.method() === "DELETE") {
            detail = undefined;
            return route.fulfill({ status: 204 });
          }
          if (path === "/sessions/" + session)
            return unavailable ? json({}, 503) : json(detail);
          if (path.endsWith("/resume") && detail) {
            requests++;
            const input = req.postDataJSON();
            expect(input).toEqual({
              revision: 6,
              request_id: expect.stringMatching(/^[a-f0-9-]{36}$/),
            });
            expect(input.request_id).not.toBe(original);
            events.push(
              { type: "resumed", seq: 7, request_id: input.request_id },
              { type: "reserved", seq: 8, maximum: usage },
              {
                type: "assistant",
                seq: 9,
                text: "The test outcome is unknown.",
                usage,
              },
              { type: "completed", seq: 10 },
            );
            detail = {
              ...detail,
              status: "completed",
              resumable: false,
              revision: 10,
              last_seq: 10,
            };
            return route.abort("failed");
          }
          if (path.endsWith("/changes") && interrupted)
            return json({
              revision: detail?.revision,
              workspace_revision: 0,
              file_count: 0,
              files: [],
              proposal: null,
              request_id: null,
            });
          if (path.endsWith("/changes"))
            return json({
              revision: 12,
              workspace_revision: 1,
              file_count: 1,
              digest: "reviewed",
              branch: "agents/" + session,
              branch_exists: !!approval,
              current_head:
                approval && scenario === "publish"
                  ? "c".repeat(40)
                  : detail?.source.commit,
              files: [
                {
                  path: "src/code.ts",
                  expected_blob: "a".repeat(40),
                  mode: 33188,
                  before: "old",
                  after: "changed",
                },
              ],
              proposal: {
                revision: 1,
                message: "fix",
                title: "Repair code",
                body: "Human review required",
              },
              request_id: approval ?? null,
              commit: approval ? "b".repeat(40) : null,
              pull: published ? 42 : null,
            });
          if (path.endsWith("/publish/check")) {
            checks++;
            expect(req.postDataJSON()).toEqual({
              request_id: approval,
              revision: 12,
              digest: "reviewed",
            });
            published = scenario === "publish";
            return json({
              commit: "b".repeat(40),
              pull: published ? 42 : null,
            });
          }
          if (path.endsWith("/publish")) {
            writes++;
            const input = req.postDataJSON();
            expect(input.digest).toBe("reviewed");
            expect(input.revision).toBe(12);
            if (!approval) {
              approval = input.request_id;
              return route.abort("failed");
            }
            expect(input.request_id).toBe(approval);
            published = true;
            return json({ pull: 42, commit: "b".repeat(40) });
          }
          if (path.endsWith("/turns")) {
            const input = req.postDataJSON();
            expect(input.revision).toBe(4);
            requests++;
            events.push(
              {
                seq: 5,
                type: "user",
                text: input.prompt,
                request_id: input.request_id,
              },
              { seq: 6, type: "assistant", text: "It runs once.", usage },
              { seq: 7, type: "completed" },
            );
            if (detail)
              detail = {
                ...detail,
                revision: 7,
                last_seq: 7,
                remaining_turns: 18,
              };
            return json({ session_id: session, revision: 5 }, 202);
          }
          if (path.endsWith("/events")) {
            if (req.headers().accept === "application/json") {
              const after = Number(url.searchParams.get("after"));
              cursors.push(after);
              if (after === 2 && missingPage) {
                missingPage = false;
                return json({}, 503);
              }
              const page = events.slice(after, after + 2);
              return json({
                events: page,
                next: after + page.length,
                last_seq: events.length,
              });
            }
            expect(req.headers().accept).toBe("text/event-stream");
            return route.fulfill({
              contentType: "text/event-stream",
              body: events
                .slice(Number(url.searchParams.get("after")))
                .map(
                  (e) =>
                    "id: " + e.seq + "\ndata: " + JSON.stringify(e) + "\n\n",
                )
                .join(""),
            });
          }
          return route.fulfill({ status: 404 });
        },
      );
      if (interrupted) {
        await page.goto("/team/project/pull/1/files");
        const link = page.getByRole("link", { name: "Ask about changes" });
        await expect(link).toBeVisible();
        const url = new URL(
          await link.evaluate((a: HTMLAnchorElement) => a.href),
        );
        expect(url.pathname).toBe("/team/project/agents");
        expect(url.searchParams.get("from_comparison")).toBe("1");
        expect(url.searchParams.get("at")).toBe(lifecycle.head);
        expect(url.searchParams.get("from_branch")).toBe(
          "refs/heads/feature/docs",
        );
      }
      const from = interrupted
        ? "from_comparison=2&review_base=" + "b".repeat(40)
        : develop
          ? "from_pull=2&thread=1&version=4&review_base=" + "b".repeat(40)
          : "from_run=" + session + "&job=test&attempt=2&cursor=7";
      const href =
        "/team/project/agents?from_issue=3&issue_version=7&" +
        from +
        "&from_branch=refs%2Fheads%2Fmain&at=";
      await page.goto(href + "c".repeat(40));
      await expect(page.getByText(/The branch changed/)).toBeVisible();
      await expect(
        page.getByRole("button", { name: "Send question" }),
      ).toHaveCount(0);
      await page.goto(href + "a".repeat(40));
      await expect(
        page.getByText(
          interrupted
            ? /Share up to 64 changed paths/
            : develop
              ? /Share the published comment/
              : /Share rendered output/,
        ),
      ).toBeVisible();
      await expect(
        page.getByRole("link", { name: "Agents", exact: true }),
      ).toHaveAttribute("aria-current", "page");
      await expect(page.getByText(/Fixture retention/)).toBeVisible();
      const shared = page.getByText(/Shared across this organization/);
      if (develop) {
        await expect(shared).toContainText(
          "$25.000000 total · $5.000000 per person",
        );
      } else {
        await expect(shared).toHaveCount(0);
      }
      await expect(
        page.getByRole("region", { name: "Selected source" }).locator("code"),
      ).toHaveText(
        interrupted
          ? "Modified  src/code.ts"
          : develop
            ? "Please review the validation"
            : "Failed validation",
      );
      const selection = page.getByRole("region", { name: "Selected issue" });
      await expect(selection).toContainText("Fix the message");
      await expect(selection).toContainText("Validation <img");
      await expect(selection).toContainText("Only this excerpt");
      await expect(selection.locator("img")).toHaveCount(0);
      await expect(page.getByText("Issue #3 · version 7")).toBeVisible();
      if (develop) {
        await page
          .getByRole("button", { name: "Develop", exact: true })
          .click();
      }
      await page
        .getByLabel(develop ? "Development request" : "Question", {
          exact: true,
        })
        .fill("Find my private code");
      await page
        .getByRole("button", {
          name: develop ? "Send request" : "Send question",
        })
        .click();
      await expect(
        page.getByRole("button", { name: "Check submission" }),
      ).toBeVisible();
      expect(
        await page.evaluate(() => JSON.stringify(sessionStorage)),
      ).not.toContain("private code");
      await page.reload();
      await page.getByRole("button", { name: "Check submission" }).click();
      await expect(page).toHaveURL(new RegExp("/agents/" + session + "$"));
      if (!develop) {
        await expect(page.getByRole("alert")).toContainText(
          "Private history is unavailable",
        );
        await expect(
          page.getByRole("link", { name: "src/code.ts:7" }),
        ).toHaveCount(0);
        await expect(page.getByLabel("Follow-up")).toHaveCount(0);
        unavailable = true;
        await page.getByRole("button", { name: "Reconnect" }).click();
        await expect(page.getByRole("alert")).toContainText(
          "Conversation status is temporarily unavailable",
        );
        unavailable = false;
        draining = true;
        await page.getByRole("button", { name: "Reconnect" }).click();
        await expect(
          page.getByText(/New conversations are paused/),
        ).toBeVisible();
        await expect(
          page.getByRole("link", { name: "New", exact: true }),
        ).toHaveCount(0);
        expect(requests).toBe(1);
      }
      if (!interrupted)
        await expect(
          page.getByText("Found the source", { exact: true }),
        ).toBeVisible();
      await expect(
        page.getByRole("link", { name: "src/code.ts:7" }),
      ).toHaveAttribute("href", /\/src\/code.ts#L7$/);
      if (interrupted) {
        await expect(page.getByText("No confirmed exit")).toBeVisible();
        await expect(
          page.getByText(/retired without a confirmed result/),
        ).toBeVisible();
        await expect(page.getByLabel("Follow-up")).toHaveCount(0);
        const resume = page.getByRole("button", {
          name: "Resume from checkpoint",
        });
        await expect(resume).toBeVisible();
        expect(requests).toBe(1);
        await resume.click();
        await page.getByRole("button", { name: "Check submission" }).click();
        await expect(page.getByText("Resumed from checkpoint")).toBeVisible();
        await expect(
          page.getByText("The test outcome is unknown."),
        ).toBeVisible();
        await expect(resume).toHaveCount(0);
        await expect(
          page.getByRole("region", { name: "Command result" }),
        ).toHaveCount(1);
        expect(requests).toBe(2);
        return;
      }
      if (develop) {
        await expect(page.getByText("Repair code")).toBeVisible();
        const button = page.getByRole("button", {
          name: "Publish branch and open draft PR",
        });
        const history = page.getByRole("region", {
          name: "Conversation history",
        });
        await expect(
          history.getByText("npm test", { exact: true }),
        ).toHaveCount(2);
        await expect(
          page.getByText("Offline commands at revision 1 · Exit 1", {
            exact: true,
          }),
        ).toBeVisible();
        const review = page.getByRole("region", { name: "Review changes" });
        await expect(
          review.getByText("2 command results are outdated."),
        ).toBeVisible();
        await review.getByText(/Offline commands at revision/).press("Enter");
        await expect(
          review.getByText("npm test", { exact: true }),
        ).toBeVisible();
        await expect(
          review.getByRole("region", { name: "Command result" }),
        ).toContainText("Failed · Exit 1");
        await expect(review.getByText("npm run format")).toHaveCount(0);
        await expect(review.getByText(/Exit 7/)).toHaveCount(0);
        const results = history.getByRole("region", { name: "Command result" });
        await expect(results.nth(1)).toContainText(
          "Captured for possible import · src/code.ts, temp.ts",
        );
        await review
          .getByRole("button", { name: "View last outdated result" })
          .click();
        await expect(results.nth(1)).toBeFocused();
        await expect(results.nth(1)).toBeInViewport();
        await expect(review).toBeVisible();
        await expect(
          page.getByText("Saved workspace revision 1 · Imported src/code.ts", {
            exact: true,
          }),
        ).toBeVisible();
        const result = results.first();
        await expect(result).toContainText("Exit 7");
        await expect(result).toContainText("Truncated");
        await expect(result).toContainText("Outdated result");
        await expect(result).toContainText("<img src=");
        await expect(result.locator("img")).toHaveCount(0);
        await expect(button).toBeDisabled();
        if (scenario === "retryDraft") {
          await expect(page.getByText("Turn limit reached")).toBeVisible();
          await expect(page.getByLabel("Follow-up")).toHaveCount(0);
          previewUnavailable = true;
          await page.reload();
          await expect(
            page.getByText(/Could not verify this issue/),
          ).toBeVisible();
          await expect(page.getByLabel(/I reviewed/)).toBeDisabled();
          expect(writes).toBe(0);
          previewUnavailable = false;
          await page
            .getByRole("button", { name: "Retry", exact: true })
            .click();
        }
        await page.getByLabel(/I reviewed/).check();
        await button.click();
        await expect(page.getByText(/Published commit/)).toBeVisible();
        await page.reload();
        const check = page.getByRole("button", { name: "Check publication" });
        const retry = page.getByRole("button", { name: "Retry draft PR" });
        await expect(check).toBeVisible();
        await expect(page.getByText(/The issue changed. Reopen/)).toBeVisible();
        await expect(page.getByLabel(/I reviewed/)).toHaveCount(0);
        await expect(retry).toHaveCount(0);
        expect(checks).toBe(0);
        expect(writes).toBe(1);
        if (scenario === "publish") {
          await expect(
            page.getByRole("link", {
              name: "Review current branch comparison",
            }),
          ).toHaveAttribute(
            "href",
            "/team/project/compare/main...agents%2F" + session,
          );
        }
        await check.click();
        if (scenario === "retryDraft") {
          await expect(retry).toBeDisabled();
          expect(writes).toBe(1);
          await page.getByLabel(/I reviewed/).check();
          await retry.click();
        }
        await expect(
          page.getByRole("link", { name: "Open pull request #42" }),
        ).toHaveAttribute("href", "/team/project/pull/42");
        await expect(
          page.getByRole("link", { name: "View pull request checks" }),
        ).toHaveAttribute("href", "/team/project/pull/42/checks");
        expect(checks).toBe(1);
        expect(writes).toBe(scenario === "publish" ? 1 : 2);
        await expect(page.getByLabel("Follow-up")).toHaveCount(0);
        return;
      }
      await expectNoAccessibilityViolations(page);
      expect(requests).toBe(1);
      cursors.length = 0;
      await page.getByLabel("Follow-up", { exact: true }).fill("How often?");
      await page.getByRole("button", { name: "Send question" }).click();
      await expect(page.getByText("It runs once.")).toBeVisible();
      await expect.poll(() => cursors).toEqual([4, 6]);
      await page.setViewportSize({ width: 375, height: 740 });
      await page.getByRole("button", { name: "Conversations" }).click();
      const all = page.getByRole("link", { name: "All conversations" });
      await expect(all).toBeVisible();
      await expect(all).toHaveAttribute("href", "/team/project/agents");
      await page.keyboard.press("Escape");
      expect(
        await page.evaluate(
          () => document.documentElement.scrollWidth <= innerWidth,
        ),
      ).toBe(true);
      expect(images).toBe(0);
      expect(requests).toBe(2);
      await page.getByRole("button", { name: "Delete", exact: true }).click();
      await page.getByRole("button", { name: "Delete conversation" }).click();
      await expect(
        page.getByText("No private conversations yet."),
      ).toBeVisible();
      await expect(
        page.getByText(/New conversations are paused/),
      ).toBeVisible();
      await expect(page.getByLabel("Question", { exact: true })).toHaveCount(0);
      await page.getByText("Stop a session by ID").click();
      await page.getByLabel("Session ID", { exact: true }).fill(session);
      page.once("dialog", (dialog) => dialog.accept());
      await page
        .getByRole("button", { name: "Stop session", exact: true })
        .click();
      await expect(page.getByText(/Stop request accepted/)).toBeVisible();
      await expect(page.getByText("Find my private code")).toHaveCount(0);
    },
  );

async function previewSession(
  page: Page,
  browserPreview = false,
  commands?: AgentEvent[],
  filePath = "index.html",
  answer = "Ready for review.\n\n" + "Additional context.\n\n".repeat(24),
) {
  const { root, session, lifecycle } = await setup(page);
  const usage = { input: 410, output: 125, microusd: 32 };
  const command = "npm test";
  const events: AgentEvent[] = [
    {
      seq: 1,
      type: "user",
      request_id: session,
      text: "Add a filter to the project list.",
    },
    { seq: 2, type: "command_call", revision: 1, command, usage },
    {
      seq: 3,
      type: "command_result",
      revision: 1,
      exit: 0,
      outputs: [],
      output: "Passed\n".repeat(24),
      timeout: false,
      truncated: false,
      omitted: null,
    },
    {
      seq: 4,
      type: "assistant",
      text: answer,
      usage,
    },
    { seq: 5, type: "completed" },
  ];
  const available = profiles(true);
  if (commands) {
    events.splice(1, 2, ...commands);
    events.forEach((event, i) => (event.seq = i + 1));
    if (!commands.length) {
      available[0].tools = ["read_file", "edit_files"];
      available[0].limits.command_seconds = null;
    }
  }
  const now = Date.now();
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    status: "completed",
    model_execution: true,
    tool_calls: 3,
    remaining_turns: 19,
    source: {
      develop: true,
      branch: "refs/heads/main",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    title: "Project filters",
    revision: events.length,
    last_seq: events.length,
    usage,
    resumable: false,
    updated_ms: now,
    expires_ms: now + 600_000,
  };
  const refs = { current_head: lifecycle.head, branch_exists: false };
  const html = `<style>p {display:none} input:checked ~ p {display:block}
    body {background-image:url(https://image.invalid/background)}</style>
    <input id="archive-toggle" type="checkbox" onclick="document.title='executed'">
    <label for="archive-toggle">Show archived</label><p>Archived projects</p>
    <script>document.title="executed"</script>
    <meta http-equiv="refresh" content="0;url=https://image.invalid/">
    <form action="https://image.invalid"><input type="file"></form>
    <img src="https://image.invalid/photo"><a href="https://image.invalid">Leave</a>`;
  let revoked = false;
  let reads = 0;
  const external: string[] = [];
  await page.route("https://image.invalid/**", (route) => {
    external.push(route.request().url());
    return route.abort();
  });
  await page.route(
    (u) => u.pathname.startsWith(root),
    (route) => {
      const url = new URL(route.request().url());
      const path = url.pathname.slice(root.length);
      const json = (data: unknown) => route.fulfill({ json: data });
      if (path === "/capabilities") return json({ profiles: available });
      if (path === "/sessions") return json([detail]);
      if (path === "/sessions/" + session) {
        reads++;
        return revoked ? route.fulfill({ status: 404 }) : json(detail);
      }
      if (path.endsWith("/events"))
        return json({ events, next: events.length, last_seq: events.length });
      if (path.endsWith("/changes"))
        return json({
          revision: events.length,
          workspace_revision: 1,
          file_count: 1,
          browser_preview: browserPreview,
          digest: "reviewed",
          ...refs,
          branch: "agents/" + session,
          request_id: null,
          commit: null,
          pull: null,
          proposal: {
            title: "Add filters",
            message: "Add filters",
            body: "Filter archived projects",
            revision: 1,
          },
          files: [
            {
              path: filePath,
              mode: 33188,
              expected_blob: null,
              before: null,
              after: filePath.endsWith(".html")
                ? html
                : "body { color: green }",
            },
          ],
        });
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto("/team/project/agents/" + session);
  return {
    expires: detail.expires_ms,
    head: lifecycle.head,
    refs,
    external,
    reads: () => reads,
    revoke: () => {
      revoked = true;
    },
  };
}

test("a lost approval reply requires a receipt check before starting over on an occupied branch", async ({
  page,
}) => {
  const fixture = await previewSession(page);
  const writes: unknown[] = [];
  await page.route(
    (url) =>
      url.pathname.endsWith("/publish") ||
      url.pathname.endsWith("/publish/check"),
    (route) => {
      writes.push(route.request().postDataJSON());
      if (route.request().url().includes("/publish/check"))
        return route.fulfill({ json: { commit: null, pull: null } });
      fixture.refs.branch_exists = true;
      return route.abort("failed");
    },
  );
  await page.getByLabel(/I reviewed/).check();
  await page
    .getByRole("button", { name: "Publish branch and open draft PR" })
    .click();
  await expect(page.getByText(/Reply lost/)).toBeVisible();
  await page.reload();
  const check = page.getByRole("button", { name: "Check publication" });
  const restart = page.getByRole("link", {
    name: "Start a new Develop conversation",
  });
  await expect(check).toBeVisible();
  await expect(restart).toHaveCount(0);
  await check.click();
  await expect(restart).toBeVisible();
  await expect(
    page.getByText(/original request may still finish/),
  ).toBeVisible();
  await expect(page.getByLabel(/I reviewed/)).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: /Retry approved/ }),
  ).toHaveCount(0);
  await expect(check).toBeVisible();
  expect(writes).toHaveLength(2);
  expect(writes[0]).toEqual(writes[1]);
});

test("a missing Develop branch never silently selects the default branch", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 744 });
  await previewSession(page);
  await page.goto(
    "/team/project/agents?mode=develop&from_branch=refs%2Fheads%2Fgone",
  );
  await expect(page.getByRole("alert")).toContainText(
    "selected branch is unavailable",
  );
  const prompt = page.getByLabel("Development request", { exact: true });
  const submit = page.getByRole("button", { name: "Send request" });
  await prompt.fill("Use a different branch");
  await expect(submit).toBeDisabled();
  await expect(page.getByRole("link", { name: /^Commit / })).toHaveCount(0);
  await page.getByRole("combobox", { name: "Branch" }).click();
  await page.getByRole("option", { name: "feature/docs" }).click();
  await expect(submit).toBeEnabled();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("workspace file pages keep long names readable and inert on phones", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 760 });
  const directory = "components";
  const path =
    directory + "/<img src='https://image.invalid/file'>" + "a".repeat(180);
  const { external } = await previewSession(page, false, [
    {
      type: "tool_call",
      seq: 2,
      tool: "list_files",
      usage: { input: 100, output: 25, microusd: 3 },
    },
    {
      type: "file_list",
      seq: 3,
      revision: 1,
      directory,
      files: [path],
      truncated: true,
    },
  ]);
  const history = page.getByRole("region", { name: "Conversation history" });
  const summary = history.getByText(
    "components · Revision 1 · 1 path · More available",
  );
  const name = history.getByText(path, { exact: true });
  await expect(summary).toBeVisible();
  await expect(name).toBeHidden();
  await summary.press("Enter");
  await expect(name).toBeVisible();
  expect(await history.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  expect(external).toEqual([]);
});

test("selected file history uses saved text without fetching source and clears on revocation", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 740 });
  const label = "src/" + "x".repeat(210) + ":2–3";
  const url = "/team/project/blob/" + "a".repeat(40) + "/asset#L2-L3";
  const text =
    "\uFEFF<img src='https://image.invalid/excerpt'>\n" + "z".repeat(3900);
  const fixture = await previewSession(page, false, [
    {
      type: "file_context",
      seq: 2,
      source: { label, url },
      text,
      truncated: true,
    },
  ]);
  const history = page.getByRole("region", { name: "Conversation history" });
  const saved = history.getByRole("region", { name: "Attached file" });
  await expect(saved.getByRole("link", { name: label })).toHaveAttribute(
    "href",
    url,
  );
  await expect(saved.locator("code")).toBeHidden();
  const reads = fixture.reads();
  const requests: string[] = [];
  page.on("request", (r) => {
    if (r.url().includes("/api/repos/")) requests.push(r.url());
  });
  await saved.getByText("Saved attachment · Excerpt").press("Enter");
  await expect(saved.locator("code")).toBeVisible();
  expect(await saved.locator("code").textContent()).toBe(text);
  await saved.getByText("Show escaped text").press("Enter");
  expect(await saved.locator("pre").last().textContent()).toBe(
    JSON.stringify(text),
  );
  await expect(saved.locator("img")).toHaveCount(0);
  expect(await history.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  expect(fixture.external).toEqual([]);
  expect(fixture.reads()).toBe(reads);
  expect(requests).toEqual([]);
  fixture.revoke();
  await page.evaluate(() =>
    document.dispatchEvent(new Event("visibilitychange")),
  );
  await expect(page.getByRole("alert")).toContainText("access was revoked");
  await expect(saved).toHaveCount(0);
  await expect(page.getByText(/image\.invalid\/excerpt/)).toHaveCount(0);
});

test("saved workspace reads show the exact bytes, distinguish absent files and clear on revocation", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 760 });
  const text =
    "\uFEFF✓\r\n<img src='https://image.invalid/hidden'>" + "a".repeat(4000);
  const size = Buffer.byteLength(text);
  const read = {
    type: "workspace_read" as const,
    seq: 0,
    revision: 1,
    path: "src/" + "b".repeat(200),
    version: "a".repeat(64),
    text,
    offset: 30,
    next: 30 + size,
  };
  const fixture = await previewSession(page, false, [
    read,
    {
      ...read,
      path: "blank",
      version: "b".repeat(64),
      text: "",
      offset: null,
      next: null,
    },
    {
      ...read,
      path: "deleted",
      text: null,
      version: "absent",
      offset: null,
      next: null,
    },
  ]);
  const history = page.getByRole("region", { name: "Conversation history" });
  await expect(
    history.getByText("blank · Revision 1 · Empty file"),
  ).toBeVisible();
  await expect(
    history.getByText("deleted · Revision 1 · File absent"),
  ).toBeVisible();
  const excerpt = history.locator("summary").filter({ hasText: read.path });
  await expect(excerpt).toContainText(
    `Excerpt · Bytes 31–${30 + size} · More available`,
  );
  const reads = fixture.reads();
  const requests: string[] = [];
  page.on("request", (r) => {
    if (r.url().includes("/agents/")) requests.push(r.url());
  });
  await excerpt.press("Enter");
  await expect(
    history.getByText("Workspace version " + read.version),
  ).toBeVisible();
  await history.getByText("Show escaped text").first().press("Enter");
  const escaped = history.locator("pre").nth(1);
  await expect(escaped).toBeVisible();
  expect(await escaped.textContent()).toBe(JSON.stringify(text));
  await expect(history.locator("img")).toHaveCount(0);
  expect(await history.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  expect(fixture.external).toEqual([]);
  expect(fixture.reads()).toBe(reads);
  expect(requests).toEqual([]);
  fixture.revoke();
  await page.evaluate(() =>
    document.dispatchEvent(new Event("visibilitychange")),
  );
  await expect(page.getByRole("alert")).toContainText("access was revoked");
  await expect(page.getByText(read.path)).toHaveCount(0);
  await expect(page.getByText(/image\.invalid\/hidden/)).toHaveCount(0);
});

test("only a complete review at one revision can enable publication", async ({
  page,
}) => {
  const { head } = await previewSession(page);
  const approve = page.getByLabel(/I reviewed/);
  await expect(approve).toBeVisible();
  const offsets: number[] = [];
  let attempt = 0;
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => {
    finish = resolve;
  });
  await page.route(
    (url) => url.pathname.endsWith("/changes"),
    async (route) => {
      const url = new URL(route.request().url());
      expect(url.searchParams.get("revision")).toBe("5");
      const offset = Number(url.searchParams.get("offset"));
      offsets.push(offset);
      if (!offset) attempt++;
      if (offset === 1 && attempt === 4) return route.fulfill({ status: 404 });
      if (offset === 1 && attempt === 3) await pending;
      const path = offset && attempt !== 2 ? "second.md" : "first.md";
      await route.fulfill({
        json: {
          revision: 5,
          workspace_revision: 2,
          digest: offset && attempt === 1 ? "different" : "same",
          branch: "agents/fixture",
          current_head: head,
          request_id: null,
          commit: null,
          pull: null,
          proposal: {
            revision: 2,
            message: "Update",
            title: "Update",
            body: "Two files",
          },
          file_count: 2,
          files: [{ path, mode: 33188, before: null, after: "updated" }],
        },
      });
    },
  );
  await page.reload();
  for (let i = 0; i < 2; i++) {
    await expect(
      page.getByText(/Could not load the saved changes/),
    ).toBeVisible();
    await expect(approve).toHaveCount(0);
    await expect(page.getByRole("heading", { name: /first.md/ })).toHaveCount(
      0,
    );
    await page.getByRole("button", { name: "Retry", exact: true }).click();
  }
  await expect.poll(() => offsets.length).toBe(6);
  await expect(approve).toHaveCount(0);
  finish();
  await expect(page.getByText("Exact contents", { exact: true })).toHaveCount(
    2,
  );
  await expect(approve).toBeVisible();
  const publish = page.getByRole("button", {
    name: "Publish branch and open draft PR",
  });
  await expect(publish).toBeDisabled();
  await approve.check();
  await expect(publish).toBeEnabled();
  expect(offsets).toEqual([0, 1, 0, 1, 0, 1]);
  await page.reload();
  await expect(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
  await expect(approve).toHaveCount(0);
  await expect(
    page.getByRole("region", { name: "Conversation history" }),
  ).toHaveCount(0);
});

test("a phone can jump through a dense review without losing text or sending approval", async ({
  page,
}) => {
  const { head, external, revoke } = await previewSession(page);
  await expect(page.getByLabel(/I reviewed/)).toBeVisible();
  await page.setViewportSize({ width: 375, height: 740 });
  const before = "\n".repeat(65536);
  const after =
    '<img src="https://image.invalid/photo">\r\n' + "updated\n".repeat(2000);
  const packed = (text: string) => ({
    zlib: deflateSync(Buffer.from(text)).toString("base64"),
    bytes: Buffer.byteLength(text),
  });
  const edge = "same\n".repeat(1500);
  const files = [
    { path: "dense.txt", before: packed(before), after: packed(after) },
    { path: "empty.txt", before: "", after: null },
    {
      path: "src/" + "long/".repeat(32) + "end.js",
      before: packed(edge + "old\n" + edge),
      after: packed(edge + "changed\n" + edge),
    },
  ];
  let reads = 0;
  await page.route(
    (url) => url.pathname.endsWith("/changes"),
    (route) => {
      reads++;
      return route.fulfill({
        json: {
          revision: 5,
          workspace_revision: 1,
          digest: "same",
          branch: "agents/fixture",
          current_head: head,
          branch_exists: false,
          request_id: null,
          commit: null,
          pull: null,
          proposal: {
            revision: 1,
            message: "Update",
            title: "Update",
            body: "Three files",
          },
          file_count: files.length,
          files: files.map((file) => ({
            ...file,
            mode: 33188,
            expected_blob: "a".repeat(40),
          })),
        },
      });
    },
  );
  let writes = 0;
  page.on("request", (request) => {
    if (request.url().endsWith("/publish")) writes++;
  });
  await page.reload();
  await page.getByRole("button", { name: "Review changes (3)" }).click();
  const pane = page.getByRole("region", { name: "Review changes" });
  const jump = pane.getByRole("button", { name: /Jump to/ });
  const dense = pane
    .getByRole("heading", { name: /Edit dense.txt/ })
    .locator("..");
  await expect(dense.getByText(/Showing full text/)).toBeVisible();
  expect(await dense.locator("pre code").allTextContents()).toEqual([
    before,
    after,
  ]);
  await expect(dense.locator("diffs-container")).toHaveCount(0);
  await dense.getByText("Exact contents").click();
  expect(await dense.locator("details pre").allTextContents()).toEqual([
    JSON.stringify(before),
    JSON.stringify(after),
  ]);
  await expect(pane.getByText("Empty file", { exact: true })).toBeVisible();
  const top = await page.evaluate(() => scrollY);
  await jump.press("Enter");
  await expect(
    page.getByRole("menuitem", { name: /Delete empty.txt/ }),
  ).toBeVisible();
  await page.keyboard.press("End");
  await expect(
    page.getByRole("menuitem", { name: "Draft pull request" }),
  ).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(page.getByRole("menuitem", { name: /end.js/ })).toBeFocused();
  await page.keyboard.press("Enter");
  const file = pane.getByRole("heading", { name: /end.js/ });
  await expect(file).toBeFocused();
  await expect(file).toBeInViewport();
  expect(await page.evaluate(() => scrollY)).toBe(top);
  expect((await file.boundingBox())!.y).toBeGreaterThan(
    (await jump.boundingBox())!.y,
  );
  const code = file
    .locator("..")
    .locator("diffs-container [data-code]")
    .first();
  await expect(code).toContainText("changed");
  await expect(code).toHaveAttribute("tabindex", "0");
  const hidden = code.locator('[data-line="1496"]');
  await expect(hidden).toHaveCount(0);
  await pane
    .getByRole("button", { name: "Show last hidden lines" })
    .press("Enter");
  await expect(hidden).toBeVisible();
  await jump.click();
  await page.getByRole("menuitem", { name: "Draft pull request" }).click();
  await expect(
    pane.getByRole("heading", { name: "Draft pull request" }),
  ).toBeFocused();
  await expect(pane.getByLabel(/I reviewed/)).not.toBeChecked();
  await expect(
    pane
      .locator('details:not([open]) [data-command-result] [data-slot="badge"]')
      .first(),
  ).toHaveCSS("transition-property", "none");
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expect(code).toContainText("changed");
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  expect({ reads, writes, external }).toEqual({
    reads: 1,
    writes: 0,
    external: [],
  });
  await jump.click();
  await expect(page.getByRole("menu")).toBeVisible();
  revoke();
  await page.evaluate(() =>
    document.dispatchEvent(new Event("visibilitychange")),
  );
  await expect(page.getByRole("alert")).toContainText("access was revoked");
  await expect(page.getByRole("menuitem", { name: /dense.txt/ })).toHaveCount(
    0,
  );
  await expect(pane).toHaveCount(0);
});

test("a split edit needs both versions of the same file before review", async ({
  page,
}) => {
  const { head } = await previewSession(page);
  const approve = page.getByLabel(/I reviewed/);
  await expect(approve).toBeVisible();
  const packed = (value: Buffer) => ({
    zlib: deflateSync(value).toString("base64"),
    bytes: value.length,
  });
  const replacement = "\uFEFFcorrected ✓\r\n";
  const body = packed(Buffer.from(replacement));
  const mutations = [
    { branch_exists: true },
    { file: { path: "another.ts" } },
    { file: { mode: 33261 } },
    { file: { expected_blob: "b".repeat(40) } },
    { file: { after: null } },
    { file: { after: { ...body, bytes: 65537 } } },
    { file: { after: { ...body, bytes: body.bytes - 1 } } },
    { file: { after: { ...body, bytes: body.bytes + 1 } } },
    { file: { after: { ...body, zlib: body.zlib.slice(0, -4) } } },
    { file: { after: packed(Buffer.from([255])) } },
  ];
  let attempt = 0;
  await page.route(
    (url) => url.pathname.endsWith("/changes"),
    async (route) => {
      const query = new URL(route.request().url()).searchParams;
      const after = query.get("after") === "true";
      const mutation = after ? mutations[attempt++] : undefined;
      expect(query.get("revision")).toBe("5");
      expect(Number(query.get("offset"))).toBe(0);
      await route.fulfill({
        json: {
          revision: 5,
          workspace_revision: 2,
          digest: "same",
          branch: "agents/fixture",
          branch_exists: mutation?.branch_exists ?? false,
          current_head: head,
          proposal: {
            revision: 2,
            message: "Update",
            title: "Update",
            body: "",
          },
          file_count: 1,
          files: [],
          partial_file: {
            path: "example.ts",
            mode: 33188,
            expected_blob: "a".repeat(40),
            before: after ? null : "original",
            after: after ? body : null,
            ...mutation?.file,
          },
        },
      });
    },
  );
  await page.reload();
  const file = page.getByRole("heading", { name: /example\.ts/ });
  for (let i = 0; i < mutations.length; i++) {
    await expect(
      page.getByText(/Could not load the saved changes/),
    ).toBeVisible();
    await expect(approve).toHaveCount(0);
    await expect(file).toHaveCount(0);
    await page.getByRole("button", { name: "Retry", exact: true }).click();
  }
  await expect(approve).toBeVisible();
  await expect(file).toContainText("Edit example.ts");
  await page.getByText("Exact contents", { exact: true }).click();
  await expect(file.locator("..").locator("details pre")).toHaveText([
    '"original"',
    JSON.stringify(replacement),
  ]);
});

test("review shows an outdated pass only in history and a refused rerun at the actual revision", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 740 });
  const usage = { input: 80, output: 20, microusd: 8 };
  const call = {
    type: "command_call",
    command: "npm test",
    revision: 0,
    usage,
    seq: 0,
  } as const;
  const refusal = {
    type: "tool_result",
    seq: 0,
    omitted: "stale_revision",
    sources: [],
    truncated: false,
  } satisfies AgentEvent;
  const fixture = await previewSession(page, false, [
    // The first request guessed a future revision. Its refusal must not
    // move to the new review just because that revision now exists.
    { ...call, command: "cargo check", revision: 1 },
    { ...refusal },
    { ...call },
    {
      type: "command_result",
      seq: 0,
      revision: 0,
      exit: 0,
      output: "Tests passed",
      outputs: [],
      timeout: false,
      omitted: null,
      truncated: false,
    },
    {
      type: "workspace",
      seq: 0,
      revision: 1,
      file_count: 1,
      edited: ["index.html"],
      imported: [],
    },
    { ...call },
    { ...refusal },
  ]);
  const history = page.getByRole("region", { name: "Conversation history" });
  await history.getByText(/Tool activity/).click();
  const draft = page.getByLabel("Follow-up", { exact: true });
  await draft.fill("Please run the new tests.");
  const reads = fixture.reads();
  const traffic: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.includes("/agents/"))
      traffic.push(request.method());
  });
  await page.getByRole("button", { name: "Review changes (1)" }).click();
  const review = page.getByRole("region", { name: "Review changes" });
  await review.getByText("Offline commands at revision 1 · Skipped").click();
  await expect(review.getByText("npm test")).toBeVisible();
  await expect(review.getByText("cargo check")).toHaveCount(0);
  await expect(review.getByText(/Tests passed|Exit 0/)).toHaveCount(0);
  await expect(review.getByText("1 command result is outdated.")).toBeVisible();
  await review
    .getByRole("button", { name: "View last outdated result" })
    .press("Enter");
  const result = history.getByRole("region", { name: "Command result" });
  await expect(result).toBeFocused();
  await expect(result).toBeInViewport();
  await expect(result).toContainText("Tests passed");
  await expect(result).toContainText("Outdated result");
  await expect(draft).toHaveValue("Please run the new tests.");
  expect(fixture.reads()).toBe(reads);
  expect(traffic).toEqual([]);
});

test("mobile review separates command refusals, capacity, timeouts and unknown exits", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 740 });
  const usage = { input: 80, output: 20, microusd: 8 };
  const call = { type: "command_call", revision: 1, usage, seq: 0 } as const;
  const receipt = {
    type: "command_result",
    revision: 1,
    exit: null,
    outputs: [],
    output: null,
    timeout: false,
    truncated: false,
    omitted: null,
    seq: 0,
  } satisfies AgentEvent;
  const fixture = await previewSession(page, false, [
    { ...call, command: "npm run build" },
    {
      type: "tool_result",
      seq: 0,
      omitted: "invalid_output_paths",
      sources: [],
      truncated: false,
    },
    { ...call, command: "npm run lint" },
    { ...receipt, omitted: "sandbox_capacity" },
    { ...call, command: "npm test" },
    { type: "interrupted", seq: 0, reason: "worker" },
    { type: "resumed", seq: 0, request_id: crypto.randomUUID() },
    { ...receipt, omitted: "command_unknown" },
    { ...call, command: "npm run check" },
    {
      ...receipt,
      exit: 0,
      timeout: true,
      truncated: true,
      output: "<img src='https://image.invalid/result'>",
    },
    { ...call, command: "cargo check" },
    { ...receipt, omitted: "checkout_space" },
  ]);
  const history = page.getByRole("region", { name: "Conversation history" });
  await expect(history.getByText(/failed or unconfirmed/)).toHaveCount(1);
  await expect(history.getByText(/2 failed or unconfirmed/)).toBeVisible();
  await page.getByRole("button", { name: "Review changes (1)" }).click();
  const review = page.getByRole("region", { name: "Review changes" });
  const summary = review.getByText(/Offline commands at revision/);
  await expect(
    review.getByRole("button", { name: "View last outdated result" }),
  ).toHaveCount(0);
  await expect(summary).toContainText(
    "Skipped, Unavailable, No confirmed exit, Timed out, Skipped",
  );
  await summary.click();
  await expect(
    review.getByText("Skipped · The requested output paths were invalid."),
  ).toBeVisible();
  const results = review.getByRole("region", { name: "Command result" });
  await expect(results).toHaveCount(4);
  await expect(results.nth(0)).toContainText("Unavailable");
  await expect(results.nth(1)).toContainText("No confirmed exit");
  await expect(review.getByText("npm test", { exact: true })).toBeVisible();
  await expect(results.nth(2)).toContainText("Timed out");
  await expect(results.nth(2)).toContainText("Truncated");
  await expect(results.nth(2)).toContainText("<img src=");
  await expect(results.nth(2).locator("img")).toHaveCount(0);
  await expect(results.nth(3)).toContainText("Skipped");
  await expect(results.nth(3)).toContainText(
    "The checkout exceeds the sandbox disk budget. The command did not run.",
  );
  expect(fixture.external).toEqual([]);
});

test("review explains when offline commands are disabled", async ({ page }) => {
  await previewSession(page, false, []);
  await expect(
    page.getByText("Offline commands are unavailable for this profile."),
  ).toBeVisible();
});

test("idle deadlines remove the private review and list title without polling", async ({
  page,
}) => {
  await page.clock.install();
  const requests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/agents/")) requests.push(request.url());
  });
  await previewSession(page);
  const review = page.getByRole("region", { name: "Review changes" });
  const prompt = page.getByText("Add a filter to the project list.");
  await expect(review).toBeVisible();
  await expect(prompt).toBeVisible();
  requests.length = 0;
  await page.clock.fastForward(601_000);
  await expect(page.getByRole("alert")).toContainText("expired");
  await expect(review).toHaveCount(0);
  await expect(prompt).toHaveCount(0);
  await expect(page.getByText("Project filters")).toHaveCount(0);
  expect(requests).toEqual([]);

  await page.clock.setSystemTime(new Date());
  await page.goto("/team/project/agents");
  await expect(page.getByText("Project filters")).toBeVisible();
  requests.length = 0;
  await page.clock.fastForward(601_000);
  await expect(page.getByText("No private conversations yet.")).toBeVisible();
  expect(requests).toEqual([]);
});

test("returning to an idle conversation rechecks access before showing the saved events", async ({
  page,
}) => {
  const fixture = await previewSession(page);
  const answer = page.getByText(/Ready for review/);
  await expect(answer).toBeVisible();
  const history: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/events?")) history.push(request.url());
  });
  const activate = () =>
    page.evaluate(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
  await activate();
  await expect.poll(fixture.reads).toBe(2);
  await expect(answer).toBeVisible();
  fixture.revoke();
  await activate();
  await expect(page.getByRole("alert")).toContainText("access was revoked");
  await expect(page.getByRole("alert")).toContainText("agent profile");
  await expect(answer).toHaveCount(0);
  await expect(page.getByText("Project filters")).toHaveCount(0);
  expect(history).toEqual([]);
});

async function openAgentStream(page: Page) {
  const { root, session, lifecycle } = await setup(page);
  await page.setViewportSize({ width: 390, height: 844 });
  const usage = { input: 10, output: 2, microusd: 3 };
  const events: AgentEvent[] = [
    {
      type: "user",
      seq: 1,
      request_id: session,
      text: "How should I filter the project list?",
    },
    { type: "reserved", seq: 2, maximum: usage },
  ];
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    status: "running",
    model_execution: true,
    tool_calls: 0,
    remaining_turns: 19,
    source: {
      develop: false,
      branch: "refs/heads/main",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    title: "Project filters",
    revision: 2,
    last_seq: 2,
    usage,
    resumable: false,
    updated_ms: Date.now(),
    expires_ms: Date.now() + 600_000,
  };
  const requests: string[] = [];
  page.on("request", (req) => {
    if (req.url().includes("image.invalid")) requests.push(req.url());
  });
  await page.route(
    (u) => u.pathname.startsWith(root),
    (route) => {
      const path = new URL(route.request().url()).pathname.slice(root.length);
      if (path === "/capabilities")
        return route.fulfill({ json: { profiles: profiles(false) } });
      if (path === "/sessions") return route.fulfill({ json: [detail] });
      if (path === "/sessions/" + session)
        return route.fulfill({ json: detail });
      if (path.endsWith("/events"))
        return route.fulfill({
          json: { events, next: events.length, last_seq: events.length },
        });
      return route.fulfill({ status: 404 });
    },
  );
  // Hold the stream open across assertions so React must render each prefix
  // before the next frame exists, including a split Markdown code fence.
  await page.addInitScript(() => {
    const fetch = window.fetch;
    window.fetch = async (input, init) => {
      if (!String(input).includes("/events?after=2&preview=true"))
        return fetch(input, init);
      return new Response(
        new ReadableStream({
          start(controller) {
            window.addEventListener("fixture-frame", (event) => {
              const data = (event as CustomEvent).detail;
              controller.enqueue(
                new TextEncoder().encode(
                  "data: " + JSON.stringify(data) + "\n\n",
                ),
              );
              if (data.type === "completed") controller.close();
            });
            document.body.dataset.streaming = "ready";
          },
        }),
        { headers: { "content-type": "text/event-stream" } },
      );
    };
  });
  const emit = (data: unknown) =>
    page.evaluate(
      (data) =>
        window.dispatchEvent(
          new CustomEvent("fixture-frame", { detail: data }),
        ),
      data,
    );
  await page.goto("/team/project/agents/" + session);
  await expect(page.locator("body")).toHaveAttribute("data-streaming", "ready");
  async function complete(text: string) {
    events.push(
      { type: "assistant", seq: 3, text, usage },
      { type: "completed", seq: 4 },
    );
    Object.assign(detail, { status: "completed", revision: 4, last_seq: 4 });
    await emit(events[2]);
    await emit(events[3]);
    return page.getByRole("article", { name: "Crab Agent answer" });
  }
  return { emit, complete, requests };
}

test("incremental Markdown stays private and is replaced by one saved answer", async ({
  page,
}) => {
  const { emit, complete, requests } = await openAgentStream(page);
  const preview = page.getByRole("article", { name: "Crab Agent preview" });
  const intro = "**Filter by name** before rendering the list.";
  await emit({ type: "preview", after: 2, text: intro });
  await expect(preview.locator("strong")).toHaveText("Filter by name");
  const prefix =
    intro +
    "\n\n```ts\nconst visible = projects.filter(p =>\n  p.name.includes(query)";
  await emit({ type: "preview", after: 2, text: prefix });
  await expect(preview.locator("code")).toContainText("projects.filter");
  await expect(page.getByText("Unsaved preview")).toBeVisible();
  await expect(page.getByText("Develop from this answer")).toHaveCount(0);
  const text =
    prefix +
    "\n);\n```\n\n[Details](https://image.invalid/link) ![alt](https://image.invalid/photo) <img src='https://image.invalid/b'>";
  await emit({ type: "preview", after: 2, text });
  await expect(preview).toContainText("Details");
  await expect(preview.locator("a,img")).toHaveCount(0);
  const answer = await complete(text);
  await expect(preview).toHaveCount(0);
  await expect(answer.locator("strong")).toHaveText("Filter by name");
  await expect(answer.locator("img,a[href^=http]")).toHaveCount(0);
  await expect(page.getByText("Turn complete", { exact: true })).toBeVisible();
  expect(requests).toEqual([]);
});

test("saved messages highlight code and render passive diagrams in both themes", async ({
  page,
}) => {
  const { emit, complete, requests } = await openAgentStream(page);
  const code =
    "const visible = projects.filter(p =>\n  p.name.includes(query)\n);";
  const text = [
    "## Filter the list",
    "Keep `projects` intact. Return matching names in the original order.",
    "```ts\n" + code + "\n```",
    "```mermaid\nflowchart LR\n  A[Projects] --> B{Match?}\n  B -->|Yes| C[Visible]\n```",
    "| Query | Result |\n| --- | --- |\n| Empty | All projects |\n| Text | Matching names |",
    "> [!TIP]\nTrim the query before filtering.",
    "- [x] Preserve the original order",
  ].join("\n\n");
  await emit({ type: "preview", after: 2, text });
  const preview = page.getByRole("article", { name: "Crab Agent preview" });
  await expect(preview).toContainText("flowchart LR");
  await expect(preview.locator("img, button")).toHaveCount(0);
  const answer = await complete(text);
  const image = answer.getByRole("img", { name: "Mermaid diagram" });
  await expect(image).toBeVisible({ timeout: 12000 });
  await expect(
    answer.getByRole("cell", { name: "Matching names" }),
  ).toBeVisible();
  await expect(
    answer.getByRole("checkbox", { name: "Preserve the original order" }),
  ).toBeChecked();
  const colors = () =>
    answer
      .locator("[data-streamdown=code-block-body] code span[style]")
      .evaluateAll((tokens) =>
        Array.from(
          new Set(tokens.map((token) => getComputedStyle(token).color)),
        ),
      );
  await expect.poll(async () => (await colors()).length).toBeGreaterThan(1);
  const light = await colors();
  await expectNoAccessibilityViolations(page);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await answer.getByRole("button", { name: "Copy code", exact: true }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe(code);
  await answer.getByRole("button", { name: "Zoom in" }).click();
  await answer.getByRole("button", { name: "Fit diagram" }).click();
  await answer.getByRole("button", { name: "Source", exact: true }).click();
  await expect(answer.locator("figure pre")).toContainText("flowchart LR");
  await answer.getByRole("button", { name: "Diagram", exact: true }).click();
  expect(
    await page.evaluate(() => document.body.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await page.setViewportSize({ width: 1280, height: 930 });
  await selectDarkTheme(page);
  await expect.poll(colors).not.toEqual(light);
  await expect(image).toBeVisible();
  await expectNoAccessibilityViolations(page);
  expect(requests).toEqual([]);
});

test("active Mermaid directives remain source text", async ({ page }) => {
  const { complete, requests } = await openAgentStream(page);
  const answer = await complete(
    '```mermaid\ngraph TD\nA --> B\nclick B "https://image.invalid/leave"\n```',
  );
  await expect(answer).toContainText("Diagram unavailable");
  await expect(answer.locator("figure pre")).toContainText("click B");
  await expect(answer.locator("img,iframe,a[href^=http]")).toHaveCount(0);
  expect(requests).toEqual([]);
});

const liveFailures = [
  "gap",
  "truncated frame",
  "empty stream",
  "capacity delay",
  "capacity limit",
  "service interruption",
] as const;

for (const failure of liveFailures) {
  test(`conversation recovery handles a live ${failure} without repeating writes`, async ({
    page,
  }) => {
    await recoverLiveEvents(page, failure);
  });
}

async function recoverLiveEvents(
  page: Page,
  failure: (typeof liveFailures)[number],
) {
  const { root, session, lifecycle } = await setup(page);
  const usage = { input: 10, output: 2, microusd: 3 };
  const events: AgentEvent[] = [
    { type: "user", seq: 1, request_id: session, text: "Private question" },
    { type: "reserved", seq: 2, maximum: usage },
    { type: "assistant", seq: 3, text: "Saved answer.", usage },
    { type: "completed", seq: 4 },
  ];
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    status: "running",
    model_execution: true,
    tool_calls: 0,
    remaining_turns: 19,
    source: {
      develop: false,
      branch: "refs/heads/main",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    title: "Private title",
    revision: 1,
    last_seq: 1,
    usage,
    resumable: false,
    updated_ms: Date.now(),
    expires_ms: Date.now() + 600_000,
  };
  let writes = 0;
  const reads: string[] = [];
  const busyAt: number[] = [];
  let stage = failure === "service interruption" ? "detail" : "restored";
  await page.route(
    (u) => u.pathname.startsWith(root),
    (route) => {
      const req = route.request();
      const url = new URL(req.url());
      const path = url.pathname.slice(root.length);
      const json = (data: unknown) => route.fulfill({ json: data });
      if (path === "/capabilities") return json({ profiles: profiles(false) });
      if (path === "/sessions") return json([detail]);
      if (path === "/sessions/" + session) {
        reads.push("authorize");
        if (stage === "detail") return route.fulfill({ status: 502 });
        return writes ? route.fulfill({ status: 404 }) : json(detail);
      }
      if (path.endsWith("/turns")) {
        writes++;
        return route.fulfill({ status: 404 });
      }
      if (path.endsWith("/events")) {
        const after = Number(url.searchParams.get("after"));
        if (failure === "capacity limit") {
          busyAt.push(performance.now());
          return route.fulfill({
            status: 429,
            headers: { "retry-after": "1" },
          });
        }
        if (req.headers().accept === "application/json") {
          reads.push("page " + after);
          if (stage === "history") return route.fulfill({ status: 500 });
          return json({
            events: events.slice(after, detail.last_seq),
            next: detail.last_seq,
            last_seq: detail.last_seq,
          });
        }
        reads.push("stream " + after);
        if (stage === "stream") return route.fulfill({ status: 504 });
        if (failure === "empty stream" && stage !== "recovered")
          return route.fulfill({ contentType: "text/event-stream", body: "" });
        Object.assign(detail, {
          revision: 4,
          last_seq: 4,
          status: "completed",
        });
        if (failure === "capacity delay") {
          busyAt.push(performance.now());
          return route.fulfill({
            status: 429,
            headers: { "retry-after": "1" },
          });
        }
        return route.fulfill({
          contentType: "text/event-stream",
          body:
            "id: 2\ndata: " +
            JSON.stringify(events[1]) +
            "\n\n" +
            (failure === "gap"
              ? "id: 4\ndata: " + JSON.stringify(events[3]) + "\n\n"
              : "id: 3\ndata: " + JSON.stringify(events[2]) + "\n"),
        });
      }
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto("/team/project/agents/" + session);
  if (failure === "empty stream") {
    await expect(page.getByRole("alert")).toContainText("Stream closed", {
      timeout: 12000,
    });
    await expect(page.getByText(/Private question/)).toHaveCount(0);
    expect(reads).toEqual([
      "authorize",
      "page 0",
      "stream 1",
      "authorize",
      "stream 1",
      "authorize",
      "stream 1",
    ]);
    stage = "recovered";
    Object.assign(detail, { last_seq: 4, revision: 4, status: "completed" });
    await page.getByRole("button", { name: "Reconnect" }).click();
    await expect(page.getByText("Saved answer.")).toBeVisible();
    expect(writes).toBe(0);
    return;
  }
  if (failure === "service interruption") {
    const documentStart = await page.evaluate(() => performance.timeOrigin);
    for (const next of ["history", "stream", "restored"]) {
      await expect(page.getByRole("alert")).toContainText(
        stage === "history"
          ? "Private history is unavailable"
          : "Conversation status is temporarily unavailable",
      );
      await expect(page.getByText("Private title")).toHaveCount(0);
      await expect(page.getByText(/Private question/)).toHaveCount(0);
      stage = next;
      if (stage === "restored")
        Object.assign(detail, {
          last_seq: 4,
          revision: 4,
          status: "completed",
        });
      await page.getByRole("button", { name: "Reconnect" }).click();
    }
    await expect(page.getByText("Saved answer.")).toBeVisible();
    expect(await page.evaluate(() => performance.timeOrigin)).toBe(
      documentStart,
    );
    expect(writes).toBe(0);
    return;
  }
  if (failure === "capacity limit") {
    await expect(page.getByRole("alert")).toContainText("server is busy");
    expect(busyAt).toHaveLength(3);
    expect(busyAt[1] - busyAt[0]).toBeGreaterThanOrEqual(1000);
    expect(busyAt[2] - busyAt[1]).toBeGreaterThanOrEqual(1000);
    expect(writes).toBe(0);
    await expect(page.getByText("Private title")).toHaveCount(0);
    return;
  }
  const answer = page.getByText("Saved answer.");
  await expect(answer).toBeVisible();
  await expect(
    page.getByText("You asked Private question", { exact: true }),
  ).toHaveCount(1);
  expect(reads).toEqual([
    "authorize",
    "page 0",
    "stream 1",
    "authorize",
    failure === "capacity delay" ? "page 1" : "page 2",
  ]);
  await page.getByLabel("Follow-up", { exact: true }).fill("Second question");
  await page.getByRole("button", { name: "Send question" }).click();
  await expect(page.getByRole("alert")).toContainText("access was revoked");
  await expect(answer).toHaveCount(0);
  await expect(page.getByText("Private title")).toHaveCount(0);
  expect(writes).toBe(1);
}

test("collapsing the tool trace hides the jump button when the answer fits", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await previewSession(
    page,
    false,
    undefined,
    "index.html",
    "Ready for review.",
  );
  const history = page.getByRole("region", { name: "Conversation history" });
  const trigger = history.getByText(/Tool activity/);
  await expect(trigger).toBeVisible();
  await history.evaluate((el) => (el.scrollTop = 0));
  const jump = page.getByRole("button", { name: "Latest message" });
  await expect(jump).toBeVisible();
  await trigger.click();
  await expect(history.getByText("npm test", { exact: true })).toBeHidden();
  await expect(jump).toBeHidden();
  await trigger.click();
  await expect(
    history.getByRole("region", { name: "Command result" }),
  ).toContainText("Exit 0");
});

test("review and conversation scroll independently and keep a mobile draft", async ({
  page,
}) => {
  const { expires, reads } = await previewSession(page);
  const pane = page.getByRole("region", { name: "Review changes" });
  await expect(pane).toBeVisible();
  const history = page.getByRole("region", { name: "Conversation history" });
  const draft = page.getByLabel("Follow-up", { exact: true });
  const left = await history.boundingBox();
  const right = await pane.boundingBox();
  expect(left!.x + left!.width).toBeLessThan(right!.x);
  await expect(draft).toBeInViewport();
  await expect(page.getByText("Ready for a follow-up")).toBeInViewport();
  await page.setViewportSize({ width: 1080, height: 640 });
  await expect(page.getByText("Ready for a follow-up")).toBeInViewport();
  const y = (await draft.boundingBox())!.y;
  expect(
    await history.evaluate((el) => el.scrollHeight > el.clientHeight),
  ).toBe(true);
  await history.evaluate((el) => (el.scrollTop = 0));
  await expect(page.getByText(/Tool activity/)).toBeInViewport();
  const tail = page.getByRole("button", { name: "Latest message" });
  await tail.click();
  await expect(page.getByText("Ready for a follow-up")).toBeInViewport();
  await history.evaluate((el) => (el.scrollTop = 0));
  await page.getByText(/Tool activity/).click();
  await expect(history.getByText("npm test", { exact: true })).toBeHidden();
  expect((await draft.boundingBox())!.y).toBe(y);
  const limits = page.locator("summary").filter({ hasText: "Limits" });
  await limits.click();
  await expect(
    page.getByText(/Each offline command can run for up to 90 seconds/),
  ).toBeVisible();
  await expect(page.getByText(/410 .*input tokens/)).toBeVisible();
  // The ledger includes attempts without a command receipt in this transcript.
  await expect(page.getByText(/Tool attempts/)).toContainText(
    "3 of 10 used · 7 left",
  );
  await expect(
    page.locator("time").filter({ hasText: "Expires" }),
  ).toHaveAttribute("datetime", new Date(expires).toISOString());
  await expect(page.getByText(/Remaining in this conversation/)).toContainText(
    "19 turns · 15,590 input tokens · 1,923 output tokens · $0.000968 USD",
  );
  await limits.click();
  await draft.fill("Keep this draft");
  await page.setViewportSize({ width: 375, height: 740 });
  const conversation = page.url();
  const initialReads = reads();
  const switcher = page.getByRole("button", { name: "Conversations" });
  await switcher.focus();
  await page.keyboard.press("Enter");
  const list = page.getByRole("dialog", { name: "Private conversations" });
  await expect(list).toBeVisible();
  const current = list.getByRole("link", { name: /Project filters/ });
  const filter = list.getByRole("searchbox", { name: "Filter conversations" });
  await filter.fill("unrelated-title");
  await expect(current).toHaveCount(0);
  await filter.fill("project");
  await expect(current).toHaveAttribute("aria-current", "page");
  await expect(current).toContainText("completed");
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await expect(switcher).toBeFocused();
  await expect(draft).toHaveValue("Keep this draft");
  await page.getByRole("button", { name: "Review changes (1)" }).click();
  await expect(pane).toBeVisible();
  await expect(draft).toBeHidden();
  await switcher.click();
  await current.click();
  await expect(list).toHaveCount(0);
  await expect(pane).toBeVisible();
  await expect(page).toHaveURL(conversation);
  expect(reads()).toBe(initialReads);
  await page.getByRole("button", { name: "Conversation", exact: true }).click();
  await expect(draft).toHaveValue("Keep this draft");
  await expect(draft).toBeInViewport();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
});

test("a phone reads other session titles only on demand and clears the view on denial", async ({
  page,
}) => {
  await page.setViewportSize({ width: 360, height: 720 });
  let lists = 0;
  page.on("request", (req) => {
    if (new URL(req.url()).pathname.endsWith("/agents/sessions")) lists++;
  });
  await previewSession(page);
  const prompt = page.getByText("Add a filter to the project list.");
  await expect(prompt).toBeVisible();
  expect(lists).toBe(0);
  const open = page.getByRole("button", { name: "Conversations" });
  await open.click();
  const list = page.getByRole("dialog", { name: "Private conversations" });
  await expect(
    list.getByRole("link", { name: /Project filters/ }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(open).toBeFocused();
  expect(lists).toBe(1);
  await page.route(
    (url) => url.pathname.endsWith("/agents/sessions"),
    (route) => route.fulfill({ status: 403 }),
  );
  await open.click();
  await expect(page.getByRole("alert")).toBeVisible();
  await expect(list).toHaveCount(0);
  await expect(prompt).toHaveCount(0);
  await expect(page.getByText("Project filters")).toHaveCount(0);
  expect(lists).toBe(2);
});

test("preview uses an isolated document and closes on revocation", async ({
  page,
}) => {
  await page.clock.install();
  const fixture = await previewSession(page);
  const review = page.getByLabel(/I reviewed/);
  await review.check();
  const open = page.getByRole("button", { name: "Preview app" });
  const frame = page.getByTitle("Isolated application preview");
  await expect(frame).toHaveCount(0);
  expect(fixture.reads()).toBe(1);
  await open.click();
  await expect(page.getByText("Run in offline browser")).toHaveCount(0);
  await expect(frame).toHaveAttribute("sandbox", "");
  const app = frame.contentFrame();
  const toggle = app.getByRole("checkbox", { name: "Show archived" });
  await expect(
    app.locator(
      "script, img, a, form, input[type=file], [onclick], meta[http-equiv=refresh]",
    ),
  ).toHaveCount(0);
  await expect(app.getByText("Archived projects")).toBeHidden();
  await toggle.check();
  await expect(app.getByText("Archived projects")).toBeVisible();
  await page.getByRole("button", { name: "Phone preview" }).click();
  expect((await frame.boundingBox())!.width).toBeLessThanOrEqual(390);
  await page.getByRole("button", { name: "Reset preview" }).click();
  await expect(toggle).not.toBeChecked();
  expect(fixture.reads()).toBe(2);
  await page.getByRole("button", { name: "Back to changes" }).click();
  await expect(review).not.toBeChecked();
  await open.click();
  await expect(toggle).toBeVisible();
  fixture.revoke();
  await page.clock.fastForward(16_000);
  await expect(frame).toHaveCount(0);
  await expect(page.getByRole("alert")).toContainText("access was revoked");
  expect(fixture.external).toEqual([]);
});

test("preview deadline removes the frame without another model request", async ({
  page,
}) => {
  await page.clock.install();
  await previewSession(page);
  await page.getByRole("button", { name: "Preview app" }).click();
  await expect(page.getByTitle("Isolated application preview")).toBeVisible();
  await page.clock.fastForward(61_000);
  await expect(page.getByTitle("Isolated application preview")).toHaveCount(0);
  await expect(page.getByText(/Preview closed/)).toBeVisible();
});

test("a mismatched delivery receipt never enables Stop or reads private history", async ({
  page,
}) => {
  const { root, session } = await setup(page);
  await rejectSubmission(page, root);
  const reads: string[] = [];
  await page.route(
    (url) => url.pathname.startsWith(root + "/sessions/"),
    (route) => {
      reads.push(new URL(route.request().url()).pathname);
      return route.fulfill({
        json: {
          session_id: "01941d40-a8b2-74ee-b639-8d0671d97034",
          status: "starting",
          model_execution: false,
        },
      });
    },
  );
  await page.goto("/team/project/agents/" + session);
  await expect(page.getByRole("alert")).toContainText("Conversation changed");
  await expect(
    page.getByRole("button", { name: "Stop", exact: true }),
  ).toHaveCount(0);
  expect(reads).toEqual([root + "/sessions/" + session]);
});

test("an accepted submission can be stopped during delivery without starting another turn", async ({
  page,
}) => {
  await page.clock.install();
  const { root, session } = await setup(page);
  let accept!: () => void;
  const response = new Promise<void>((resolve) => {
    accept = resolve;
  });
  const writes: string[] = [];
  let reads = 0;
  let events = 0;
  await page.route(
    (url) => url.pathname.startsWith(root),
    async (route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname.slice(root.length);
      if (req.method() === "POST") {
        writes.push(path);
        if (path === "/sessions") {
          await response;
          return route.fulfill({ status: 202, json: { session_id: session } });
        }
        if (path === "/sessions/" + session + "/cancel")
          return route.fulfill({ status: 202 });
      }
      if (path === "/capabilities")
        return route.fulfill({ json: { profiles: profiles(false) } });
      if (path === "/sessions") return route.fulfill({ json: [] });
      if (path === "/sessions/" + session) {
        reads++;
        return route.fulfill({
          json: {
            session_id: session,
            status: "starting",
            model_execution: false,
          },
        });
      }
      if (path.endsWith("/events")) events++;
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto("/team/project/agents");
  const question = page.getByLabel("Question", { exact: true });
  await question.fill("Trace the request");
  await page.getByRole("button", { name: "Send question" }).click();
  await expect(
    page.getByText("Confirming the selected source and submission…"),
  ).toBeVisible();
  await expect(question).toBeDisabled();
  await page.clock.pauseAt(
    await page.evaluate(() => new Date(Date.now() + 100).toISOString()),
  );
  accept();
  await expect(page.getByText("Starting conversation…")).toBeVisible();
  await expect(page.getByText(/recorded of/)).toBeHidden();
  await expect(page.getByLabel("Follow-up", { exact: true })).toHaveCount(0);
  expect(reads).toBe(1);
  const nextRead = page.waitForResponse(
    (res) => new URL(res.url()).pathname === root + "/sessions/" + session,
  );
  await page.clock.fastForward(700);
  await (await nextRead).finished();
  // A stalled handoff must not keep polling at the first retry interval.
  await page.clock.fastForward(700);
  await page.getByRole("button", { name: "Stop", exact: true }).click();
  await expect(question).toBeEnabled();
  await page.clock.fastForward(60_000);
  expect(reads).toBe(2);
  expect(events).toBe(0);
  expect(writes).toEqual(["/sessions", "/sessions/" + session + "/cancel"]);
});

test("a queued turn shows live command progress and keeps Stop while activity is collapsed", async ({
  page,
}) => {
  const { root, session, lifecycle } = await setup(page);
  const usage = { input: 50, output: 12, microusd: 8 };
  const events: AgentEvent[] = [
    { type: "user", seq: 1, request_id: session, text: "Run the tests" },
    { type: "command_call", seq: 2, revision: 0, command: "npm test", usage },
  ];
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    status: "queued",
    model_execution: true,
    tool_calls: 1,
    remaining_turns: 19,
    source: {
      develop: true,
      branch: "refs/heads/main",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    title: "Test the checkout",
    revision: 1,
    last_seq: 1,
    usage,
    resumable: false,
    updated_ms: Date.now(),
    expires_ms: Date.now() + 600_000,
  };
  let run!: () => void;
  const claimed = new Promise<void>((resolve) => {
    run = resolve;
  });
  await page.route(
    (u) => u.pathname.startsWith(root),
    (route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname.slice(root.length);
      const json = (data: unknown) => route.fulfill({ json: data });
      if (path === "/capabilities") return json({ profiles: profiles(true) });
      if (path === "/sessions") return json([detail]);
      if (path === "/sessions/" + session) return json(detail);
      if (path.endsWith("/events")) {
        const after = Number(new URL(req.url()).searchParams.get("after"));
        if (req.headers().accept === "application/json")
          return json({
            events: events.slice(after, detail.last_seq),
            next: detail.last_seq,
            last_seq: detail.last_seq,
          });
        return claimed.then(() =>
          route.fulfill({
            contentType: "text/event-stream",
            body:
              after === 1
                ? "data: " + JSON.stringify(events[1]) + "\n\n"
                : ": keep-alive\n\n",
          }),
        );
      }
      if (path.endsWith("/changes"))
        return json({ revision: 2, file_count: 0, files: [] });
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto("/team/project/agents/" + session);
  await expect(page.getByText("Queued for a worker…")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Stop", exact: true }),
  ).toBeEnabled();
  Object.assign(detail, { status: "running", revision: 2, last_seq: 2 });
  run();
  await page.getByText(/Tool activity/).click();
  await expect(page.getByText("npm test", { exact: true })).toBeHidden();
  await expect(page.getByText("Running an offline command…")).toBeVisible();
  await expect(page.getByText(/Tool attempts/)).toContainText(
    "1 of 10 used at last refresh",
  );
  await expect(page.getByText(/Remaining in this conversation/)).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Stop", exact: true }),
  ).toBeEnabled();
  await expect(page.getByLabel("Follow-up", { exact: true })).toHaveCount(0);
});

test("limits distinguish an uncertain charge, a hold and a budget refusal after reload", async ({
  page,
}) => {
  const { root, session, lifecycle } = await setup(page);
  const events: AgentEvent[] = [
    { seq: 1, type: "user", request_id: session, text: "Check the build" },
    {
      seq: 2,
      type: "reserved",
      maximum: { input: 16000, output: 2048, microusd: 201 },
    },
    { seq: 3, type: "interrupted", reason: "unconfirmed_charge" },
  ];
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    status: "interrupted",
    model_execution: true,
    tool_calls: 0,
    remaining_turns: 19,
    source: {
      develop: false,
      branch: "refs/heads/main",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    title: "Check the build",
    revision: events.length,
    last_seq: events.length,
    usage: { input: 0, output: 0, microusd: 0 },
    resumable: false,
    updated_ms: Date.now(),
    expires_ms: Date.now() + 600000,
  };
  await page.route(
    (url) => url.pathname === root + "/capabilities",
    (route) => route.fulfill({ json: { profiles: profiles(false) } }),
  );
  await page.route(
    (url) => url.pathname === root + "/sessions",
    (route) => route.fulfill({ json: [detail] }),
  );
  const path = root + "/sessions/" + session;
  await page.route(
    (url) => url.pathname === path,
    (route) => route.fulfill({ json: detail }),
  );
  await page.route(
    (url) => url.pathname === path + "/events",
    (route) => {
      const after = Number(
        new URL(route.request().url()).searchParams.get("after"),
      );
      const next = Math.min(after + 2, events.length);
      return route.fulfill({
        json: {
          events: events.slice(after, next),
          next,
          last_seq: events.length,
        },
      });
    },
  );
  await page.goto("/team/project/agents/" + session);
  const limits = page.locator("summary").filter({ hasText: "Limits" });
  await expect(limits).toContainText("Up to $0.000201 unconfirmed");
  await expect(page.getByText(/Remaining in this conversation/)).toHaveCount(0);
  await expect(limits).toContainText("$0.000000 recorded");
  await expect(
    page.getByRole("button", { name: "Resume from checkpoint" }),
  ).toHaveCount(0);

  events[2] = {
    seq: 3,
    type: "interrupted",
    reason: "reservation_unconfirmed",
  };
  await page.reload();
  await expect(page.getByRole("alert")).toContainText(
    "before contacting the model",
  );
  await expect(limits).toContainText("Up to $0.000201 may be held");
  await expect(limits).not.toContainText("unconfirmed");
  await expect(limits).toContainText("$0.000000 recorded");
  await expect(
    page.getByRole("button", { name: "Resume from checkpoint" }),
  ).toHaveCount(0);

  // The same intent can be rejected before the gateway has spent anything.
  events[2] = { seq: 3, type: "interrupted", reason: "budget" };
  await page.reload();
  await expect(page.getByRole("alert")).toContainText(
    "spending, token or tool limit",
  );
  await expect(limits).not.toContainText("unconfirmed");
  await expect(limits).toContainText("$0.000000 recorded");
});

test("clarifications wait offline and retry only the exact choice shown", async ({
  page,
}) => {
  const { root, session, lifecycle } = await setup(page);
  await page.setViewportSize({ width: 390, height: 760 });
  const usage = { input: 50, output: 20, microusd: 1 };
  const events: AgentEvent[] = [
    { seq: 1, type: "user", request_id: session, text: "Choose a view" },
    { seq: 2, type: "reserved", maximum: usage },
    { seq: 3, type: "tool_call", tool: "ask_user", usage },
    {
      seq: 4,
      type: "waiting",
      question: "Which <a>view</a>?",
      choices: ["Summary", "Details"],
    },
  ];
  const now = Date.now();
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    status: "waiting",
    model_execution: true,
    tool_calls: 1,
    remaining_turns: 19,
    source: {
      develop: false,
      branch: "refs/heads/main",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    title: "Choose a view",
    revision: 4,
    last_seq: 4,
    usage,
    resumable: false,
    updated_ms: now,
    expires_ms: now + 600000,
  };
  const writes: string[] = [];
  let reads = 0;
  await page.route(
    (u) => u.pathname.startsWith(root),
    (route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname.slice(root.length);
      if (path === "/capabilities")
        return route.fulfill({ json: { profiles: profiles(false) } });
      if (path === "/sessions") return route.fulfill({ json: [detail] });
      if (path === "/sessions/" + session)
        return route.fulfill({ json: detail });
      if (path.endsWith("/events")) {
        reads++;
        return route.fulfill({ json: { events, next: 4, last_seq: 4 } });
      }
      if (path.endsWith("/resume")) {
        writes.push(req.postData()!);
        if (writes.length === 1) return route.abort("failed");
        return route.fulfill({
          status: 409,
          headers: { "x-crab-write-outcome": "rejected" },
        });
      }
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto("/team/project/agents/" + session);
  await expect(page.getByText("Which <a>view</a>?")).toBeInViewport();
  await expect(page.getByText(/Tool attempts/)).toContainText(
    "1 of 10 used · 9 left",
  );
  const submit = page.getByRole("button", { name: "Send answer" });
  await expect(submit).toBeDisabled();
  await expect(page.getByLabel("Follow-up", { exact: true })).toHaveCount(0);
  await expectNoAccessibilityViolations(page);
  await page.getByRole("radio", { name: "Summary" }).check();
  await expect(submit).toBeInViewport();
  await submit.click();
  await page.getByRole("button", { name: "Retry original request" }).click();
  await expect(page.getByText(/conversation changed/)).toBeVisible();
  expect(writes).toHaveLength(2);
  expect(writes[1]).toBe(writes[0]);
  expect(JSON.parse(writes[0])).toEqual({
    request_id: expect.any(String),
    revision: 4,
    choice: 0,
  });
  expect(reads).toBe(1);
});

test("a stylesheet review opens an existing page only in the offline browser", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 780 });
  const fixture = await previewSession(page, true, undefined, "app.css");
  const controls: unknown[] = [];
  await page.route("**/agents/sessions/*/previews/**", (route) => {
    const request = route.request();
    if (request.method() === "POST") {
      controls.push(request.postDataJSON());
      return route.fulfill({ status: controls.length === 1 ? 409 : 202 });
    }
    return route.fulfill({
      json: { step: 0, jpeg: null, expires_ms: Date.now() + 60_000 },
    });
  });
  await page.getByRole("button", { name: "Review changes" }).click();
  await page.getByRole("button", { name: "Preview app" }).click();
  const path = page.getByLabel(/HTML path in the pinned checkout/);
  const run = page.getByRole("button", { name: "Run in offline browser" });
  await expect(path).toHaveValue("index.html");
  await expect(page.getByTitle("Isolated application preview")).toHaveCount(0);
  for (const invalid of [
    "../index.html",
    ".hidden/page.html",
    "app.css",
    "/index.html",
    "https://image.invalid/a.html",
  ]) {
    await path.fill(invalid);
    await expect(run).toBeDisabled();
  }
  expect(controls).toEqual([]);
  await path.fill("missing.html");
  await run.click();
  await expect(page.getByRole("alert")).toContainText("Check the HTML path");
  await page.getByRole("button", { name: "Close live preview" }).click();
  await expect(path).toHaveValue("missing.html");
  await path.fill("site/Example page.htm");
  await run.click();
  await expect
    .poll(() => controls)
    .toEqual(
      ["missing.html", "site/Example page.htm"].map((path) => ({
        revision: 5,
        action: { type: "open", path, workspace_revision: 1 },
      })),
    );
  await page.getByRole("button", { name: "Back to changes" }).click();
  await expect
    .poll(() => controls.at(-1))
    .toEqual({ revision: 5, action: { type: "close" } });
  expect(fixture.external).toEqual([]);
});

test("a shorter server deadline clears the offline screenshot before another poll", async ({
  page,
}) => {
  await page.clock.install();
  await previewSession(page, true);
  const jpeg = await previewJpeg(page);
  await page.getByRole("button", { name: "Preview app" }).click();
  const open = page.getByRole("button", { name: "Run in offline browser" });
  await expect(open).toBeVisible();
  const now = await page.evaluate(() => Date.now() + 1000);
  await page.clock.pauseAt(now);
  const actions: string[] = [];
  let reads = 0;
  await page.route("**/agents/sessions/*/previews/**", (route) => {
    const request = route.request();
    if (request.method() === "POST") {
      actions.push(request.postDataJSON().action.type);
      return route.fulfill({ status: 202, body: "" });
    }
    reads++;
    return route.fulfill({
      json: { step: 0, jpeg, expires_ms: now + 2500 },
    });
  });
  await open.click();
  const frame = page.getByAltText("Remote browser view");
  await expect(frame).toBeVisible();
  await page.clock.fastForward(2600);
  await expect(page.getByText(/Live preview closed/)).toBeVisible();
  await expect(frame).toHaveCount(0);
  await expect.poll(() => actions).toEqual(["open", "close"]);
  expect(reads).toBe(1);
});

async function previewJpeg(page: Page) {
  return page.evaluate(() => {
    const canvas = document.createElement("canvas");
    canvas.width = 768;
    canvas.height = 480;
    return canvas.toDataURL("image/jpeg").split(",")[1];
  });
}

test("offline preview sends numbered coordinates and discards revoked pixels", async ({
  page,
}) => {
  await page.clock.install();
  await previewSession(page, true);
  const jpeg = await previewJpeg(page);
  const controls: unknown[] = [];
  const urls = new Set<string>();
  let revoked = false;
  await page.route("**/agents/sessions/*/previews/**", (route) => {
    const request = route.request();
    urls.add(new URL(request.url()).pathname);
    if (request.method() === "POST") {
      controls.push(request.postDataJSON());
      return route.fulfill({ status: 202, body: "" });
    }
    if (revoked) return route.fulfill({ status: 404 });
    return route.fulfill({
      json: { step: controls.length - 1, jpeg, expires_ms: Date.now() + 60000 },
    });
  });
  await page.getByRole("button", { name: "Preview app" }).click();
  const select = page.getByRole("combobox", { name: "Preview file" });
  await select.click();
  await page.getByRole("option", { name: "Other page in checkout" }).click();
  await expect(page.getByTitle("Isolated application preview")).toHaveCount(0);
  await select.click();
  await page.getByRole("option", { name: "index.html" }).click();
  await expect(page.getByTitle("Isolated application preview")).toBeVisible();
  await page.getByRole("button", { name: "Run in offline browser" }).click();
  const remote = page.getByRole("button", {
    name: "Interact with remote application",
  });
  await remote.press("ArrowLeft");
  await remote.press("Shift+ArrowDown");
  await remote.press("Enter");
  await expect(page.getByText(/1\/12 clicks/)).toBeVisible();
  revoked = true;
  await page.clock.fastForward(4100);
  await expect(page.getByText(/Live preview closed/)).toBeVisible();
  await expect(remote).toHaveCount(0);
  await expect
    .poll(() => controls)
    .toEqual([
      {
        revision: 5,
        action: { type: "open", path: "index.html", workspace_revision: 1 },
      },
      { revision: 5, action: { type: "click", step: 1, x: 372, y: 241 } },
      { revision: 5, action: { type: "close" } },
    ]);
  expect(urls.size).toBe(1);
});

test("Develop copies only a confirmed Ask answer on its original branch", async ({
  page,
}) => {
  const { root, session, lifecycle } = await setup(page);
  await page.setViewportSize({ width: 390, height: 760 });
  const usage = { input: 100, output: 50, microusd: 2 };
  const selected =
    "Use an inline error. <img src=https://image.invalid/private>";
  const events: AgentEvent[] = [
    { seq: 1, type: "user", request_id: "first", text: "Private question" },
    { seq: 2, type: "assistant", text: selected, usage },
    { seq: 3, type: "completed" },
    { seq: 4, type: "user", request_id: "next", text: "Private follow-up" },
    { seq: 5, type: "assistant", text: "Unrelated reply", usage },
    { seq: 6, type: "completed" },
  ];
  const detail: AgentSessionView = {
    session_id: session,
    profile: "pilot",
    model_execution: true,
    tool_calls: 1,
    remaining_turns: 18,
    status: "completed",
    title: "Private question",
    revision: 6,
    last_seq: 6,
    source: {
      develop: false,
      branch: "refs/heads/feature/docs",
      commit: lifecycle.head,
      issue: null,
      issue_version: null,
    },
    usage,
    resumable: false,
    updated_ms: Date.now(),
    expires_ms: Date.now() + 600000,
  };
  let visible = true;
  let writes = 0;
  await page.route(
    (url) => url.pathname.startsWith(root),
    (route) => {
      const req = route.request();
      const url = new URL(req.url());
      const path = url.pathname.slice(root.length);
      if (req.method() === "POST") {
        writes++;
        expect(path).toBe("/sessions");
        expect(req.postDataJSON()).toEqual({
          request_id: expect.stringMatching(/^[0-9a-f-]{36}$/),
          profile: "pilot",
          expected_model: "deepseek-flash",
          mode: "develop",
          branch: detail.source.branch,
          expected_head: lifecycle.head,
          issue: null,
          issue_version: null,
          prompt: "Implement the validation",
          selection: { kind: "answer", session, seq: 2 },
        });
        return route.abort("failed");
      }
      if (path === "/capabilities")
        return route.fulfill({
          json: {
            profiles: [
              {
                ...profiles(true)[0],
                id: "other",
                model: "gpt-5.3-codex",
                destination: "https://api.openai.com/v1/responses",
              },
              ...profiles(true),
            ],
          },
        });
      if (path === "/sessions")
        return route.fulfill({ json: visible ? [detail] : [] });
      if (visible && path === "/sessions/" + session)
        return route.fulfill({ json: detail });
      if (visible && path.endsWith("/events")) {
        const after = Number(url.searchParams.get("after"));
        return route.fulfill({
          json: { events: events.slice(after), next: 6, last_seq: 6 },
        });
      }
      return route.fulfill({ status: 404 });
    },
  );
  await page.goto("/team/project/agents/" + session);
  const links = page.getByRole("link", { name: "Develop from this answer" });
  await expect(links).toHaveCount(2);
  await links.first().click();
  const form = page.url();
  expect(form).not.toContain("inline");
  const quote = page.getByRole("region", { name: "Selected Ask answer" });
  await expect(quote).toContainText(selected);
  await expect(quote.locator("img")).toHaveCount(0);
  await expect(quote).not.toContainText("Unrelated reply");
  await expect(page.getByLabel("Branch", { exact: true })).toBeDisabled();
  await expect(
    page.getByRole("group", { name: "Mode", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("combobox", { name: "Model and profile" }),
  ).toHaveCount(0);
  await expectNoAccessibilityViolations(page);
  const send = page.getByRole("button", { name: "Send request" });
  const prompt = page.getByLabel("Development request", { exact: true });
  await prompt.fill("Implement the validation");
  await prompt.press("Control+Enter");
  await expect(send).toBeDisabled();
  expect(writes).toBe(0);
  await page.getByLabel(/Copy this answer/).check();
  await expect(send).toBeEnabled();
  await page.reload();
  await expect(page.getByLabel(/Copy this answer/)).not.toBeChecked();
  await page.goto(form.replace("answer_seq=2", "answer_seq=1"));
  await expect(page.getByRole("alert")).toContainText("answer is unavailable");
  await expect(send).toHaveCount(0);
  detail.source.commit = "d".repeat(40);
  await page.goto(form);
  await expect(page.getByRole("alert")).toContainText("branch changed");
  await expect(send).toHaveCount(0);
  detail.source.commit = lifecycle.head;
  await page.reload();
  await page.getByLabel(/Copy this answer/).check();
  await prompt.fill("Implement the validation");
  await send.click();
  await expect(
    page.getByRole("button", { name: "Check submission" }),
  ).toBeVisible();
  expect(writes).toBe(1);
  visible = false;
  await page.reload();
  await expect(quote).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Check submission" }),
  ).toBeVisible();
  expect(writes).toBe(1);
  const storage = await page.evaluate(() => JSON.stringify(sessionStorage));
  expect(storage).not.toContain("inline error");
  expect(storage).not.toContain("Implement the validation");
});
