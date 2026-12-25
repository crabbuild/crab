// Only run against the isolated compose.users.yaml stack.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { chromium } from "@playwright/test";

const origin = "http://127.0.0.1:8788";
const realm = new URL(
  "../../../crates/crab-server/deploy/oidc/crab-dev-realm.json",
  import.meta.url,
);
const { users } = JSON.parse(await readFile(realm, "utf8"));
const run = promisify(execFile);
const payload = randomBytes(1024 * 1024);

async function verifyGit(page, access, csrf) {
  await page.goto("/-/settings/git-access");
  await page.locator("#settings-git-token-repository").click();
  await page.getByRole("option", { name: "demo/team" }).click();
  if (access === "write") {
    await page.locator("#git-token-access").click();
    await page.getByRole("option", { name: "Write (push and clone)" }).click();
  }
  await page.getByRole("button", { name: "Generate token" }).click();
  const token = await page.locator("#settings-generated-token").inputValue();
  assert.ok(token);

  const cwd = await mkdtemp(join(tmpdir(), "crab-git-"));
  // Give Git and LFS an isolated helper. Never put a token in a URL,
  // command argument, repository config or the operator's credential store.
  const env = {
    ...process.env,
    HOME: cwd,
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_TERMINAL_PROMPT: "0",
    GIT_CONFIG_COUNT: "1",
    GIT_CONFIG_KEY_0: "credential.helper",
    GIT_CONFIG_VALUE_0:
      '!f() { if test "$1" = get; then printf "username=crab\\npassword=%s\\n" "$CRAB_TEST_TOKEN"; fi; }; f',
    CRAB_TEST_TOKEN: token,
  };
  const git = (...args) => run("git", args, { cwd, env, timeout: 60000 });
  try {
    await git("clone", origin + "/git/demo/team.git", ".");
    await git("lfs", "install", "--local");
    if (access === "write") {
      await git("lfs", "track", "*.bin");
      await writeFile(join(cwd, "sample.bin"), payload);
      await git("add", ".gitattributes", "sample.bin");
      await git(
        "-c",
        "user.name=Bob",
        "-c",
        "user.email=bob@example.invalid",
        "commit",
        "-m",
        "Test scoped Git access",
      );
      await git("push", "origin", "HEAD:main");
    } else {
      const { stdout } = await git("show", "HEAD:sample.bin");
      assert.match(stdout, /^version https:\/\/git-lfs.github.com\/spec\/v1\n/);
      await git("lfs", "pull");
      assert.ok(payload.equals(await readFile(join(cwd, "sample.bin"))));
      await assert.rejects(
        git("push", "origin", "HEAD:refs/heads/reader-test"),
        { code: 128 },
      );
    }
    await git("ls-remote", "origin");
    if (access === "write") {
      await page.getByRole("button", { name: "Revoke tokens" }).click();
      await page
        .getByText("Tokens from this sign-in have been revoked.")
        .waitFor();
      await assert.rejects(git("ls-remote", "origin"), { code: 128 });
    }
    const logout = await page.request.post("/auth/logout", {
      headers: { Origin: origin, "X-CSRF-Token": csrf },
    });
    assert.equal(logout.status(), 204);
    await assert.rejects(git("ls-remote", "origin"), { code: 128 });
  } finally {
    await rm(cwd, { recursive: true, force: true });
  }
}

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
      if (name === "bob" || name === "reader") {
        await verifyGit(page, access, session.csrf);
      }
    } else {
      assert.equal((await page.request.get(path)).status(), 404, name);
    }
    await page.close();
    console.log("Verified", name);
  }
} finally {
  await browser.close();
}
