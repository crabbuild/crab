import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./fixture";

test("dataset review loads profiles only on demand at the recorded base and head", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const { base_oid, head_oid } = fixture.pull();
  const reads: string[] = [];
  const split = {
    config: "default",
    split: "train",
    viewer: true,
    files: ["train.jsonl"],
  };
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    const commit = url.searchParams.get("rev");
    expect([base_oid, head_oid]).toContain(commit);
    const head = commit === head_oid;
    const action = url.pathname.split("/").at(-1);
    reads.push(action + "@" + commit);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit,
          splits: head ? [split, { ...split, split: "validation" }] : [split],
        },
      });
    return route.fulfill({
      json: {
        commit,
        state: "ready",
        config: "default",
        split: "train",
        rows: 2,
        truncated: head,
        columns: [
          {
            name: "stable",
            absent: 0,
            nulls: 0,
            types: { number: 2 },
            numeric: null,
            categories: [],
          },
          ...(head
            ? []
            : [
                {
                  name: "unknown",
                  absent: 0,
                  nulls: 0,
                  types: { number: 2 },
                  numeric: null,
                  categories: [],
                },
              ]),
          {
            name: "country",
            absent: 0,
            nulls: head ? 1 : 0,
            types: { text: head ? 1 : 2 },
            numeric: null,
            categories: [{ value: "CA", count: head ? 1 : 2 }],
          },
        ],
      },
    });
  });
  await page.goto("/team/project/pull/1");
  const toggle = page.getByText("Dataset changes", { exact: true });
  await expect(toggle).toBeVisible();
  expect(reads).toEqual([]);
  await toggle.click();
  const table = page.getByRole("table", {
    name: "Schema and distribution comparison",
  });
  await expect(table).toContainText("Missing rate increased");
  await expect(table).toContainText('"CA" × 2');
  await expect(table).toContainText('"CA" × 1');
  const choose = page.getByRole("combobox", { name: "Compare dataset split" });
  await choose.click();
  await expect(
    page.getByRole("option", { name: "default / validation · Added" }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(choose).toBeFocused();
  await expect(table).toContainText("+50 pp");
  await expect(table).toContainText("Distribution changed");
  await expect(table).toContainText("Outside head profile");
  await expect(
    table.getByRole("link", { name: "Selected profile for country" }),
  ).toHaveAttribute("href", /column=1/);
  await page.getByRole("checkbox", { name: "Changed fields only" }).click();
  await expect(table).not.toContainText("stable");
  await expect(table).not.toContainText("unknown");
  await expect(table).toContainText("country");
  expect(reads.sort()).toEqual(
    [
      "profile@" + base_oid,
      "profile@" + head_oid,
      "splits@" + base_oid,
      "splits@" + head_oid,
    ].sort(),
  );
});

test("dataset review flags ID remapping despite equal numeric profiles and distinguishes unavailable mappings", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const { base_oid, head_oid } = fixture.pull();
  const split = {
    config: "default",
    split: "train",
    files: ["train.parquet"],
    viewer: true,
  };
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    const commit = url.searchParams.get("rev");
    expect([base_oid, head_oid]).toContain(commit);
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({ json: { commit, splits: [split] } });
    const class_names =
      commit === head_oid
        ? {
            sentiment: ["pos", "neg"],
            topic: ["science", "art"],
            status: ["new"],
            stable: ["x"],
          }
        : {
            sentiment: ["neg", "pos"],
            topic: ["science"],
            status: ["old", "retired"],
            stable: ["x"],
            legacy: ["yes"],
          };
    const columns = ["sentiment", "topic", "status", "stable", "legacy"].map(
      (name) => ({
        name,
        absent: 0,
        nulls: 0,
        types: { number: 2 },
        categories: [],
        numeric: {
          min: "0",
          max: "1",
          bins: [{ lower: 0, upper: 1, count: 2 }],
        },
      }),
    );
    return route.fulfill({
      json: { commit, ...split, state: "ready", rows: 2, columns, class_names },
    });
  });
  await page.goto("/team/project/pull/1");
  await page
    .getByRole("button", { name: "Dataset changes", exact: true })
    .click();
  await expect(page.getByText(/Class mappings changed/)).toBeVisible();
  await expect(page.getByText(/3 of 5 fields changed/)).toBeVisible();
  await page.getByRole("checkbox", { name: "Changed fields only" }).check();
  const table = page.getByRole("table", {
    name: "Schema and distribution comparison",
  });
  await expect(table).not.toContainText("stable");
  await expect(
    page.getByText(/Class mapping unavailable.*legacy/),
  ).toBeVisible();
  for (const field of ["sentiment", "topic", "status"]) {
    await table
      .getByRole("row")
      .filter({ hasText: field })
      .getByRole("button")
      .click();
  }
  for (const label of [
    'ID 0 · "neg" → "pos"',
    'ID 1 · "pos" → "neg"',
    'ID 1 · Added "art"',
    'ID 0 · "old" → "new"',
    'ID 1 · Removed "retired"',
  ]) {
    await expect(table.getByText(label, { exact: true })).toBeVisible();
  }
});
