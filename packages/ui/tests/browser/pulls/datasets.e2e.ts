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
        columns: [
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
  await expect(page.getByLabel("Compare dataset split")).toContainText(
    "validation · Added",
  );
  expect(reads.sort()).toEqual(
    [
      "profile@" + base_oid,
      "profile@" + head_oid,
      "splits@" + base_oid,
      "splits@" + head_oid,
    ].sort(),
  );
});
