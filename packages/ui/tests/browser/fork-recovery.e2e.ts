import { expect, test, type Page } from "@playwright/test";
import { openRecovery, recoveryChip } from "./recovery";

const source = {
  id: "00000000-0000-4000-8000-000000000010",
  owner: "team",
  name: "upstream",
};
const repo = {
  id: "00000000-0000-4000-8000-000000000011",
  owner: "team",
  name: "fork",
  access: "write",
  fork: true,
  forked_from: source,
  protected_branches: [],
};
const main = { name: "refs/heads/main", oid: "a".repeat(40) };
const feature = { name: "refs/heads/feature", oid: "b".repeat(40) };
async function fixture(page: Page, kind: "copy" | "update") {
  const receipts = new Map<string, { body: string; repository: string }>();
  const state = {
    reset: false,
    posts: [] as { body: string; repository: string }[],
    effects: 0,
    changed: false,
    account: "alice",
    denied: false,
    hold: false,
    replied: false,
    release: () => {},
  };
  await page.addInitScript(() => {
    Object.defineProperty(window, "expiryEvents", { value: { count: 0 } });
    window.addEventListener("crab-session-expired", () => {
      const value = Reflect.get(window, "expiryEvents") as { count: number };
      value.count += 1;
    });
  });
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "csrf",
          user: {
            issuer: "fixture",
            subject: state.account,
            name: state.account,
          },
        },
      });
    if (path === "/api/repos")
      return route.fulfill({ json: { repositories: [repo] } });
    if (path.endsWith("/star"))
      return route.fulfill({ json: { count: 0, starred: false, version: 0 } });
    const sourceTip = state.changed ? "c".repeat(40) : feature.oid;
    const destinationTip = state.reset
      ? main.oid
      : state.changed
        ? "d".repeat(40)
        : state.effects
          ? feature.oid
          : main.oid;
    if (path.endsWith("/refs")) {
      const sourceRefs =
        kind === "update"
          ? [{ ...main, oid: sourceTip }, feature]
          : [main, { ...feature, oid: sourceTip }];
      const destinationRefs =
        kind === "update"
          ? [{ ...main, oid: destinationTip }]
          : [main, ...(state.effects ? [feature] : [])];
      const refs = path.includes("/upstream/") ? sourceRefs : destinationRefs;
      return route.fulfill({ json: { head: refs[0], refs } });
    }
    if (path.endsWith("/fork-sync")) {
      if (request.method() === "GET")
        return route.fulfill({
          json: {
            state: state.effects && !state.reset ? "ahead" : "behind",
            branch: main.name,
            fork_oid: destinationTip,
            upstream_oid: sourceTip,
            upstream_repository_id: source.id,
          },
        });
      state.posts.push({
        body: request.postData()!,
        repository: request.headers()["x-crab-repository-id"],
      });
      if (state.hold) {
        await new Promise<void>((resolve) => {
          state.release = resolve;
        });
        await route
          .fulfill({
            status: 401,
            json: { error: { message: "Old account expired" } },
          })
          .catch(() => {});
        state.replied = true;
        return;
      }
      if (state.denied)
        return route.fulfill({
          status: 404,
          json: { error: { message: "Original source unavailable" } },
        });
      const body = request.postDataJSON();
      const prior = receipts.get(body.request_id);
      if (prior) expect(state.posts.at(-1)).toEqual(prior);
      else {
        receipts.set(body.request_id, state.posts.at(-1)!);
        state.effects += 1;
        state.reset = false;
        if (state.effects === 1) return route.abort("failed");
      }
      return route.fulfill({
        json: { branch: body.branch, commit: body.upstream_oid },
      });
    }
    return route.fulfill({
      status: 404,
      json: { error: { message: "Unavailable" } },
    });
  });
  async function start() {
    await page.goto(`/team/fork${kind === "copy" ? "/branches" : ""}`);
    if (kind === "copy") {
      await page.getByRole("button", { name: "Copy from upstream" }).click();
      await page
        .getByRole("button", { name: "Copy feature", exact: true })
        .click();
    } else {
      await page
        .getByRole("button", { name: "Sync fork", exact: true })
        .click();
      await page
        .getByRole("button", { name: "Update branch", exact: true })
        .click();
    }
    if (!state.hold)
      await expect(
        page
          .getByRole("alert")
          .filter({ hasText: /No new changes were sent|The response was lost/ })
          .first(),
      ).toBeVisible();
  }
  return { state, start };
}

test("closing Sync fork keeps a newly opened recovery panel active", async ({
  page,
}) => {
  await page.clock.install();
  const { start } = await fixture(page, "update");
  await start();
  await page.clock.pauseAt(
    await page.evaluate(() => new Date(Date.now() + 100).toISOString()),
  );
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "Sync fork" })).toHaveCount(0);
  const recovery = await openRecovery(page, "Saved fork submission");
  const retry = recovery.getByRole("button", {
    name: "Retry saved fork submission",
  });
  await retry.focus();
  await expect(retry).toBeFocused();
  await page.clock.runFor(1);
  await expect(retry).toBeFocused();
});

for (const kind of ["copy", "update"] as const) {
  test(`lost ${kind} reply recovers exact source and bytes after reload and changed refs`, async ({
    page,
  }) => {
    const { state, start } = await fixture(page, kind);
    await start();
    await page.keyboard.press("Escape");
    const recovery = await openRecovery(page, "Saved fork submission");
    await expect(recovery.getByRole("alert")).toBeVisible();
    await expect(
      recovery.getByRole("button", {
        name: "Discard unreadable fork record",
        exact: true,
      }),
    ).toHaveCount(0);
    const original = state.posts[0];
    const body = JSON.parse(original.body);
    expect(body).toMatchObject({
      upstream_repository_id: source.id,
      upstream_oid: feature.oid,
      fork_oid: kind === "copy" ? null : main.oid,
    });
    expect(body.request_id).toMatch(/^[0-9a-f-]{36}$/);
    state.changed = true;
    await page.reload();
    expect(state.posts).toHaveLength(1);
    await openRecovery(page, "Saved fork submission");
    state.denied = true;
    await recovery
      .getByRole("button", { name: "Retry saved fork submission" })
      .click();
    await expect(recovery).toContainText("Original source unavailable");
    await expect(
      recovery.getByRole("link", { name: "Export fork submission" }),
    ).toBeVisible();
    state.denied = false;
    await recovery
      .getByRole("button", { name: "Retry saved fork submission" })
      .click();
    await expect(recoveryChip(page, "Saved fork submission")).toHaveCount(0);
    expect(state.posts).toEqual([original, original, original]);
    expect(state.effects).toBe(1);
  });
  test(`${kind} checkpoint failure prevents HTTP and cleanup failure retains export`, async ({
    page,
  }) => {
    const { state, start } = await fixture(page, kind);
    await page.addInitScript(() => {
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (key.startsWith("crab.forks.submission"))
          throw new DOMException("Denied", "SecurityError");
        return set.call(this, key, value);
      };
      Reflect.set(window, "restoreCheckpoint", () => {
        Storage.prototype.setItem = set;
      });
    });
    await start();
    await expect(
      page
        .getByRole("alert")
        .filter({ hasText: "No new changes were sent" })
        .first(),
    ).toBeVisible();
    expect(state.posts).toHaveLength(0);
    await page.evaluate(() =>
      (Reflect.get(window, "restoreCheckpoint") as () => void)(),
    );
    await page
      .getByRole("button", {
        name: kind === "copy" ? "Copy feature" : "Update branch",
        exact: true,
      })
      .click();
    await expect.poll(() => state.effects).toBe(1);
    await expect(
      page
        .getByRole("alert")
        .filter({ hasText: "The response was lost" })
        .first(),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await page.evaluate(() => {
      const remove = Storage.prototype.removeItem;
      Storage.prototype.removeItem = function (key) {
        if (key.startsWith("crab.forks.submission"))
          throw new DOMException("Denied", "SecurityError");
        return remove.call(this, key);
      };
    });
    const recovery = await openRecovery(page, "Saved fork submission");
    await recovery
      .getByRole("button", { name: "Retry saved fork submission" })
      .click();
    await expect(recovery).toContainText("The branch result was confirmed");
    await expect(
      recovery.getByRole("link", { name: "Export fork submission" }),
    ).toBeVisible();
    expect(state.effects).toBe(1);
  });
  test(`late ${kind} 401 after editor unmount cannot expire the session`, async ({
    page,
  }) => {
    const { state, start } = await fixture(page, kind);
    state.hold = true;
    await start();
    await expect.poll(() => state.posts.length).toBe(1);
    await page.evaluate(() => {
      history.pushState(null, "", "/-/repositories");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    state.release();
    await expect.poll(() => state.replied).toBe(true);
    await expect(recoveryChip(page, "Saved fork submission")).toBeVisible();
    await expect
      .poll(() =>
        page.evaluate(
          () =>
            (Reflect.get(window, "expiryEvents") as { count: number }).count,
        ),
      )
      .toBe(0);
    await expect(page).toHaveURL(/\/-\/repositories$/);
  });
  test(`late ${kind} 401 cannot expire a newly active account`, async ({
    page,
  }) => {
    const { state, start } = await fixture(page, kind);
    state.hold = true;
    await start();
    await expect.poll(() => state.posts.length).toBe(1);
    // The modal copy dialog hides the header from the accessibility tree.
    const chip = page.locator('button[aria-label="Saved fork submission"]');
    await expect(chip).toHaveCount(1);
    state.account = "bob";
    await page.evaluate(() =>
      window.dispatchEvent(new Event("crab-session-expired")),
    );
    await expect(chip).toHaveCount(0);
    state.release();
    await expect.poll(() => state.replied).toBe(true);
    expect(
      await page.evaluate(
        () => (Reflect.get(window, "expiryEvents") as { count: number }).count,
      ),
    ).toBe(1);
  });
}

for (const [name, raw] of [
  ["malformed", "{"],
  ["future", '{"format":99,"note":"Retain me"}'],
  ["empty", ""],
] as const)
  test(`${name} fork checkpoint stays exportable and requires deliberate exact discard`, async ({
    page,
  }) => {
    const { state } = await fixture(page, "copy");
    const account = JSON.stringify(["fixture", "alice"]);
    const key = `crab.forks.submission.v1:${account}`;
    await page.goto("/-/repositories");
    await page.evaluate(({ key, raw }) => sessionStorage.setItem(key, raw), {
      key,
      raw,
    });
    await page.reload();
    const recovery = await openRecovery(page, "Saved fork submission");
    await expect(
      recovery.getByRole("link", { name: "Export fork submission" }),
    ).toHaveAttribute(
      "href",
      `data:application/json;charset=utf-8,${encodeURIComponent(raw)}`,
    );
    await expect(recovery).toContainText(
      "An earlier command may already have committed",
    );
    await recovery
      .getByRole("button", {
        name: "Discard unreadable fork record",
        exact: true,
      })
      .click();
    const newer = `${raw} `;
    await page.evaluate(
      ({ key, newer }) => sessionStorage.setItem(key, newer),
      { key, newer },
    );
    await recovery
      .getByRole("button", {
        name: "Confirm discard unreadable fork record",
        exact: true,
      })
      .click();
    await expect(recovery).toContainText("The saved submission changed");
    expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
      newer,
    );
    await recovery
      .getByRole("button", { name: "Retry fork recovery storage" })
      .click();
    await expect(
      recovery.getByRole("link", { name: "Export fork submission" }),
    ).toHaveAttribute(
      "href",
      `data:application/json;charset=utf-8,${encodeURIComponent(newer)}`,
    );
    await recovery
      .getByRole("button", {
        name: "Discard unreadable fork record",
        exact: true,
      })
      .click();
    await recovery
      .getByRole("button", {
        name: "Confirm discard unreadable fork record",
        exact: true,
      })
      .click();
    await expect(recoveryChip(page, "Saved fork submission")).toHaveCount(0);
    expect(state.posts).toHaveLength(0);
  });

test("a deliberate update after a branch reset gets a fresh persisted nonce", async ({
  page,
}) => {
  const { state, start } = await fixture(page, "update");
  await start();
  await page.keyboard.press("Escape");
  const recovery = await openRecovery(page, "Saved fork submission");
  await recovery
    .getByRole("button", { name: "Retry saved fork submission" })
    .click();
  await expect(recoveryChip(page, "Saved fork submission")).toHaveCount(0);
  state.reset = true;
  await page.reload();
  await page.getByRole("button", { name: "Sync fork", exact: true }).click();
  await page
    .getByRole("button", { name: "Update branch", exact: true })
    .click();
  await expect(
    page.getByText("Branch updated.", { exact: true }),
  ).toBeVisible();
  expect(state.effects).toBe(2);
  expect(state.posts).toHaveLength(3);
  const first = JSON.parse(state.posts[0].body);
  expect(state.posts[1]).toEqual(state.posts[0]);
  const deliberate = JSON.parse(state.posts[2].body);
  expect(deliberate.request_id).not.toBe(first.request_id);
  expect(deliberate).toEqual({ ...first, request_id: deliberate.request_id });
});
