import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buffer } from "node:stream/consumers";
import { promisify } from "node:util";
import { qualifyClient } from "./package-clients.mjs";
import { chromium, expect } from "@playwright/test";

const [, , baseURL, owner] = process.argv;
const origin = new URL(baseURL);
assert.equal(origin.protocol, "http:");
assert(["127.0.0.1", "localhost"].includes(origin.hostname));
assert.match(owner, /^eng-[0-9a-f]{32}$/);
const home = `/${owner}?tab=packages`;

async function publishAndInstall(slug, token) {
  const root = await mkdtemp(join(tmpdir(), "crab-npm-"));
  const registry = new URL(`/pkg/${owner}/${slug}/npm/`, origin);
  const name = `@${owner}/widget`;
  const source = "module.exports = 42;\n";
  try {
    const publisher = join(root, "publisher");
    const consumer = join(root, "consumer");
    await mkdir(publisher);
    await mkdir(consumer);
    await writeFile(
      join(publisher, "package.json"),
      JSON.stringify({ name, version: "1.0.0" }),
    );
    await writeFile(join(publisher, "index.js"), source);
    await writeFile(join(consumer, "package.json"), "{}");
    await writeFile(
      join(root, ".npmrc"),
      `//${registry.host}${registry.pathname}:_authToken=\${CRAB_PKG_TOKEN}\n`,
    );
    // Separate caches ensure the install must fetch the bytes from Crab.
    const npm = (cwd, ...args) =>
      promisify(execFile)(
        "npm",
        [
          ...args,
          "--ignore-scripts",
          "--no-audit",
          "--no-fund",
          "--fetch-retries=0",
          "--registry",
          registry.href,
          "--cache",
          join(root, cwd === publisher ? "push" : args[0]),
        ],
        {
          cwd,
          env: {
            PATH: process.env.PATH,
            HOME: root,
            CRAB_PKG_TOKEN: token,
            npm_config_update_notifier: "false",
          },
        },
      );
    await npm(publisher, "publish");
    await npm(publisher, "dist-tag", "add", `${name}@1.0.0`, "tested");
    await npm(consumer, "install", `${name}@tested`);
    const lock = await readFile(join(consumer, "package-lock.json"));
    await npm(consumer, "ci");
    assert.deepEqual(await readFile(join(consumer, "package-lock.json")), lock);
    assert.equal(
      await readFile(join(consumer, "node_modules", name, "index.js"), "utf8"),
      source,
    );
    await npm(publisher, "deprecate", `${name}@1.0.0`, "Use another release");
    const message = await npm(
      consumer,
      "view",
      `${name}@1.0.0`,
      "deprecated",
      "--json",
    );
    assert.equal(JSON.parse(message.stdout), "Use another release");
    await writeFile(
      join(publisher, "package.json"),
      JSON.stringify({ name: "unscoped-widget", version: "1.0.0" }),
    );
    await npm(publisher, "publish");
    await npm(consumer, "install", "unscoped-widget@1.0.0");
    assert.equal(
      await readFile(
        join(consumer, "node_modules", "unscoped-widget", "index.js"),
        "utf8",
      ),
      source,
    );
    console.log(
      "npm index.js",
      createHash("sha256").update(source).digest("hex"),
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

async function pushImage(slug, token) {
  const repo = `${owner}/${slug}/team/app`;
  const url = new URL("/v2/token", origin);
  url.searchParams.set("scope", `repository:${repo}:pull,push`);
  const credentials = Buffer.from(`crab:${token}`).toString("base64");
  const auth = await fetch(url, {
    headers: { Authorization: `Basic ${credentials}` },
    redirect: "error",
  });
  assert.equal(auth.status, 200);
  const headers = { Authorization: `Bearer ${(await auth.json()).token}` };
  const base = new URL(`/v2/${repo}/`, origin);
  const layer = Buffer.alloc(1024);
  const digest = (bytes) =>
    "sha256:" + createHash("sha256").update(bytes).digest("hex");
  const config = Buffer.from(
    JSON.stringify({
      architecture: "amd64",
      os: "linux",
      rootfs: { type: "layers", diff_ids: [digest(layer)] },
    }),
  );
  async function blob(mediaType, body) {
    const hash = digest(body);
    const response = await fetch(
      new URL(`blobs/uploads/?digest=${hash}`, base),
      {
        method: "POST",
        headers,
        body,
        redirect: "error",
      },
    );
    assert.equal(response.status, 201);
    return { mediaType, digest: hash, size: body.length };
  }
  const manifest = {
    schemaVersion: 2,
    mediaType: "application/vnd.oci.image.manifest.v1+json",
    config: await blob("application/vnd.oci.image.config.v1+json", config),
    layers: [await blob("application/vnd.oci.image.layer.v1.tar", layer)],
  };
  const pushed = await fetch(new URL("manifests/v1", base), {
    method: "PUT",
    headers: { ...headers, "Content-Type": manifest.mediaType },
    body: JSON.stringify(manifest),
    redirect: "error",
  });
  assert.equal(pushed.status, 201);
  const pulled = await fetch(new URL(`blobs/${digest(layer)}`, base), {
    headers,
    redirect: "error",
  });
  assert.equal(pulled.status, 200);
  assert.deepEqual(Buffer.from(await pulled.arrayBuffer()), layer);
}

const browser = await chromium.launch();
try {
  const page = await browser.newPage({ baseURL });
  page.setDefaultTimeout(15_000);
  const dialog = page.getByRole("dialog");
  const button = (name, scope = page) =>
    scope.getByRole("button", { name, exact: true });
  const link = page.getByRole("link", { name: "Download", exact: true });
  async function upload(name, version, filename, bytes) {
    await button("Upload Artifact").click();
    await dialog.getByLabel(/Package name|Maven coordinate/).fill(name);
    await dialog.getByLabel("Version", { exact: true }).fill(version);
    await dialog.locator('input[type="file"]').setInputFiles({
      name: filename,
      mimeType: "application/octet-stream",
      buffer: bytes,
    });
    await button("Upload Artifact", dialog).click();
    await expect(link).toBeVisible();
    const path = await link.getAttribute("href");
    assert(path?.startsWith("/api/package-registries/"));
    const pending = page.waitForEvent("download");
    await link.click();
    const download = await pending;
    assert.equal(download.suggestedFilename(), filename);
    assert.deepEqual(await buffer(await download.createReadStream()), bytes);
    console.log(
      "browser",
      filename,
      createHash("sha256").update(bytes).digest("hex"),
    );

    return path;
  }

  await page.goto(`/auth/login?return_to=${encodeURIComponent(home)}`);
  await expect(button("New registry")).toBeVisible();

  const failures = [];
  for (const label of [
    "OCI",
    "PyPI",
    "npm",
    "Cargo",
    "Maven",
    "NuGet",
    "RubyGems",
    "Generic",
  ]) {
    await button("New registry").click();
    await button(label, dialog).click();
    const slug = await dialog.getByLabel("Registry slug").inputValue();
    const display = `Team ${label}`;
    await dialog.getByLabel("Display name").fill(display);
    await button("Create Registry", dialog).click();
    await expect(
      page.getByRole("heading", { name: display, exact: true }),
    ).toBeVisible();
    await page.reload();
    await expect(
      page.getByRole("heading", { name: display, exact: true }),
    ).toBeVisible();
    await button("CLI & CI Setup").click();
    await expect(dialog).toContainText(`/${owner}/${slug}`);
    await button("Close", dialog).click();
    if (label !== "Generic") {
      const registry = page.url();
      await button("Access Tokens").click();
      await page.getByLabel("Token name").fill(`${label} publisher`);
      await page
        .getByRole("button", {
          name: label === "OCI" ? /^Admin admin/ : /^Write write/,
        })
        .click();
      await button("Create Package Token").click();
      const token = await page.getByLabel("New token secret").inputValue();
      if (label === "npm") {
        await publishAndInstall(slug, token);
        await page.goto(registry);
        await expect(
          page.getByText(`@${owner}/widget`, { exact: true }).first(),
        ).toBeVisible();
      } else {
        try {
          await qualifyClient(label, origin, owner, slug, token);
        } catch (error) {
          failures.push(error);
        }
        await page.goto(registry);
      }
      if (label === "OCI") {
        await pushImage(slug, token);
        await page.goto(registry);
        await button("team/app").click();
        await expect(
          page.getByRole("tab", { name: /Layers & History \(1\)/ }),
        ).toBeVisible();
      }
    }
    if (label === "Maven") {
      await upload(
        "build.crab:widget",
        "1.0.0",
        "widget-1.0.0.pom",
        Buffer.from(
          "<project><modelVersion>4.0.0</modelVersion><groupId>build.crab</groupId><artifactId>widget</artifactId><version>1.0.0</version></project>",
        ),
      );
    }
    if (label !== "Generic") await page.goto(home);
  }

  const bytes = Buffer.from([0, 1, 2, 255, 35, 42, 10]);
  const filename = "release #1.bin";
  const path = await upload("tool", "1.0.0+test", filename, bytes);

  await page.getByRole("tab", { name: /Versions & Tags/ }).click();
  const remove = button("Delete version 1.0.0+test");
  await remove.click();
  await button("Cancel", dialog).click();
  assert.equal((await page.request.head(path)).status(), 200);
  await remove.click();
  await button("Delete version", dialog).click();
  await expect(dialog).toBeHidden();
  assert.equal((await page.request.get(path)).status(), 404);
  await button("Recently deleted").click();
  await page.reload();
  await button("Restore").click();
  await button("Restore version", dialog).click();
  await expect(link).toBeVisible();
  assert.deepEqual(await (await page.request.get(path)).body(), bytes);

  await button("Settings & Policy").click();
  const pause = page.getByLabel("Pause content writes");
  const strict = page.getByLabel("Require short-lived registry tokens");
  const quota = page.getByLabel("Storage quota in bytes");
  await strict.check();
  await quota.fill(String(bytes.length + 4));
  await pause.check();
  await button("Save Policy").click();
  const paused = page.getByText("Writes paused", { exact: true });
  await expect(paused).toBeVisible();
  await page.reload();
  await expect(pause).toBeChecked();
  await expect(strict).toBeChecked();
  await expect(quota).toHaveValue(String(bytes.length + 4));
  assert.deepEqual(await (await page.request.get(path)).body(), bytes);
  await pause.uncheck();
  await button("Save Policy").click();
  await expect(paused).toBeHidden();

  await button("Access Tokens").click();
  await page.getByLabel("Token name").fill("Release reader");
  await button("Create Package Token").click();
  const secret = page.getByLabel("New token secret");
  await expect(secret).toHaveAttribute("type", "password");
  const token = await secret.inputValue();
  const file = new URL(
    `/pkg/${owner}/releases/generic/tool/1.0.0%2Btest/release%20%231.bin`,
    origin,
  );
  const read = () =>
    fetch(file, {
      headers: { Authorization: `Bearer ${token}` },
      redirect: "error",
    });
  const denied = await fetch(file, {
    method: "PUT",
    headers: { Authorization: `Bearer ${token}` },
    body: "replacement",
    redirect: "error",
  });
  assert.equal(denied.status, 403);
  const response = await read();
  assert.equal(response.status, 200);
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), bytes);
  await button("Revoke").click();
  await button("Revoke token", dialog).click();
  await expect(page.getByText("Revoked", { exact: true })).toBeVisible();
  await expect(secret).toHaveCount(0);
  assert.equal((await read()).status, 401);
  await page.getByLabel("Token name").fill("Release publisher");
  await page.getByRole("button", { name: /^Write write/ }).click();
  await expect(button("15 minutes")).toHaveAttribute("aria-pressed", "true");
  await expect(button("90 days")).toHaveCount(0);
  await button("Create Package Token").click();
  const writer = await secret.inputValue();
  const publish = (version, body) =>
    fetch(
      new URL(`/pkg/${owner}/releases/generic/tool/${version}/file`, origin),
      {
        method: "PUT",
        headers: { Authorization: `Bearer ${writer}` },
        body,
        redirect: "error",
      },
    );
  const results = await Promise.all([publish(2, "left"), publish(3, "next")]);
  assert.deepEqual(results.map((reply) => reply.status).sort(), [201, 403]);
  const firstWon = results[0].status === 201;
  const reuse = await publish(firstWon ? 3 : 2, firstWon ? "left" : "next");
  assert.equal(reuse.status, 201);
  if (failures.length)
    throw new AggregateError(failures, "Registry clients failed");
} finally {
  await browser.close();
}
