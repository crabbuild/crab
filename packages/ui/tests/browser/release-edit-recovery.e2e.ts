import { expect, test, type Page } from "@playwright/test";
import type { Release } from "@/features/releases/api";
import { openRecovery } from "./recovery";
const id = "00000000-0000-4000-8000-000000000099";
const account = JSON.stringify(["https://identity.example", "alice"]);
const draftKey = `crab.releases.draft.v1:${encodeURIComponent(account)}:${id}:edit:1`;
const journalKey = `crab.releases.submission.v1:${account}`;
async function fixture(page: Page, lock = false) {
  let policyVersion = 3;
  const state = {
    denied: false,
    readonly: false,
    lost: false,
    hold: false,
    respond: () => {},
    requests: [] as string[],
    release: {
      number: 1,
      tag_name: "v1",
      target_oid: "a".repeat(40),
      tag_oid: null,
      title: "Original",
      body: "Original notes",
      draft: true,
      prerelease: false,
      version: 1,
      author: "Alice",
      created_at: 1,
      immutable: false,
      locked_at_ms: null,
      published_at: null,
      updated_at: 1,
      assets: [],
      pending_assets: [],
    } as Release,
  };
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path.endsWith("/settings/releases")) {
      if (request.method() === "PUT") {
        const body = request.postDataJSON();
        expect(body.expected_version).toBe(policyVersion);
        expect(body.request_id).toMatch(/^[a-f0-9-]{36}$/);
        lock = body.lock_future_releases;
        policyVersion++;
      }
      return route.fulfill({
        json: { version: policyVersion, lock_future_releases: lock },
      });
    }
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "csrf",
          sign_in_id: "00000000-0000-4000-8000-000000000001",
          user: {
            issuer: "https://identity.example",
            subject: "alice",
            name: "Alice",
          },
        },
      });
    if (path === "/api/repos")
      return route.fulfill({
        json: {
          repositories: state.denied
            ? []
            : [
                {
                  id,
                  owner: "team",
                  name: "project",
                  access: state.readonly ? "read" : "write",
                  can_admin: true,
                  archived: false,
                  archive_version: 0,
                  protection_version: 0,
                  protected_branches: [],
                },
              ],
        },
      });
    if (path.endsWith("/refs"))
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: "a".repeat(40) },
          refs: [{ name: "refs/heads/main", oid: "a".repeat(40) }],
          generation: 1,
          unborn_head: null,
        },
      });
    if (path.endsWith("/releases/1") && request.method() === "PATCH") {
      state.requests.push(request.postData()!);
      const body = request.postDataJSON();
      expect(body.version).toBe(state.release.version);
      state.release = {
        ...state.release,
        ...body,
        immutable: lock && !body.draft,
        locked_at_ms: lock && !body.draft ? 3 : null,
        version: state.release.version + 1,
      };
      const result = { ...state.release };
      if (state.hold)
        await new Promise<void>((resolve) => {
          state.respond = resolve;
        });
      if (state.lost) return route.abort("failed");
      return route.fulfill({ json: result });
    }
    if (path.includes("/releases/tag/") || path.endsWith("/releases/1"))
      return route.fulfill(
        state.denied
          ? { status: 403, json: { error: { message: "Read denied" } } }
          : { json: state.release },
      );
    if (path.endsWith("/releases"))
      return route.fulfill({ json: { items: [state.release], next: null } });
    return route.fulfill({
      status: 404,
      json: { error: { message: "Not found" } },
    });
  });
  page.on("dialog", (dialog) =>
    dialog.type() === "beforeunload" ? dialog.accept() : dialog.dismiss(),
  );
  await page.goto("/team/project/releases/edit/v1");
  return state;
}
test("unsent edit reloads exactly and stays exportable after access loss", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.getByLabel("Release title", { exact: true }).fill("My proposal");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("Retained text\n");
  await page.reload();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "My proposal",
  );
  expect(state.requests).toHaveLength(0);
  state.denied = true;
  await page.reload();
  const recovery = await openRecovery(page, "Saved release work");
  await expect(
    recovery.getByRole("link", { name: "Export release draft", exact: true }),
  ).toHaveAttribute("href", /My%20proposal/);
  expect(state.requests).toHaveLength(0);
});
test("stale unsent version never becomes a fresh positive CAS", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.getByLabel("Release title", { exact: true }).fill("Old proposal");
  state.release = { ...state.release, version: 2, title: "Other writer" };
  await page.reload();
  await expect(
    page.getByText("The saved edit targets an older release version.", {
      exact: false,
    }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Save draft", exact: true }),
  ).toBeDisabled();
  expect(
    JSON.parse(
      (await page.evaluate((key) => sessionStorage.getItem(key), draftKey))!,
    ).data.version,
  ).toBe(1);
  expect(state.requests).toHaveLength(0);
});
test("storage denial prevents PATCH and preserves visible input", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.evaluate(() => {
    Storage.prototype.setItem = () => {
      throw new DOMException("Denied", "SecurityError");
    };
  });
  await page.getByLabel("Release title", { exact: true }).fill("Keep me");
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "Keep me",
  );
  expect(state.requests).toHaveLength(0);
});
test("lost committed PATCH stays original across reload and current-state comparison", async ({
  page,
}) => {
  const state = await fixture(page);
  state.lost = true;
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Committed proposal");
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  const recovery = await openRecovery(page, "Saved release work");
  await expect(
    recovery.getByRole("button", {
      name: "Compare current release",
      exact: true,
    }),
  ).toBeEnabled();
  const raw = await page.evaluate(
    (key) => sessionStorage.getItem(key),
    journalKey,
  );
  await page.reload();
  await openRecovery(page, "Saved release work");
  await recovery
    .getByRole("button", { name: "Compare current release", exact: true })
    .click();
  await expect(recovery.getByRole("status")).toContainText(
    "This read cannot confirm the outcome",
  );
  await expect(recovery.getByRole("button", { name: /Retry/ })).toHaveCount(0);
  expect(state.requests).toHaveLength(1);
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), journalKey),
  ).toBe(raw);
  state.denied = true;
  await page.reload();
  await openRecovery(page, "Saved release work");
  await expect(
    recovery.getByRole("link", {
      name: "Export release submission",
      exact: true,
    }),
  ).toBeVisible();
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), journalKey),
  ).toBe(raw);
});
test("direct success clears only the matching original draft bytes", async ({
  page,
}) => {
  const state = await fixture(page);
  state.hold = true;
  await page.getByLabel("Release title", { exact: true }).fill("Acknowledged");
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  await expect.poll(() => state.requests.length).toBe(1);
  await page.evaluate((key) => {
    const value = JSON.parse(sessionStorage.getItem(key)!);
    value.data.title = "Newer raw text";
    sessionStorage.setItem(key, JSON.stringify(value));
  }, draftKey);
  state.respond();
  await expect(page).toHaveURL(/releases\/tag\/v1$/);
  expect(
    JSON.parse(
      (await page.evaluate((key) => sessionStorage.getItem(key), draftKey))!,
    ).data.title,
  ).toBe("Newer raw text");
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), journalKey),
  ).toBeNull();
});

test("late direct success cannot erase a replaced journal raw record", async ({
  page,
}) => {
  const state = await fixture(page);
  state.hold = true;
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Original PATCH");
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  await expect.poll(() => state.requests.length).toBe(1);
  const replacement = await page.evaluate((key) => {
    const raw = sessionStorage.getItem(key)! + "\n";
    sessionStorage.setItem(key, raw);
    return raw;
  }, journalKey);
  state.respond();
  await expect(await openRecovery(page, "Saved release work")).toContainText(
    "saved submission changed",
  );
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), journalKey),
  ).toBe(replacement);
  expect(state.requests).toHaveLength(1);
});

test("a mounted editor cannot replace newer raw text by typing or submitting", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.getByLabel("Release title", { exact: true }).fill("First text");
  const newer = await page.evaluate((key) => {
    const record = JSON.parse(sessionStorage.getItem(key)!);
    record.data.title = "Newer other editor";
    const raw = JSON.stringify(record);
    sessionStorage.setItem(key, raw);
    return raw;
  }, draftKey);
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Unsaved stale editor");
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  expect(state.requests).toHaveLength(0);
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), draftKey),
  ).toBe(newer);
  const recovery = await openRecovery(page, "Saved release work");
  await expect(
    recovery.getByRole("link", { name: "Export release draft", exact: true }),
  ).toHaveCount(2);
  await expect(recovery).toContainText("Unsaved stale editor");
});
test("failed edit autosave remains root-exportable after Write access is lost", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.evaluate(() => {
    Storage.prototype.setItem = () => {
      throw new DOMException("Denied", "QuotaExceededError");
    };
  });
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Only in memory");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("Latest unsaved notes");
  state.readonly = true;
  // Client-side navigation preserves the recovery owner while repository reads
  // are remounted and return the actual downgraded permission fixture.
  await page.evaluate(() => {
    history.pushState(null, "", "/");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  await expect(page.getByLabel("Release title", { exact: true })).toHaveCount(
    0,
  );
  await page.evaluate(() => {
    history.pushState(null, "", "/team/project/releases/edit/v1");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  await expect(
    page.getByText(
      "Write access to an active repository is required to edit a release.",
    ),
  ).toBeVisible();
  const recovery = await openRecovery(page, "Saved release work");
  await expect(recovery.getByRole("status")).toContainText("Not saved");
  const href = await recovery
    .getByRole("link", { name: "Export release draft", exact: true })
    .getAttribute("href");
  const saved = JSON.parse(decodeURIComponent(href!.split(",")[1]));
  expect(saved.data).toEqual({
    version: 1,
    title: "Only in memory",
    body: "Latest unsaved notes",
    prerelease: false,
    draft: true,
  });
  expect(state.requests).toHaveLength(0);
});

test("clearing the old durable baseline retains newer unsaved text for an exact fresh save", async ({
  page,
}) => {
  const state = await fixture(page);
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Durable original");
  await page.evaluate((key) => {
    const write = Storage.prototype.setItem;
    let denied = true;
    window.addEventListener(
      "allow-release-test-storage",
      () => {
        denied = false;
      },
      { once: true },
    );
    Storage.prototype.setItem = function (name, value) {
      if (denied && name === key)
        throw new DOMException("Denied", "QuotaExceededError");
      return write.call(this, name, value);
    };
  }, draftKey);
  await page
    .getByLabel("Release title", { exact: true })
    .fill("Newer unsaved text");
  const recovery = await openRecovery(page, "Saved release work");
  await expect(
    recovery.getByRole("link", { name: "Export release draft", exact: true }),
  ).toHaveCount(2);
  await recovery
    .getByRole("button", { name: "Discard release draft", exact: true })
    .first()
    .click();
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), draftKey),
  ).toBeNull();
  await expect(page.getByLabel("Release title", { exact: true })).toHaveValue(
    "Newer unsaved text",
  );
  await page.evaluate(() =>
    window.dispatchEvent(new Event("allow-release-test-storage")),
  );
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Save draft", exact: true }).click();
  await expect(page).toHaveURL(/releases\/tag\/v1$/);
  expect(state.requests).toHaveLength(1);
  expect(JSON.parse(state.requests[0]).title).toBe("Newer unsaved text");
  // The confirmed save keeps the panel; only the draft rows are gone.
  await openRecovery(page, "Saved release work");
  await expect(recovery.getByRole("status")).toContainText("Confirmed");
  await expect(
    recovery.getByRole("link", { name: "Export release draft", exact: true }),
  ).toHaveCount(0);
});

test("administrators can change the policy for future publications", async ({
  page,
}) => {
  await fixture(page);
  await page.goto("/team/project/settings");
  await page.getByRole("button", { name: "Lock future releases" }).click();
  await expect(
    page.getByText("Future releases will lock on publication."),
  ).toBeVisible();
  await page.reload();
  await page
    .getByRole("button", { name: "Allow edits to future releases" })
    .click();
  await expect(
    page.getByText("Future releases will remain editable."),
  ).toBeVisible();
});

test("publishing a locked draft sends the reviewed policy and removes edit controls", async ({
  page,
}) => {
  const state = await fixture(page, true);
  await expect(page.getByText(/Publishing permanently locks/)).toBeVisible();
  await page.getByRole("button", { name: "Publish and lock release" }).click();
  await expect(page.getByText("Immutable", { exact: true })).toBeVisible();
  expect(JSON.parse(state.requests[0])).toMatchObject({
    draft: false,
    policy_version: 3,
  });
  await expect(page.getByRole("button", { name: "Edit Original" })).toHaveCount(
    0,
  );
  await expect(
    page.getByRole("button", { name: "Delete Original" }),
  ).toHaveCount(0);
  await page.goto("/team/project/releases/edit/v1");
  await expect(page.getByText(/This release is immutable/)).toBeVisible();
});
