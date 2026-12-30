import { expect, test, type Page } from "@playwright/test";
import type { Release } from "@/features/releases/api";
import { openRecovery, recoveryChip } from "./recovery";
const repoId = "00000000-0000-4000-8000-000000000099";
const original = "a".repeat(40);
const next = "b".repeat(40);
const account = JSON.stringify(["https://identity.example", "alice"]);
const draftKey = `crab.releases.draft.v1:${encodeURIComponent(account)}:${repoId}`;
const journalKey = `crab.releases.submission.v1:${account}`;
async function fixture(page: Page) {
  const state = {
    head: original,
    repoId,
    denied: false,
    subject: "alice",
    lostReply: true,
    hold: false,
    releaseReply: () => {},
    requests: [] as string[],
    effects: new Map<string, Release>(),
    tags: 0,
  };
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname.endsWith("/settings/releases"))
      return route.fulfill({
        json: { version: 0, lock_future_releases: false },
      });
    if (url.pathname === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          sign_in_id: "00000000-0000-4000-8000-000000000001",
          csrf: "fixture-csrf",
          user: {
            issuer: "https://identity.example",
            subject: state.subject,
            name: state.subject === "alice" ? "Alice" : "Bob",
          },
        },
      });
    if (url.pathname === "/api/repos")
      return route.fulfill({
        json: {
          repositories: state.denied
            ? []
            : [
                {
                  id: state.repoId,
                  owner: "team",
                  name: "project",
                  access: "write",
                  can_admin: true,
                  archived: false,
                  archive_version: 0,
                  protection_version: 0,
                  protected_branches: [],
                  description: "Release fixture",
                },
              ],
        },
      });
    if (url.pathname.endsWith("/refs"))
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: state.head },
          unborn_head: null,
          refs: [{ name: "refs/heads/main", oid: state.head }],
          generation: 1,
        },
      });
    if (url.pathname.endsWith("/releases") && request.method() === "POST") {
      const raw = request.postData()!;
      state.requests.push(raw);
      expect(request.headers()["x-crab-repository-id"]).toBe(repoId);
      expect(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      if (state.denied)
        return route.fulfill({
          status: 403,
          json: { error: { message: "Write access required" } },
        });
      const input = JSON.parse(raw);
      let result = state.effects.get(input.request_id);
      if (!result) {
        result = {
          number: state.effects.size + 1,
          tag_name: input.tag_name,
          tag_oid: input.draft ? null : input.target_oid,
          target_oid: input.target_oid,
          title: input.title,
          body: input.body,
          draft: input.draft,
          prerelease: input.prerelease,
          version: 1,
          author: "Alice",
          created_at: 1_700_000_000_000,
          immutable: false,
          locked_at_ms: null,
          published_at: input.draft ? null : 1_700_000_000_000,
          updated_at: 1_700_000_000_000,
          assets: [],
          pending_assets: [],
        };
        state.effects.set(input.request_id, result);
        if (!input.draft) state.tags++;
      }
      if (state.hold)
        await new Promise<void>((resolve) => {
          state.releaseReply = resolve;
        });
      if (state.lostReply) {
        state.lostReply = false;
        return route.abort("failed");
      }
      return route.fulfill({ status: 201, json: result });
    }
    if (url.pathname.endsWith("/releases"))
      return route.fulfill({
        json: { items: [...state.effects.values()], next: null },
      });
    if (url.pathname.includes("/releases/tag/")) {
      const tag = decodeURIComponent(url.pathname.split("/releases/tag/")[1]);
      const result = [...state.effects.values()].find(
        (result) => result.tag_name === tag,
      );
      return route.fulfill(
        result
          ? { json: result }
          : { status: 404, json: { error: { message: "Not found" } } },
      );
    }
    return route.fulfill({
      status: 404,
      json: { error: { message: "Not found" } },
    });
  });
  return state;
}
async function fill(page: Page) {
  await page.goto("/team/project/releases/new");
  await page.getByLabel("Tag name", { exact: true }).fill("v1.0.0");
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Original release");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("Exact notes\n");
}
for (const action of ["Save draft", "Publish release"]) {
  test(`${action} manually recovers exact bytes after a lost reply and reload`, async ({
    page,
  }) => {
    const state = await fixture(page);
    await fill(page);
    await page.getByRole("button", { name: action, exact: true }).click();
    await expect(
      (await openRecovery(page, "Saved release work")).getByRole("button", {
        name: "Retry saved release submission",
      }),
    ).toBeEnabled();
    expect(state.effects.size).toBe(1);
    const saved = state.requests[0];
    state.head = next;
    // Native replay returns current metadata, not a snapshot of the create input.
    const result = [...state.effects.values()][0];
    result.title = "Edited after creation";
    result.version = 3;
    await page.reload();
    await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
      "Original release",
    );
    await expect(
      page.getByRole("button", { name: action, exact: true }),
    ).toBeDisabled();
    expect(state.requests).toHaveLength(1);
    const recovery = await openRecovery(page, "Saved release work");
    await recovery
      .getByRole("button", { name: "Retry saved release submission" })
      .click();
    await expect(recovery.getByRole("status")).toContainText("Confirmed");
    expect(state.requests).toEqual([saved, saved]);
    expect(state.effects.size).toBe(1);
    expect(state.tags).toBe(action === "Publish release" ? 1 : 0);
    expect(JSON.parse(saved).target_oid).toBe(original);
    expect(
      await page.evaluate((key) => sessionStorage.getItem(key), journalKey),
    ).toBeNull();
    expect(
      await page.evaluate((key) => sessionStorage.getItem(key), draftKey),
    ).toBeNull();
  });
}
test("unsubmitted release draft keeps its target across reload and account isolation", async ({
  page,
}) => {
  const state = await fixture(page);
  await fill(page);
  state.head = next;
  await page.reload();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "Original release",
  );
  await expect(
    page.getByText("This draft retains target", { exact: false }),
  ).toContainText(original);
  expect(state.requests).toHaveLength(0);
  state.repoId = "00000000-0000-4000-8000-000000000088";
  await page.reload();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "",
  );
  await expect(
    (await openRecovery(page, "Saved release work")).getByRole("link", {
      name: "Open saved release draft",
    }),
  ).toHaveCount(0);
  state.repoId = repoId;
  state.subject = "bob";
  await page.reload();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "",
  );
  await expect(recoveryChip(page, "Saved release work")).toHaveCount(0);
  state.subject = "alice";
  await page.reload();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "Original release",
  );
  await page
    .getByRole("button", { name: "Use current target", exact: false })
    .click();
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  await expect.poll(() => state.effects.size).toBe(1);
  expect(JSON.parse(state.requests[0]).target_oid).toBe(next);
});
test("denied route and manual retry retain the original release submission for export", async ({
  page,
}) => {
  const state = await fixture(page);
  await fill(page);
  await page
    .getByRole("button", { name: "Publish release", exact: true })
    .click();
  await expect(
    (await openRecovery(page, "Saved release work")).getByRole("button", {
      name: "Retry saved release submission",
    }),
  ).toBeEnabled();
  const saved = state.requests[0];
  state.denied = true;
  await page.reload();
  const recovery = await openRecovery(page, "Saved release work");
  await expect(
    recovery.getByRole("link", { name: "Export release draft", exact: true }),
  ).toBeVisible();
  await expect(
    recovery.getByRole("link", { name: "Open saved release draft" }),
  ).toHaveCount(0);
  await recovery
    .getByRole("button", { name: "Retry saved release submission" })
    .click();
  await expect(recovery.getByRole("alert")).toContainText(
    "Write access required",
  );
  expect(state.requests).toEqual([saved, saved]);
  await expect(
    recovery.getByRole("link", {
      name: "Export release submission",
      exact: true,
    }),
  ).toBeVisible();
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), journalKey),
  ).not.toBeNull();
  expect(state.effects.size).toBe(1);
});
test("release journal storage failure prevents HTTP and preserves copyable input", async ({
  page,
}) => {
  const state = await fixture(page);
  await fill(page);
  await page.evaluate(() => {
    const original = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith("crab.releases.submission."))
        throw new DOMException("Fixture quota", "QuotaExceededError");
      return original.call(this, key, value);
    };
  });
  await page
    .getByRole("button", { name: "Publish release", exact: true })
    .click();
  await expect(
    (await openRecovery(page, "Saved release work")).getByRole("link", {
      name: "Export release submission",
      exact: true,
    }),
  ).toBeVisible();
  expect(state.requests).toHaveLength(0);
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "Original release",
  );
});
test("late release acknowledgement preserves a newer local draft", async ({
  page,
}) => {
  const state = await fixture(page);
  state.lostReply = false;
  state.hold = true;
  await fill(page);
  await page
    .getByRole("button", { name: "Publish release", exact: true })
    .click();
  await expect.poll(() => state.effects.size).toBe(1);
  await page.evaluate((key) => {
    const newer = JSON.parse(sessionStorage.getItem(key)!);
    newer.data.title = "Newer authored draft";
    sessionStorage.setItem(key, JSON.stringify(newer));
  }, draftKey);
  state.releaseReply();
  await expect(page).toHaveURL(/releases\/tag\/v1\.0\.0$/);
  await expect(await openRecovery(page, "Saved release work")).toContainText(
    "Newer authored draft",
  );
  expect(
    await page.evaluate(
      (key) => JSON.parse(sessionStorage.getItem(key)!).data.title,
      draftKey,
    ),
  ).toBe("Newer authored draft");
});
