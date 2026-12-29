#!/usr/bin/env node
// The HTTP harness created this private repository through Dataset.push_to_hub.
import assert from "node:assert/strict";
import { chromium, expect } from "@playwright/test";

const [base, revision] = process.argv.slice(2);
const origin = new URL(base);
assert.equal(origin.hostname, "127.0.0.1");
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ baseURL: origin.origin });
  const cookie = process.env.CRAB_TEST_SESSION;
  const separator = cookie.indexOf("=");
  assert(separator > 0);
  await page.context().addCookies([
    {
      name: cookie.slice(0, separator),
      value: cookie.slice(separator + 1),
      url: origin.origin,
      httpOnly: true,
      sameSite: "Lax",
    },
  ]);
  const audioPath = Buffer.from("sample.wav").toString("hex");
  const reads = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.searchParams.get("path_hex") === audioPath)
      reads.push(url.searchParams.get("rev"));
  });
  await page.goto("/alice/multimodal/datasets/" + revision + "?row=100003");
  const studio = page.getByRole("region", { name: "Data Studio" });
  const prepare = studio.getByRole("button", {
    name: "Prepare split",
    exact: true,
  });
  const last = studio.getByRole("cell", {
    name: String(9007199254740992n + 100002n),
    exact: true,
  });
  await expect(prepare.or(last)).toBeVisible({ timeout: 60000 });
  if (await prepare.isVisible()) await prepare.click();
  await expect(last).toBeVisible({ timeout: 60000 });
  await page.keyboard.press("Escape");
  await studio.getByRole("button", { name: "Gallery", exact: true }).click();
  const gallery = studio.getByRole("region", { name: "Media gallery" });
  const image = gallery.getByRole("img", { name: "pixel.png" });
  await expect(image).toHaveJSProperty("naturalWidth", 1);
  assert.deepEqual(reads, []);
  await gallery
    .getByRole("button", { name: "Open audio sample.wav from row 100003" })
    .click();
  const dialog = page.getByRole("dialog", { name: "sample.wav" });
  await expect(dialog.locator("audio")).toHaveJSProperty("duration", 1);
  assert(reads.length > 0 && reads.every((rev) => rev === revision));
  await page.keyboard.press("Escape");
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(image).toBeVisible();
  assert(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  );
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/alice/multimodal/datasets/inventory?row=100003");
  await expect(prepare.or(last)).toBeVisible({ timeout: 60000 });
  if (await prepare.isVisible()) await prepare.click();
  await expect(last).toBeVisible({ timeout: 60000 });
  await expect(
    studio.getByRole("columnheader", { name: "record_id" }),
  ).toBeVisible();
} finally {
  await browser.close();
}
