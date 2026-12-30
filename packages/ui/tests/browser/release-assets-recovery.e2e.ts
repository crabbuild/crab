import { createHash } from "node:crypto";
import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";
import { openRecovery } from "./recovery";
import type { Release } from "@/features/releases/api";

const id = "00000000-0000-4000-8000-000000000099";
const account = JSON.stringify(["https://identity.example", "alice"]);
const journal = `crab.releases.submission.v1:${account}`;
const selected = {
  name: "artifact.bin",
  mimeType: "application/octet-stream",
  buffer: Buffer.from("alpha"),
};
async function fixture(page: Page, pending = 0) {
  await mockPullRequest(page);
  const release: Release = {
    number: 1,
    tag_name: "v1",
    tag_oid: "a".repeat(40),
    target_oid: "a".repeat(40),
    title: "Release",
    body: "Original notes",
    prerelease: false,
    draft: false,
    version: 1,
    author: "Alice",
    created_at: 1,
    immutable: false,
    locked_at_ms: null,
    published_at: 1,
    updated_at: 1,
    assets: [],
    pending_assets: Array.from({ length: pending }, (_, index) => ({
      id: `00000000-0000-4000-8000-${String(index + 1).padStart(12, "0")}`,
      name: `unfinished-${index}.bin`,
      expected_version: 1,
    })),
  };
  const state = {
    release,
    requests: [] as string[],
    effects: 0,
    cancelled: [] as string[],
    lose: true,
    denied: false,
    reused: false,
    recoveryReads: 0,
  };
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        mode: "oidc",
        authenticated: true,
        sign_in_id: "00000000-0000-4000-8000-000000000001",
        csrf: "fixture-csrf",
        user: {
          issuer: "https://identity.example",
          subject: "alice",
          name: "Alice",
        },
      },
    }),
  );
  await page.route("**/api/repos/team/project/releases**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname.endsWith("/releases/1") && request.method() === "GET") {
      state.recoveryReads++;
      expect(request.headers()["x-crab-repository-id"]).toBe(id);
      if (state.reused)
        return route.fulfill({
          status: 409,
          json: { error: { message: "Repository identity changed" } },
        });
    }
    if (state.denied)
      return route.fulfill({
        status: 403,
        json: { error: { message: "Write access required" } },
      });
    if (url.pathname.endsWith("/assets") && request.method() === "POST") {
      state.requests.push(url.search);
      const requestId = url.searchParams.get("request_id")!;
      const body = request.postDataBuffer()!;
      expect(url.searchParams.get("size")).toBe(String(body.length));
      expect(url.searchParams.get("sha256")).toBe(
        createHash("sha256").update(body).digest("hex"),
      );
      expect(request.headers()["content-type"]).toBe(selected.mimeType);
      expect(request.headers()["x-crab-repository-id"]).toBe(id);
      if (!release.assets.some((asset) => asset.id === requestId)) {
        expect(Number(url.searchParams.get("version"))).toBe(release.version);
        release.assets.push({
          id: requestId,
          name: url.searchParams.get("name")!,
          content_type: selected.mimeType,
          size: body.length,
          digest: `sha256:${url.searchParams.get("sha256")}`,
          uploader: "Alice",
          created_at: 1,
        });
        release.version++;
        state.effects++;
      }
      if (state.lose) {
        state.lose = false;
        return route.abort("failed");
      }
      return route.fulfill({ status: 200, json: release });
    }
    if (request.method() === "DELETE") {
      const requestId = url.pathname.split("/").pop()!;
      expect(request.postDataJSON()).toEqual({ version: release.version });
      state.cancelled.push(requestId);
      release.pending_assets = release.pending_assets!.filter(
        (item) => item.id !== requestId,
      );
      return route.fulfill({ json: release });
    }
    return route.fulfill({
      json: url.pathname.endsWith("/releases")
        ? { items: [release], next: null }
        : release,
    });
  });
  return state;
}
async function upload(page: Page) {
  await page.goto("/team/project/releases/edit/v1");
  await page
    .locator(".release-assets-editor input[type=file]")
    .setInputFiles(selected);
}

test("asset reply loss survives reload and checks reselected bytes before exact historical retry", async ({
  page,
}) => {
  const state = await fixture(page);
  await upload(page);
  await expect.poll(() => state.requests.length).toBe(1);
  await expect(
    (await openRecovery(page, "Saved release work")).getByRole("button", {
      name: "Cancel or remove saved asset requests",
    }),
  ).toBeVisible();
  const saved = await page.evaluate(
    (key) => sessionStorage.getItem(key),
    journal,
  );
  expect(saved).not.toMatch(/csrf|base64|blob:|lastModified/);
  state.release.version = 5;
  await page.reload();
  const recovery = await openRecovery(page, "Saved release work");
  await recovery
    .getByLabel("Reselect original release assets")
    .setInputFiles({ ...selected, buffer: Buffer.from("other") });
  await recovery
    .getByRole("button", { name: "Retry original asset uploads" })
    .click();
  await expect(
    recovery.getByRole("alert").filter({ hasText: "SHA256" }),
  ).toBeVisible();
  expect(state.requests).toHaveLength(1);
  state.denied = true;
  await recovery
    .getByLabel("Reselect original release assets")
    .setInputFiles(selected);
  await recovery
    .getByRole("button", { name: "Retry original asset uploads" })
    .click();
  await expect(recovery.getByRole("alert")).toHaveText("Write access required");
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), journal),
  ).toBe(saved);
  state.denied = false;
  await recovery
    .getByRole("button", { name: "Retry original asset uploads" })
    .click();
  await expect.poll(() => state.requests.length).toBe(2);
  expect(state.requests[1]).toBe(state.requests[0]);
  expect(state.effects).toBe(1);
  await expect
    .poll(() => page.evaluate((key) => sessionStorage.getItem(key), journal))
    .toBeNull();
  await page.reload();
  await expect(page.getByText(selected.name, { exact: true })).toBeVisible();
});

test("denied recovery storage sends no asset POST", async ({ page }) => {
  const state = await fixture(page);
  await page.addInitScript((key) => {
    const write = Storage.prototype.setItem;
    Storage.prototype.setItem = function (name, value) {
      if (name === key)
        throw new DOMException("Storage denied", "QuotaExceededError");
      return write.call(this, name, value);
    };
  }, journal);
  await upload(page);
  await expect(
    page.getByRole("alert").filter({ hasText: "could not save" }),
  ).toBeVisible();
  expect(state.requests).toHaveLength(0);
  await expect(
    (await openRecovery(page, "Saved release work")).getByRole("link", {
      name: "Export release submission",
    }),
  ).toBeVisible();
});

test("writer can discover and cancel a Pending CID after losing the local checkpoint", async ({
  page,
}) => {
  const state = await fixture(page, 96);
  state.lose = false;
  page.on("dialog", (dialog) => dialog.accept());
  await page.goto("/team/project/releases/edit/v1");
  await expect(
    page.getByRole("heading", { name: "Unfinished upload requests" }),
  ).toBeVisible();
  await page
    .getByRole("button", {
      name: "Cancel or remove unfinished-0.bin",
      exact: true,
    })
    .click();
  await expect.poll(() => state.cancelled.length).toBe(1);
  expect(state.cancelled[0]).toBe("00000000-0000-4000-8000-000000000001");
  expect(state.release.version).toBe(1);
  await page
    .locator(".release-assets-editor input[type=file]")
    .setInputFiles(selected);
  await expect.poll(() => state.effects).toBe(1);
});

test("saved asset cancellation refuses a reused route before confirmation or DELETE", async ({
  page,
}) => {
  const state = await fixture(page);
  await upload(page);
  await expect.poll(() => state.requests.length).toBe(1);
  state.reused = true;
  let confirmations = 0;
  page.on("dialog", async (dialog) => {
    confirmations++;
    await dialog.dismiss();
  });
  const recovery = await openRecovery(page, "Saved release work");
  await recovery
    .getByRole("button", {
      name: "Cancel or remove saved asset requests",
      exact: true,
    })
    .click();
  await expect(recovery).toContainText("Current release access is required");
  expect(state.recoveryReads).toBe(1);
  expect(confirmations).toBe(0);
  expect(state.cancelled).toHaveLength(0);
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), journal),
  ).not.toBeNull();
});
