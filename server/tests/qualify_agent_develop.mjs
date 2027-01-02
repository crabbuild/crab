// Only the fixed synthetic form runs in the host verifier. The Crab trial
// compares bytes here and verifies the entire fetched Git tree in Rust.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const { chromium, expect } = createRequire(
  new URL("../../packages/ui/package.json", import.meta.url),
)("@playwright/test");
const [, , origin, base, crab, lost] = process.argv;
expect(origin).toMatch(/^http:\/\/127\.0\.0\.1:\d+$/);
expect(base).toMatch(/^[a-f0-9]{40}$/);
const driver = fileURLToPath(new URL("./agent_validation.py", import.meta.url));
const fixture = JSON.parse(
  crab
    ? readFileSync(crab, "utf8")
    : execFileSync("python3", ["-B", driver, "fixture"]),
);
function verify(stage, files) {
  if (crab) {
    expect(files).toEqual(fixture.after);
    return;
  }
  const report = execFileSync("python3", ["-B", driver, stage], {
    input: JSON.stringify(files),
    timeout: 90000,
  });
  console.log(report.toString().trim());
}
const signed = Boolean(crab && fixture.commands);
if (!crab) verify("base", fixture.before);
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ baseURL: origin });
  page.setDefaultTimeout(30000);
  const api = "/api/repos/team/private";
  async function read(path) {
    const response = await page.request.get(api + path);
    expect(response.ok()).toBeTruthy();
    return response.json();
  }

  await page.goto("/auth/login?return_to=%2Fteam%2Fprivate%2Fissues%2F1");
  await page.getByRole("link", { name: "Implement with Agent" }).click();
  const preview = page.getByRole("region", { name: "Selected issue" });
  await expect(preview).toContainText(fixture.issue.body);
  if (crab) {
    expect(Buffer.byteLength(fixture.issue.body)).toBe(4096);
    await expect(preview).toContainText("Full issue body shown.");
    await expect(preview).not.toContainText("Only this excerpt");
  }
  await page
    .getByLabel("Development request", { exact: true })
    .fill(fixture.prompt);
  const [created] = await Promise.all([
    page.waitForResponse(
      (r) =>
        r.request().method() === "POST" &&
        new URL(r.url()).pathname === api + "/agents/sessions",
    ),
    page.getByRole("button", { name: "Send request" }).click(),
  ]);
  expect(created.status()).toBe(202);
  expect(created.request().postDataJSON()).toMatchObject({
    mode: "develop",
    issue: 1,
    issue_version: 1,
    expected_head: base,
  });
  const { session_id } = await created.json();
  const session = "/agents/sessions/" + session_id;
  const approval = page.getByLabel(/I reviewed/);
  await approval
    .or(page.getByText("Turn complete", { exact: true }))
    .or(page.getByRole("alert"))
    .first()
    .waitFor({ timeout: signed ? 660000 : 180000 });
  const snapshot = await read(session);
  const { usage, revision } = snapshot;
  console.log(
    crab ? "Crab Develop" : "Synthetic Develop",
    snapshot.status,
    snapshot.tool_calls,
    "tools",
    usage,
  );
  const events = [];
  while (events.length < revision) {
    const batch = await read(session + "/events?after=" + events.length);
    expect(batch.last_seq).toBe(revision);
    expect(batch.events.length).toBeGreaterThan(0);
    for (const event of batch.events) {
      expect(event.seq).toBe(events.length + 1);
      events.push(event);
    }
    expect(batch.next).toBe(events.length);
  }
  // Only the synthetic form has two recovery slots. Check every extra
  // call and its receipt before checking the original five-step sequence.
  const recovery = new Set();
  const reads = new Map();
  for (const event of events) {
    const call = events[event.seq - 2];
    if (event.type === "workspace_read") {
      expect(call.tool).toBe("read_workspace");
      if (!crab && reads.has(event.path)) {
        const { text, version, revision } = reads.get(event.path);
        expect(event).toMatchObject({ text, version, revision });
        recovery.add(call.seq);
      } else {
        expect(reads.has(event.path)).toBe(false);
        reads.set(event.path, event);
      }
    }
    if (
      !crab &&
      event.type === "tool_result" &&
      call.tool === "edit_files" &&
      ["stale_file", "stale_revision", "workspace_read_required"].includes(
        event.omitted,
      )
    ) {
      recovery.add(call.seq);
    }
  }
  expect(recovery.size).toBeLessThanOrEqual(2);
  const accepted = events.filter((e) => e.type === "workspace");
  expect(accepted).toHaveLength(1);
  for (const seq of recovery) expect(seq).toBeLessThan(accepted[0].seq);
  const failures = events
    .filter(
      (event) =>
        (event.omitted && !recovery.has(event.seq - 1)) ||
        event.type === "interrupted",
    )
    .map(({ seq, reason, omitted }) => ({ seq, reason: reason ?? omitted }));
  expect(failures).toEqual([]);
  expect(snapshot.status).toBe("completed");
  expect(snapshot.source).toMatchObject({
    develop: true,
    commit: base,
    issue: 1,
    issue_version: 1,
  });
  expect(snapshot.tool_calls).toBe(signed ? 7 : 5 + recovery.size);
  const decisions = events.filter((event) => event.usage);
  const required = decisions.filter((event) => !recovery.has(event.seq));
  expect(required.map((e) => e.tool ?? e.type)).toEqual([
    "read_issue",
    "read_workspace",
    "read_workspace",
    ...(signed ? ["command_call"] : []),
    "edit_files",
    ...(signed ? ["command_call"] : []),
    "propose_changes",
    "assistant",
  ]);
  for (const [field, limit] of Object.entries({
    input: 80000,
    output: 3000,
    microusd: 30000,
  })) {
    expect(usage[field]).toBeGreaterThan(0);
    expect(usage[field]).toBeLessThanOrEqual(limit);
    expect(usage[field]).toBe(
      decisions.reduce((sum, event) => sum + event.usage[field], 0),
    );
  }
  // The provider follows the requested read order. JSON object keys can be
  // sorted during serialization, independently of that sequence.
  expect([...fixture.paths].sort()).toEqual(Object.keys(fixture.before).sort());
  expect([...reads.values()]).toMatchObject(
    fixture.paths.map((path) => ({
      path,
      text: fixture.before[path],
      revision: 0,
    })),
  );
  const results = events.filter((e) => e.type === "command_result");
  expect(results).toHaveLength(signed ? 2 : 0);
  if (signed) {
    expect(events.filter((e) => e.type === "command_call")).toMatchObject(
      fixture.commands.map((command, revision) => ({ command, revision })),
    );
    expect(results).toMatchObject([
      {
        revision: 0,
        exit: 7,
        output: "excerpt clipped\n",
        timeout: false,
        truncated: false,
      },
      { revision: 1, exit: 0, timeout: false, truncated: false },
    ]);
    expect(results[1].output).toMatch(/^excerpt complete\n/);
  }
  expect(events.filter((e) => e.type === "command_call")).toHaveLength(
    results.length,
  );
  const review = await read(session + "/changes?revision=" + revision);
  const body = "Refs #1\n\n" + (crab ? fixture.body : "Show the name error.");
  expect(review).toMatchObject({
    revision,
    workspace_revision: 1,
    current_head: base,
    branch_exists: false,
    file_count: Object.keys(fixture.after).length,
    commit: null,
    pull: null,
    proposal: { title: fixture.title, message: fixture.title, body },
  });
  expect(review.files.map((file) => file.path)).toEqual(
    Object.keys(fixture.after).sort(),
  );
  await page.reload();
  await expect(approval).toBeVisible();
  const jump = page.getByRole("button", { name: /Jump to/ });
  const reviewed = {};
  for (const file of review.files) {
    const { path, before, after, mode } = file;
    expect(mode).toBe(0o100644);
    expect(before).toBe(fixture.before[path] ?? null);
    expect(after === fixture.after[path]).toBe(true);
    const heading = page.getByRole("heading", {
      name: `${before === null ? "Add" : "Edit"} ${path} · 100644`,
      exact: true,
    });
    await jump.click();
    await page.getByRole("menuitem").filter({ hasText: path }).click();
    await expect(heading).toBeFocused();
    await expect(heading).toBeInViewport();
    const panel = heading.locator("..");
    await panel.getByText("Exact contents").click();
    expect(await panel.locator("details pre").allTextContents()).toEqual([
      before === null ? "File absent" : JSON.stringify(before),
      JSON.stringify(after),
    ]);
    reviewed[path] = after;
  }
  verify("review", reviewed);
  await jump.click();
  await page.getByRole("menuitem", { name: "Draft pull request" }).click();
  await expect(
    page.getByRole("heading", { name: "Draft pull request" }),
  ).toBeFocused();
  const publish = page.getByRole("button", {
    name: "Publish branch and open draft PR",
  });
  await expect(publish).toBeDisabled();
  await expect(approval).toBeEnabled();
  await approval.check();
  await expect(publish).toBeEnabled();
  const endpoint = api + session + "/publish";
  const writes = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname === endpoint)
      writes.push(request.postDataJSON());
  });
  async function submit(button, path = endpoint) {
    const [response] = await Promise.all([
      page.waitForResponse(
        (r) =>
          r.request().method() === "POST" && new URL(r.url()).pathname === path,
      ),
      button.click(),
    ]);
    return response;
  }
  const publication = await submit(publish);
  expect(publication.status()).toBe(lost ? 503 : 200);
  const approved = publication.request().postDataJSON();
  expect(approved).toEqual({
    request_id: expect.stringMatching(/^[0-9a-f-]{36}$/),
    revision,
    digest: review.digest,
  });
  const link = page.getByRole("link", { name: "Open pull request #1" });
  let checkedCommit;
  if (lost) {
    const draft = lost === "draft";
    const count = draft ? 1 : 0;
    const check = page.getByRole("button", { name: "Check publication" });
    const retry = page.getByRole("button", { name: "Retry draft PR" });
    await expect(check).toBeVisible();
    // Forget the tab's approval. Only the server's journal can identify
    // the request after the owner wrote the effect and lost its reply.
    await page.evaluate(() => sessionStorage.clear());
    await page.reload();
    await expect(check).toBeVisible();
    await expect(retry).toHaveCount(0);
    const partial = await read(session + "/changes?revision=" + revision);
    expect(partial).toMatchObject({
      ...approved,
      commit: draft ? expect.stringMatching(/^[a-f0-9]{40}$/) : null,
      pull: null,
    });
    expect((await read("/pulls")).items).toHaveLength(count);
    const checked = await submit(check, endpoint + "/check");
    expect(checked.status()).toBe(200);
    expect(checked.request().postDataJSON()).toEqual(approved);
    const receipt = await checked.json();
    expect(receipt.commit).toMatch(/^[a-f0-9]{40}$/);
    checkedCommit = receipt.commit;
    expect(receipt.pull).toBe(draft ? 1 : null);
    expect((await read("/pulls")).items).toHaveLength(count);
    expect(writes).toEqual([approved]);
    if (!draft) {
      await expect(retry).toBeDisabled();
      await approval.check();
      expect((await submit(retry)).status()).toBe(200);
    }
  }
  await expect(link).toBeVisible();
  await page.reload();
  await expect(link).toBeVisible();
  // The UI reloads on success without consuming the POST body. Verify
  // the saved receipt bound to the browser's original approval instead.
  const saved = await read(session + "/changes?revision=" + revision);
  expect(writes).toEqual(lost === "branch" ? [approved, approved] : [approved]);
  expect(saved).toMatchObject({ ...approved, pull: 1, files: review.files });
  const { commit } = saved;
  expect(commit).toMatch(/^[0-9a-f]{40}$/);
  if (lost) expect(commit).toBe(checkedCommit);
  expect(await read("/pulls/1")).toMatchObject({
    draft: true,
    title: fixture.title,
    body,
    head_ref: "refs/heads/" + saved.branch,
    base_ref: "refs/heads/main",
    head_oid: commit,
    base_oid: base,
  });
  const files = {};
  for (const path of Object.keys(reviewed)) {
    const blob = await page.request.get(api + "/blob", {
      params: { rev: commit, path_hex: Buffer.from(path).toString("hex") },
    });
    expect(blob.ok()).toBeTruthy();
    files[path] = await blob.text();
  }
  verify("published", files);
  expect((await read(session)).usage).toEqual(usage);
  await page.getByRole("button", { name: "Delete", exact: true }).click();
  await page.getByRole("button", { name: "Delete conversation" }).click();
  await page.waitForURL("/team/private/agents");
  expect((await page.request.get(api + session)).status()).toBe(404);
  expect((await read("/pulls")).items).toHaveLength(1);
  expect(await read("/pulls/1")).toMatchObject({
    draft: true,
    head_oid: commit,
  });
  console.log(crab ? "Crab Git" : "Synthetic Git", { base, commit });
} finally {
  await browser.close();
}
