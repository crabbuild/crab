import { expect, test, type Page } from "@playwright/test";
import { sampleWav } from "../fixtures";
import { mockPullRequest } from "./fixture";

const image = Buffer.from(
  '<svg xmlns="http://www.w3.org/2000/svg" width="42" height="24"></svg>',
);

async function setup(
  page: Page,
  { classification = "OrdinaryGit", path = "cover.svg", bytes = image } = {},
) {
  const fixture = await mockPullRequest(page);
  fixture.threads.length = 0;
  const base = fixture.mergeBase,
    commit = fixture.pull().head_oid;
  const changes = [path, "other.bin"].map((path) => {
    const path_hex = Buffer.from(path).toString("hex");
    const entry = { path, path_hex, kind: "Blob", mode: "100644" };
    return {
      path,
      path_hex,
      kind: "Modified",
      old: { ...entry, oid: "c".repeat(40) },
      new: { ...entry, oid: "d".repeat(40) },
    };
  });
  await page.route("**/api/repos/team/project/changes?**", (route) =>
    route.fulfill({
      json: {
        base,
        base_tip: fixture.pull().base_oid,
        commit,
        generation: 2,
        changes,
      },
    }),
  );
  await page.route("**/api/repos/team/project/diff?**", (route) => {
    const hex = new URL(route.request().url()).searchParams.get("path_hex");
    const change = changes.find((c) => c.path_hex === hex)!;
    const content = {
      classification,
      size: classification === "OrdinaryGit" ? bytes.length : 128,
      text: null,
      text_truncated: false,
      mode: "100644",
    };
    return route.fulfill({
      json: {
        base,
        commit,
        path: change.path,
        old: { ...content, oid: change.old.oid },
        new: { ...content, oid: change.new.oid },
      },
    });
  });
  const reads: URL[] = [];
  await page.route(/\/(blob|lfs-content|crab-content)\?/, (route) => {
    reads.push(new URL(route.request().url()));
    return route.fulfill({ body: bytes });
  });
  await page.goto("/team/project/pull/1/files");
  const compare = page.getByRole("button", {
    name: /^Compare (images|audio)$/,
  });
  await expect(compare).toBeVisible();
  return { base, commit, reads, compare, hex: changes[0].path_hex };
}

test("asset filter and image modes reuse only the two requested revisions", async ({
  page,
}) => {
  const { base, commit, reads, compare, hex } = await setup(page);
  const button = (name: string) =>
    page.getByRole("button", { name, exact: true });
  const binary = page.getByText("Binary content changed.");
  await expect(binary).toBeVisible();
  await button("Assets 1").click();
  await expect(binary).toBeHidden();
  expect(reads).toHaveLength(0);
  await compare.click();
  await expect(page.getByText(/42 × 24/)).toHaveCount(2);
  await button("Swipe").click();
  const divider = page.getByRole("slider", { name: "Reveal before image" });
  await divider.press("ArrowRight");
  await expect(divider).toHaveValue("51");
  await button("Overlay").click();
  await expect(
    page.getByRole("slider", { name: "After opacity" }),
  ).toBeVisible();
  await button("Difference").click();
  await expect(button("Difference")).toHaveAttribute("aria-pressed", "true");
  await button("Side by side").click();
  await button("Actual size").click();
  await button("Fit to view").click();
  await button("Close preview").click();
  await expect(page.getByText(/42 × 24/)).toHaveCount(0);
  expect(reads.map((url) => url.searchParams.get("rev")).sort()).toEqual(
    [base, commit].sort(),
  );
  for (const url of reads) expect(url.searchParams.get("path_hex")).toBe(hex);
  await button("Clear filters").click();
  await expect(binary).toBeVisible();
});

test("returning to a hidden PR restores the preview without downloading either revision again", async ({
  page,
}) => {
  const { compare, reads } = await setup(page, {
    path: "sample.wav",
    bytes: sampleWav(2),
  });
  await compare.click();
  const players = page.locator("audio");
  await expect(players.first()).toHaveJSProperty("duration", 2);
  const urls = () =>
    players.evaluateAll((els) => els.map((el) => el.getAttribute("src")));
  const previous = await urls();
  await page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Code", exact: true })
    .click();
  await expect(players.first()).toBeHidden();
  await page
    .getByRole("link", { name: "Switch to Pull #1", exact: true })
    .click();
  await expect(players.last()).toHaveJSProperty("duration", 2);
  await expect.poll(urls).not.toEqual(previous);
  await expect(
    page.getByRole("button", { name: "Sync after to this time" }),
  ).toBeEnabled();
  expect(reads).toHaveLength(2);
});

test("short audio clips can be scrubbed and synced after loading", async ({
  page,
}) => {
  const { compare } = await setup(page, {
    path: "sample.wav",
    bytes: sampleWav(2),
  });
  await compare.click();
  const waveforms = page.getByRole("slider", { name: "Seek on waveform" });
  await expect(waveforms).toHaveCount(2);
  await waveforms.first().fill("1.25");
  await page.getByRole("button", { name: "Sync after to this time" }).click();
  await expect(waveforms.last()).toHaveValue("1.25");
});

test("an oversized stored revision stops both downloads", async ({ page }) => {
  const { compare, reads, base } = await setup(page, {
    classification: "LfsPointer",
  });
  await page.route("**/api/repos/team/project/file-preview?**", (route) => {
    const rev = new URL(route.request().url()).searchParams.get("rev");
    return route.fulfill({
      json: {
        commit: rev,
        oid: (rev === base ? "c" : "d").repeat(40),
        classification: "LfsPointer",
        stored_size: rev === base ? image.length : 51 * 1024 * 1024,
      },
    });
  });
  await compare.click();
  await expect(page.getByText(/Preview limit is/)).toBeVisible();
  expect(reads).toHaveLength(0);
});

for (const [classification, routeName] of [
  ["LfsPointer", "lfs-content"],
  ["CrabPointer", "crab-content"],
]) {
  test(`${classification} rejects stale metadata and retries at the diff commits`, async ({
    page,
  }) => {
    const { base, commit, reads, compare } = await setup(page, {
      classification,
    });
    let stale = true;
    await page.route("**/api/repos/team/project/file-preview?**", (route) => {
      const rev = new URL(route.request().url()).searchParams.get("rev");
      return route.fulfill({
        json: {
          commit: rev,
          oid: (stale ? "e" : rev === base ? "c" : "d").repeat(40),
          classification,
          stored_size: image.length,
          size: 128,
          mode: "100644",
          generation: 2,
          preview: { state: "binary" },
        },
      });
    });
    await compare.click();
    await expect(page.getByText(/metadata does not match/)).toBeVisible();
    expect(reads).toHaveLength(0);
    stale = false;
    await page.getByRole("button", { name: "Retry preview" }).click();
    await expect(page.getByText(/42 × 24/)).toHaveCount(2);
    expect(reads.map((url) => url.searchParams.get("rev")).sort()).toEqual(
      [base, commit].sort(),
    );
    for (const url of reads)
      expect(url.pathname).toBe("/api/repos/team/project/" + routeName);
  });
}
