import { readFile } from "node:fs/promises";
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
    if (action === "search-index")
      return route.fulfill({
        json: {
          spec: (head ? "b" : "a").repeat(64),
          rows: 2,
          mode: "exact",
          search: {
            field: "vector",
            metric: "cosine",
            dimension: 128,
            model: "survey",
            revision: head ? "r2" : "r1",
            columns: ["country"],
          },
        },
      });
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
  await page.getByText("Vector search indexes").click();
  await expect(page.getByText(/Distances cannot be compared/)).toBeVisible();
  expect(reads.slice(-2).sort()).toEqual(
    ["search-index@" + base_oid, "search-index@" + head_oid].sort(),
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

test("dataset review compares pinned row windows and refuses incomplete pairs on mobile", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const { base_oid, head_oid } = fixture.pull();
  const reads: string[] = [];
  let mismatch = true;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    const commit = url.searchParams.get("rev");
    const head = commit === head_oid;
    expect([base_oid, head_oid]).toContain(commit);
    const split = { config: "default", split: "train" };
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit,
          splits: [{ ...split, viewer: true, files: ["train.jsonl"] }],
        },
      });
    if (url.pathname.endsWith("/profile"))
      return route.fulfill({
        json: { ...split, commit, state: "ready", columns: [], rows: 2 },
      });
    expect(url.searchParams.get("length")).toBe("10");
    const offset = Number(url.searchParams.get("offset"));
    reads.push(commit + "@" + offset);
    const rows =
      offset === 0
        ? [
            {
              row_idx: 0,
              row: { label: head ? "after" : "before", id: "ID_LITERAL" },
            },
          ]
        : head
          ? [{ row_idx: 1, row: { label: null } }]
          : [];
    return route.fulfill({
      contentType: "application/json",
      body: JSON.stringify({
        ...split,
        commit: head && mismatch ? base_oid : commit,
        rows,
        next_offset: offset === 0 ? 1 : null,
      }).replace(
        '"ID_LITERAL"',
        head ? "9007199254740993" : "9007199254740992",
      ),
    });
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/team/project/pull/1");
  await page.getByText("Dataset changes", { exact: true }).click();
  const review = page.getByRole("region", { name: "Dataset row review" });
  await expect(review).toBeVisible();
  expect(reads).toHaveLength(0);
  await review.getByRole("button", { name: "Compare rows" }).click();
  await expect(review.getByRole("alert")).toContainText("Cannot compare");
  await expect(review.getByText('"before"')).toHaveCount(0);
  mismatch = false;
  await review.getByRole("button", { name: "Retry row comparison" }).click();
  await expect(review.getByText("2 fields changed")).toBeVisible();
  await expect(review.getByText("9007199254740993")).toBeVisible();
  await expect(review.getByText("9007199254740992")).toBeVisible();
  expect(
    await review.evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
  ).toBe(true);
  await review.getByRole("button", { name: "Next rows" }).click();
  await expect(review.getByText("Head only")).toBeVisible();
  await expect(
    review.getByRole("link", { name: /Head row 2/ }),
  ).toHaveAttribute("href", new RegExp(head_oid + ".*row=2"));
  await expect(review.getByText("null", { exact: true })).toBeVisible();
  await expect(review.getByText("Absent", { exact: true })).toBeVisible();
  expect(reads).toHaveLength(6);
});

test("dataset review compares complete reordered splits and rejects ambiguous keys", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const { head_oid } = fixture.pull();
  let duplicate = true,
    partial = false,
    reads = 0;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url()),
      commit = url.searchParams.get("rev"),
      head = commit === head_oid;
    const split = { config: "default", split: "train" };
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit,
          splits: [{ ...split, viewer: true, files: ["train.jsonl"] }],
        },
      });
    if (url.pathname.endsWith("/profile"))
      return route.fulfill({
        json: {
          ...split,
          commit,
          state: "ready",
          rows: 3,
          columns: [
            {
              name: "id",
              types: { number: 3 },
              absent: 0,
              nulls: 0,
              categories: [],
              numeric: null,
            },
          ],
        },
      });
    reads++;
    const offset = Number(url.searchParams.get("offset"));
    const ids = head ? [2, duplicate ? 2 : 1, 4] : [1, 2, 3];
    const rows = ids
      .map((id, row_idx) => ({
        row_idx,
        row: { id, label: id === 1 && head ? "after" : "before" },
      }))
      .slice(offset, offset + 2);
    return route.fulfill({
      json: {
        ...split,
        commit,
        rows,
        next_offset: offset === 0 && !partial ? 2 : null,
      },
    });
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/team/project/pull/1");
  await page.getByText("Dataset changes", { exact: true }).click();
  const review = page.getByRole("region", { name: "Primary key comparison" });
  await expect(review).toBeVisible();
  expect(reads).toBe(0);
  const run = () => review.getByText("Compare by key", { exact: true }).click();
  await run();
  await expect(review.getByRole("alert")).toContainText(
    "Duplicate key on rows 1 and 2",
  );
  await review.getByText("Close key comparison").click();
  duplicate = false;
  partial = true;
  await run();
  await expect(review.getByRole("alert")).toContainText("Incomplete split");
  await review.getByText("Close key comparison").click();
  partial = false;
  await run();
  await expect(review.getByRole("status")).toHaveText(
    "1 added · 1 removed · 1 modified · 1 unchanged",
  );
  await expect(
    review.getByRole("link", { name: /Head row 2/ }),
  ).toHaveAttribute("href", new RegExp(head_oid + ".*row=2"));
  const pending = page.waitForEvent("download");
  await review.getByText("Download all changes (JSON)").click();
  const report = JSON.parse(
    await readFile(await (await pending).path(), "utf8"),
  );
  expect(report.head.commit).toBe(head_oid);
  expect(report.changes).toHaveLength(3);
  expect(report.changes[0].head.row.label).toBe("after");
  expect(
    await review.evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
  ).toBe(true);
});

test("dataset review requests large splits on the server and checks complete pinned counts", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const { base_oid, head_oid } = fixture.pull();
  let reads = 0;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url()),
      commit = url.searchParams.get("rev");
    const split = { config: "default", split: "train" };
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit,
          splits: [{ ...split, viewer: true, files: ["train.jsonl"] }],
        },
      });
    if (url.pathname.endsWith("/profile"))
      return route.fulfill({
        json: {
          ...split,
          commit,
          state: "ready",
          rows: 10001,
          columns: [
            {
              name: "id",
              types: { number: 10001 },
              absent: 0,
              nulls: 0,
              categories: [],
              numeric: null,
            },
          ],
        },
      });
    expect(url.pathname).toMatch(/\/review$/);
    expect(url.searchParams.get("base")).toBe(base_oid);
    expect(url.searchParams.get("keys")).toBe('["id"]');
    reads++;
    return route.fulfill({
      json: {
        commit,
        base: base_oid,
        ...split,
        keys: ["id"],
        rows: 10001,
        result: {
          base_rows: 10001,
          counts: {
            modified: 1,
            unchanged: reads === 1 ? 0 : 10000,
            added: 0,
            removed: 0,
          },
          examples: [{ kind: "modified", base: 1, head: 10001 }],
        },
      },
    });
  });
  await page.goto("/team/project/pull/1");
  await page.getByText("Dataset changes", { exact: true }).click();
  const region = page.getByRole("region", { name: "Primary key comparison" });
  await region.getByText("Compare by key").click();
  await expect(region.getByRole("alert")).toContainText(
    "Incomplete comparison",
  );
  await region.getByText("Close key comparison").click();
  await region.getByText("Compare by key").click();
  await expect(region.getByRole("status")).toContainText(
    "1 modified · 10000 unchanged",
  );
  await expect(region.getByText("Head row 10001")).toHaveAttribute(
    "href",
    new RegExp(head_oid + ".*row=10001"),
  );
  expect(reads).toBe(2);
});

test("replays one vector on the pinned PR revisions and shows a lost required key", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const { base_oid, head_oid } = fixture.pull();
  const config = "default",
    split = "articles";
  let calls = 0;
  let mismatch: Record<string, unknown> = {};
  let rows = 0;
  const snapshot = (commit: string, keys: string[]) => ({
    commit,
    table_version: commit === head_oid ? "4" : "3",
    ranking: {
      metric: "l2",
      probes: 7,
      partitions: 12,
      indexed_fragments: 1,
      fragments: commit === head_oid ? 2 : 1,
      hits: keys.map((key, i) => ({ key, row_idx: i + 1, distance: i / 2 })),
    },
  });
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    const commit = url.searchParams.get("rev");
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit,
          splits: ["train", split].map((name) => ({
            config,
            split: name,
            viewer: true,
            files: [],
            lance: {
              format: "lance",
              path: name + ".lance",
              table_version: commit === head_oid ? "4" : "3",
            },
          })),
        },
      });
    if (url.pathname.endsWith("/rows")) {
      rows++;
      expect(commit).toBe(base_oid);
      expect(url.searchParams.get("offset")).toBe("2");
      expect(url.searchParams.get("length")).toBe("1");
      return route.fulfill({
        json: {
          commit,
          config,
          split,
          rows: [{ row_idx: 2, row: { vector: [-9, 1] } }],
        },
      });
    }
    if (url.pathname.endsWith("/profile"))
      return route.fulfill({
        json: {
          commit,
          config,
          split,
          state: "ready",
          rows: 3,
          columns: [],
        },
      });
    expect(url.pathname).toMatch(/\/lance\/nearest$/);
    expect(route.request().method()).toBe("POST");
    expect(route.request().postDataJSON()).toEqual({
      target: { rev: head_oid, config, split },
      base: base_oid,
      vector: [-9, 1],
      key: "id",
      field: "vector",
      k: 2,
    });
    calls++;
    return route.fulfill({
      json: {
        repository: fixture.lifecycle.repositoryId,
        config,
        split,
        base: snapshot(base_oid, ["A17", "B09"]),
        head: snapshot(head_oid, ["B09", "C31"]),
        ...mismatch,
      },
    });
  });
  await page.goto("/team/project/pull/1");
  await page.getByText("Dataset changes", { exact: true }).click();
  await page.getByRole("combobox", { name: "Compare dataset split" }).click();
  await page.getByRole("option", { name: "default / articles" }).click();
  await page.getByText("Compare retrieval", { exact: true }).click();
  await page.getByLabel("Top results").fill("2");
  await page.getByLabel("Required result").fill("A17");
  await page.getByLabel("Base row number").fill("3");
  expect(rows).toBe(0);
  expect(calls).toBe(0);
  const run = page.getByRole("button", { name: "Compare rankings" });
  await run.click();
  const results = page.getByRole("table", { name: "Native retrieval results" });
  await expect(
    page.getByText("Required result dropped out · A17"),
  ).toBeVisible();
  await expect(page.getByText(/7\/12 partitions probed/)).toHaveCount(2);
  await expect(results).toContainText("Up 1");
  await expect(results).toContainText("Left top 2");
  await expect(results).toContainText("New to top 2");
  for (const [key, commit, row] of [
    ["A17", base_oid, "2"],
    ["C31", head_oid, "3"],
  ]) {
    const link = results.getByRole("link", { name: "Open " + key });
    await expect(link).toHaveAttribute(
      "href",
      `/team/project/datasets/${commit}?repository_id=${fixture.lifecycle.repositoryId}&config=default&split=articles&row=${row}`,
    );
  }
  await page.setViewportSize({ width: 390, height: 830 });
  await results.scrollIntoViewIfNeeded();
  await expect(results).toBeInViewport();
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  expect(rows).toBe(1);
  await page.getByRole("button", { name: "Paste a vector" }).click();
  const vector = page.getByLabel("Query vector");
  await vector.fill("[]");
  await expect(results).toHaveCount(0);
  await run.click();
  await expect(page.getByText(/Enter a JSON array/)).toBeVisible();
  expect(calls).toBe(1);
  await vector.fill("[-9,1]");
  for (const invalid of [
    { repository: "00000000-0000-4000-8000-000000000123" },
    { config: "other" },
    { split: "train" },
    { head: snapshot(base_oid, ["B09", "C31"]) },
    { base: snapshot(head_oid, ["A17", "B09"]) },
  ]) {
    mismatch = invalid;
    const previous = calls;
    await run.click();
    await expect(
      page.getByText(
        /does not match the selected repository, split, or revisions/,
      ),
    ).toBeVisible();
    expect(calls).toBe(previous + 1);
    await expect(results).toHaveCount(0);
  }
});
