// Run through run_serverless_git_rustfs.py --web-login, in an isolated HOME.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { setTimeout as delay } from "node:timers/promises";

const { chromium } = createRequire(new URL("../../../packages/ui/package.json", import.meta.url))("playwright");
const origin = process.argv[2];
const host = new URL(origin).host;
const tokens = "/api/personal-access-tokens";
const devicePage = origin + "/-/login/device";

// Capture the OS handoff so the test opens only its isolated browser.
const opener = process.platform === "darwin" ? "open" : "xdg-open";
writeFileSync(opener, '#!/bin/sh\nprintf "%s" "$1" > opened\n', { mode: 0o700 });
process.env.PATH = process.cwd() + ":" + process.env.PATH;

function run(args, fail = false) {
  const result = spawnSync(args[0], args.slice(1), { encoding: "utf8", timeout: 120000 });
  assert(result.status !== null && (result.status !== 0) === fail, args.join(" "));
  return result.stdout;
}

const browser = await chromium.launch();
try {
  const alice = await browser.newContext({ ignoreHTTPSErrors: true });
  const bob = await browser.newContext({ ignoreHTTPSErrors: true, extraHTTPHeaders: { "X-Test-Actor": "bob" } });

  async function api(context, path, method = "GET", data) {
    const headers = {};
    if (method !== "GET") {
      headers.Origin = origin;
      headers["X-CSRF-Token"] = (await api(context, "/api/session")).csrf;
    }
    const response = await context.request.fetch(origin + path, { method, headers, data });
    assert(response.ok(), method + " " + path + " " + response.status());
    return (await response.body()).length ? response.json() : null;
  }

  async function login(context, approve, enroll) {
    const page = await context.newPage();
    const actor = context === alice ? "alice" : "bob";
    const args = ["auth", "login", "--hostname", host, "--web", "--json"];
    if (!approve) args.push("--headless");
    const cli = spawn("crab", args, { stdio: ["ignore", "pipe", "pipe"] });
    const closed = once(cli, "close");
    let stdout = "", stderr = "";
    cli.stdout.on("data", chunk => stdout += chunk);
    cli.stderr.on("data", chunk => stderr += chunk);
    try {
      const deadline = Date.now() + 30000;
      while (!stderr.includes("enter code ") || (approve && !existsSync("opened"))) {
        assert(cli.exitCode === null && Date.now() < deadline, "Waiting for device instructions");
        await delay(100);
      }
      const code = stderr.match(/enter code ([A-Z0-9]{5}-[A-Z0-9]{5})/)?.[1];
      assert(code && stderr.includes(devicePage));
      assert.equal(existsSync("opened"), approve);
      if (approve) {
        assert(readFileSync("opened", "utf8") === devicePage);
        unlinkSync("opened");
      }
      await page.goto(devicePage);
      if (enroll) {
        await page.getByRole("link", { name: "Sign in to Crab" }).click();
        await page.getByLabel("Code from your terminal").waitFor();
        await api(context, "/api/profile", "POST", { request_id: randomUUID(), handle: actor, name: actor });
      }
      await page.getByLabel("Code from your terminal").fill(code);
      await page.getByRole("button", { name: "Review access" }).click();
      await page.getByText("repo · read:org").waitFor();
      // Pause the terminal across an actual process restart to force redemption
      // against the persisted decision and a cold session cache.
      const restart = approve && context === alice;
      if (restart) cli.kill("SIGSTOP");
      await page.getByRole("button", { name: approve ? "Approve sign-in" : "Deny" }).click();
      await page.getByText(approve ? /Approved\. Return/ : /Access denied/).waitFor();
      if (restart) {
        console.log("Restarting Crab Server after approval");
        writeFileSync("approved", "");
        while (!existsSync("restarted")) await delay(100);
        cli.kill("SIGCONT");
      }
      const [status] = await closed;
      assert(!stdout.includes(code) && !/crab_pat_|[a-f0-9]{64}/.test(stdout + stderr));
      const result = JSON.parse(stdout);
      if (approve) assert(status === 0 && result.data.login === actor);
      else assert(status !== 0 && JSON.stringify(result.error).includes("denied"));
    } finally {
      if (cli.exitCode === null) cli.kill("SIGKILL");
      await page.close();
    }
  }

  console.log("Denying a headless login");
  await login(alice, false, true);
  run(["crab", "auth", "status"], true);
  assert.equal((await api(alice, tokens)).items?.length ?? 0, 0);
  console.log("Approving browser login and pushing a private repository");
  await login(alice, true, false);
  assert.equal(JSON.parse(run(["crab", "api", "user"])).login, "alice");
  run(["crab", "auth", "setup-git"]);
  run(["crab", "repo", "create", "demo", "--private", "--clone"]);
  writeFileSync("demo/sample", "browser login\n");
  for (const args of [["add", "sample"], ["commit", "-m", "Sample"], ["branch", "-M", "main"], ["push", "origin", "main"]]) {
    run(["git", "-C", "demo", ...args]);
  }
  run(["crab", "repo", "clone", "alice/demo", "reader"]);
  assert.equal(readFileSync("reader/sample", "utf8"), "browser login\n");
  console.log("Switching accounts and checking Git and API identity");
  await login(bob, true, true);
  assert.equal(JSON.parse(run(["crab", "api", "user"])).login, "bob");
  run(["git", "-C", "demo", "ls-remote", "origin"], true);
  run(["crab", "auth", "switch", "--hostname", host, "--user", "alice"]);
  assert.equal(JSON.parse(run(["crab", "api", "user"])).login, "alice");
  run(["git", "-C", "demo", "ls-remote", "origin"]);

  console.log("Revoking the CLI token and checking API and Git rejection");
  const inventory = (await api(alice, tokens)).items;
  assert(inventory.length === 1 && inventory[0].name.startsWith("Crab CLI "));
  await api(alice, tokens + "/" + inventory[0].id, "DELETE", {});
  run(["crab", "auth", "status"], true);
  run(["crab", "api", "user"], true);
  run(["git", "-C", "demo", "ls-remote", "origin"], true);
} finally {
  await browser.close();
}
