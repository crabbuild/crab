import { expect, it } from "vitest";
import type { IssueListItem } from "./model";
import { issueTable, type Layout } from "./table";

function issue(
  number: number,
  created_at: number,
  parent: number | null,
): IssueListItem {
  return {
    kind: "issue",
    number,
    title: "Item " + number,
    state: "open",
    state_reason: null,
    created_at,
    closed_at: null,
    version: 1,
    author: { name: "Member", profile: null },
    assignees: [],
    labels: [],
    comment_count: 0,
    reaction_count: 0,
    hierarchy: { version: 0, parent, progress: { total: 0, closed: 0 } },
  };
}
const rows = [issue(1, 3000, 10), issue(2, 1000, null), issue(3, 2000, 10)];
function layout(mode: Layout["mode"]) {
  return issueTable(rows, {
    value: { mode, group: "Parent", hidden: ["Comments"] },
    change: () => {},
  });
}
it("board and table visit each issue once in the same lane order", () => {
  for (const mode of ["board", "table"] as const) {
    const result = layout(mode);
    expect(result.visible.map((i) => i.number)).toEqual([1, 3, 2]);
    expect(result.shown).not.toContain("Comments");
  }
});
it("timeline sorts by opening time without changing search results", () => {
  expect(layout("timeline").visible.map((i) => i.number)).toEqual([2, 3, 1]);
  expect(rows.map((i) => i.number)).toEqual([1, 2, 3]);
});
