import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { webkit, expect as browserExpect } from "@playwright/test";
import { createServer, type ViteDevServer } from "vite";

type Change = "workspace" | "unmount" | "filter" | "quit" | "refresh" | "discovery";
declare global {
  interface Window {
    sidebarScrollFixture: { action(mode: Change): { position: number; saved: number } };
  }
}

describe.skipIf(!process.env.CRAB_AGENT_LIVE_ROOT)("Repository sidebar scroll persistence", () => {
  let directory: string;
  let vite: ViteDevServer;
  let url: string;
  beforeAll(async () => {
    directory = await mkdtemp(path.join(tmpdir(), "crab-sidebar-scroll-"));
    vite = await createServer({ cacheDir: directory,
      optimizeDeps: { entries: ["tests/fixtures/sidebar-scroll.html"] },
      server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false });
    await vite.listen();
    const address = vite.httpServer?.address();
    if (!address || typeof address === "string") throw new Error("Sidebar fixture renderer unavailable");
    url = `http://127.0.0.1:${address.port}/tests/fixtures/sidebar-scroll.html`;
  }, 30_000);
  afterAll(async () => {
    await vite?.close();
    if (directory) await rm(directory, { recursive: true, force: true });
  });
  it.each<Change>(["workspace", "unmount", "filter", "quit", "refresh", "discovery"])("retains scroll across %s", async mode => {
    const application = await webkit.launch();
    try {
      const page = await application.newPage();
      await page.goto(url);
      page.on("pageerror", error => console.error("Sidebar fixture:", error.message));
      await page.getByRole("button", { name: "Pin repo-49", exact: true }).first().waitFor();
      const result = await page.evaluate(mode => window.sidebarScrollFixture.action(mode), mode);
      expect(result).toEqual({ position: 600, saved: 600 });
      await page.goto(url);
      await page.getByRole("button", { name: "Pin repo-49", exact: true }).first().waitFor();
      await browserExpect.poll(() => page.getByLabel("Repository list", { exact: true }).evaluate(list => list.scrollTop)).toBe(600);
    } finally {
      await application?.close();
    }
  }, 60_000);
});
