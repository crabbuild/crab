// Only run against the isolated compose.users.yaml stack.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium } from "@playwright/test";

const origin = "http://127.0.0.1:8788";
const realm = new URL(
  "../../../crates/crab-server/deploy/oidc/crab-dev-realm.json",
  import.meta.url,
);
const { users } = JSON.parse(await readFile(realm, "utf8"));
const browser = await chromium.launch();
try {
  for (const [name, access] of [
    ["alice", "write"],
    ["bob", "write"],
    ["reader", "read"],
    ["outsider", undefined],
  ]) {
    const page = await browser.newPage({ baseURL: origin });
    await page.goto("/");
    await page.getByText("Continue to sign in", { exact: true }).click();
    await page.waitForURL("http://127.0.0.1:18080/realms/crab-dev/**");
    const user = users.find((entry) => entry.username === name);
    await page.locator("#username").fill(name);
    await page.locator("#password").fill(user.credentials[0].value);
    await page.locator("#kc-login").click();
    await page.waitForURL(origin + "/");
    const session = await (await page.request.get("/api/session")).json();
    assert.equal(session.user.subject, user.id);
    const catalog = await (await page.request.get("/api/repos")).json();
    const repo = catalog.repositories.find(
      (entry) => entry.owner === "demo" && entry.name === "team",
    );
    assert.equal(repo?.access, access, name);
    const path = "/api/repos/demo/team/labels";
    if (repo) {
      assert.equal(repo.can_admin, name === "alice");
      const response = await page.request.post(path, {
        headers: {
          Origin: origin,
          "X-CSRF-Token": session.csrf,
          "X-Crab-Repository-Id": repo.id,
        },
        data: {
          request_id: crypto.randomUUID(),
          name: name + "-" + crypto.randomUUID().slice(0, 8),
          color: "0e8a16",
        },
      });
      assert.equal(response.status(), access === "write" ? 201 : 403, name);
    } else {
      assert.equal((await page.request.get(path)).status(), 404, name);
    }
    await page.close();
    console.log("Verified", name);
  }
} finally {
  await browser.close();
}
