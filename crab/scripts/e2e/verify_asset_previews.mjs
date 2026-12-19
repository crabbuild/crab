#!/usr/bin/env node
// Exercise the embedded UI, Git and stored-content endpoints without browser routing.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename, extname } from "node:path";

const { chromium } = createRequire(new URL("../../../packages/ui/package.json", import.meta.url))(
  "@playwright/test",
);
const scan = process.argv[2] === "--scan";
const urls = process.argv.slice(scan ? 3 : 2).map((value) => new URL(value));
assert(urls.length, "Pass local Crab Server blob URLs for stored assets.");
for (const url of urls) {
  assert(["localhost", "127.0.0.1", "[::1]"].includes(url.hostname));
  assert.equal(url.origin, urls[0].origin);
  assert.match(url.pathname, /^\/[^/]+\/[^/]+\/blob\//);
}

async function check(context, url) {
  const page = await context.newPage();
  const extension = extname(url.pathname).toLowerCase();
  const cad = [".step", ".stp", ".iges", ".igs", ".ifc"].includes(extension);
  const model = cad || [".glb", ".gltf", ".obj", ".stl"].includes(extension);
  const media = [".mp4", ".mov", ".flac", ".wav"].includes(extension);
  const texture = [".tif", ".tiff", ".hdr", ".exr", ".ktx2", ".dds", ".tga"].includes(extension);
  const layered = [".psd", ".psb", ".ai"].includes(extension);
  const inventory = [
    ".fbx",
    ".blend",
    ".usda",
    ".usdc",
    ".usd",
    ".usdz",
    ".uasset",
    ".umap",
    ".prefab",
  ].includes(extension);
  assert(model || media || texture || inventory || layered, `Unsupported fixture: ${extension}`);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const reads = [];
  page.on("request", (request) => {
    const address = new URL(request.url());
    if (/\/(crab-content|lfs-content|blob)$/.test(address.pathname)) reads.push(request);
  });
  try {
    const metadata = page.waitForResponse((response) => {
      const address = new URL(response.url());
      return address.pathname.endsWith("/file-preview") && response.status() === 200;
    });
    await page.goto(url.href, { waitUntil: "domcontentloaded" });
    const { classification, commit, stored_size: size } = await (await metadata).json();
    assert(["LfsPointer", "CrabPointer"].includes(classification), "Expected a stored asset");
    const button = page.getByRole("button", { name: "Preview", exact: true });
    await button.waitFor();
    assert.equal(reads.length, 0, "Opening a pointer must not request content");
    const start = performance.now();
    await button.click();
    const pointsOnly = cad && size > (extension === ".ifc" ? 96 : 40) * 1024 ** 2;
    if (pointsOnly) {
      const points = page.getByRole("button", { name: "Preview points · read 4 MiB" });
      await points.waitFor();
      assert.equal(reads.length, 0, "Oversized CAD requires explicit sampling");
      await points.click();
    }
    const panel = page.locator(
      model ? ".model-viewer" : media ? ".media-player" : ".media-preview",
    );
    if (layered) {
      if (extension !== ".ai") await page.getByRole("button", { name: /Inspect layers/ }).click();
      await page.locator(".asset-layers").waitFor();
    } else if (inventory) await page.locator(".asset-entry").first().waitFor();
    else if (model) {
      const failure = page.locator(".file-preview-notice.error");
      await panel.getByRole("button", { name: "Fit", exact: true }).or(failure).waitFor();
      if (await failure.isVisible()) throw new Error(await failure.innerText());
    } else if (media)
      await page.waitForFunction(() =>
        Number.isFinite(document.querySelector(".media-player :is(video,audio)")?.duration),
      );
    else await page.locator(".media-preview[aria-busy=false] canvas").waitFor();
    await page.evaluate(
      () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
    );
    const readyMs = Math.round(performance.now() - start);
    let surfaceMs;
    if (pointsOnly) {
      assert.match(await panel.innerText(), /Source points only · Assembly placements not applied/);
      assert.equal(await panel.getByRole("button", { name: "Measure" }).count(), 0);
      const start = [".igs", ".iges"].includes(extension) ? size - 4 * 1024 ** 2 : 0;
      assert.equal(reads.length, 1);
      assert.equal(reads[0].headers().range, `bytes=${start}-${start + 4 * 1024 ** 2 - 1}`);
    } else if (cad) {
      const failure = page.locator(".file-preview-notice.error");
      const section = panel.getByRole("button", { name: "Section X" });
      await section.or(failure).waitFor({ timeout: 120000 });
      if (await failure.isVisible()) throw new Error(await failure.innerText());
      await page.evaluate(
        () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
      );
      surfaceMs = Math.round(performance.now() - start);
      assert.match(await panel.innerText(), /XYZ ≈ .+ × .+ × .+ mm?\b/);
      assert.equal(reads.length, 1, "CAD preview must read the file once");
      const canvas = panel.locator("canvas");
      const uncut = await canvas.screenshot();
      await section.click();
      await panel.getByRole("slider", { name: "Section position" }).press("ArrowRight");
      assert(!uncut.equals(await canvas.screenshot()), "Section should change visible geometry");
      await section.click();
      const parts = panel.getByRole("button", { name: /Isolate part/ });
      if (await parts.isVisible()) {
        await parts.click();
        await panel.locator('[data-slot="popover-content"] button').first().click();
        await panel.getByRole("button", { name: "Show all" }).click();
      }
    }
    const count = reads.length;
    let rotatedSize;
    if (model || texture) {
      if (texture) {
        rotatedSize = await panel.locator("canvas").evaluate((c) => [c.height, c.width]);
        await panel.getByLabel("Red", { exact: true }).click();
        await page.locator(".media-preview[aria-busy=false]").waitFor();
        await panel.getByRole("button", { name: "Rotate clockwise" }).click();
        await page.locator(".media-preview[aria-busy=false]").waitFor();
      }
      await page
        .getByRole("navigation", { name: "Repository", exact: true })
        .getByRole("link", { name: "Issues" })
        .click();
      await page.waitForURL("**/issues");
      const name = "Switch to " + decodeURIComponent(basename(url.pathname));
      await page.getByRole("link", { name, exact: true }).click();
      await panel.locator("canvas").waitFor();
    }
    if (inventory) {
      const filter = page.getByRole("searchbox", { name: "Filter entries" });
      await filter.fill("no-entry-" + crypto.randomUUID());
      await page.getByText("No matching entries.").waitFor();
      await filter.clear();
      await page.locator(".asset-entry").first().waitFor();
    } else if (layered) {
      const box = page.locator(".asset-layers").getByRole("checkbox").first();
      const before = await box.isChecked();
      await box.click();
      assert.equal(await box.isChecked(), !before);
      await page.getByRole("button", { name: "Reset visibility" }).click();
      assert.equal(await box.isChecked(), before);
    } else if (media) {
      await panel.getByRole("button", { name: "Play", exact: true }).click();
      await page.waitForFunction(
        () => document.querySelector(".media-player :is(video,audio)").currentTime > 0,
      );
      await panel.getByRole("button", { name: "Pause", exact: true }).click();
      await panel.getByRole("slider", { name: "Playback position" }).press("End");
      await page.waitForFunction(() => {
        const player = document.querySelector(".media-player :is(video,audio)");
        return !player.seeking && player.currentTime > player.duration * 0.9;
      });
    } else if (model) {
      const canvas = panel.locator("canvas");
      await canvas.focus();
      const before = await canvas.screenshot();
      await canvas.press("ArrowRight");
      await page.evaluate(
        () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
      );
      assert(!before.equals(await canvas.screenshot()), "Orbit should change the rendered model");
    } else {
      assert.equal(await panel.getByLabel("Red", { exact: true }).getAttribute("data-state"), "on");
      const download = page.waitForEvent("download");
      await panel.getByRole("button", { name: "Export PNG" }).click();
      const png = await download;
      assert.equal(await png.failure(), null);
      const bytes = await readFile(await png.path());
      assert.deepEqual([bytes.readUInt32BE(16), bytes.readUInt32BE(20)], rotatedSize);
    }
    await page.setViewportSize({ width: 390, height: 844 });
    assert(
      await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
      "Mobile page overflow",
    );
    assert(count > 0);
    if (!media) assert.equal(reads.length, count, "Local controls fetched content again");
    const banner = model ? await panel.innerText() : "";
    let scanMs;
    if (scan && model) {
      const button = panel.getByRole("button", { name: /Scan shape/ });
      if (await button.isVisible()) {
        const start = performance.now();
        await button.click();
        await panel.getByText(/Scanned positions/).waitFor({ timeout: 180000 });
        scanMs = Math.round(performance.now() - start);
        assert.equal(reads.length, count + 1, "A scan must use one contiguous request");
      }
    }
    let bytes = 0;
    let scanBytes;
    for (const request of reads) {
      assert.equal(new URL(request.url()).searchParams.get("rev"), commit);
      if (media) continue; // The player can cancel open-ended ranges before Content-Length.
      const response = await request.response();
      const headers = response.headers();
      assert.equal(response.status(), request.headers().range ? 206 : 200);
      const length = Number(headers["content-length"]);
      assert(Number.isSafeInteger(length) && length > 0);
      if (scanMs !== undefined && request === reads.at(-1)) scanBytes = length;
      else bytes += length;
    }
    if (extension === ".glb" && size > 32 * 1024 ** 2) {
      assert(count <= (classification === "CrabPointer" ? 3 : 6) && bytes <= 12 * 1024 ** 2 + 28);
      assert.match(banner, /Position sample/);
    }
    if (extension === ".stl" && size > 84 + 400000 * 50 && /Sample of/.test(banner)) {
      assert.equal(count, classification === "CrabPointer" ? 1 : 4);
      assert.equal(bytes, 84 + 4 * 32768 * 50);
    }
    if (cad) assert.equal(bytes, pointsOnly ? 4 * 1024 ** 2 : size);
    if (layered && extension !== ".ai") assert(count <= 2 && bytes <= 32 * 1024 ** 2);
    if (inventory) {
      const budget = [".umap", ".uasset"].includes(extension)
        ? 4
        : extension === ".prefab"
          ? 8
          : 32;
      assert(count <= 2 && bytes <= budget * 1024 ** 2 + (extension === ".usdz" ? 65536 : 0));
    }
    if (extension === ".obj" || (extension === ".stl" && /Partial preview/.test(banner)))
      assert(bytes <= 12 * 1024 ** 2);
    if (extension === ".ktx2") assert(count <= 2 && bytes <= 50 * 1024 ** 2 + 848);
    assert.deepEqual(errors, []);
    console.log(
      JSON.stringify({
        file: url.pathname,
        classification,
        size,
        readyMs,
        surfaceMs,
        initialRequests: count,
        bytes: media ? undefined : bytes,
        scanMs,
        scanBytes,
      }),
    );
  } catch (cause) {
    throw new Error(`Preview failed for ${url.pathname}`, { cause });
  } finally {
    await page.close();
  }
}

const browser = await chromium.launch({ channel: "chrome" });
try {
  const context = await browser.newContext({ viewport: { width: 1360, height: 930 } });
  for (const url of urls) await check(context, url);
} finally {
  await browser.close();
}
