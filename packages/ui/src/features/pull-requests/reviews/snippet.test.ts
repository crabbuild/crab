import { expect, it } from "vitest";
import type { Diff } from "@/lib/api";
import { extractDiffSnippet } from "./snippet";

function sampleDiff(oldText: string | null, newText: string | null): Diff {
  return {
    base: "a".repeat(40),
    commit: "b".repeat(40),
    path: "src/example.rs",
    old:
      oldText === null
        ? null
        : {
            oid: "c".repeat(40),
            text: oldText,
            size: oldText.length,
            mode: "100644",
            classification: "OrdinaryGit",
            text_truncated: false,
          },
    new:
      newText === null
        ? null
        : {
            oid: "d".repeat(40),
            text: newText,
            size: newText.length,
            mode: "100644",
            classification: "OrdinaryGit",
            text_truncated: false,
          },
  };
}

it("extracts preceding context and changed hunk lines for a new-side thread", () => {
  const diff = sampleDiff(
    [
      "fn check(items: &[Row]) -> bool {",
      "  items",
      "    .iter()",
      "    .any(|row| row.dispatch.is_none())",
      "}",
    ].join("\n") + "\n",
    [
      "fn check(items: &[Row]) -> bool {",
      "  items",
      "    .iter()",
      "    .any(|row| row.dispatch.is_none() && row.buildkite.is_none())",
      "}",
    ].join("\n") + "\n",
  );

  const lines = extractDiffSnippet(diff, "new", 4, 4, 3);
  expect(
    lines.map((line) => [line.kind, line.oldLine, line.newLine, line.anchored]),
  ).toEqual([
    ["context", 2, 2, false],
    ["context", 3, 3, false],
    ["deletion", 4, null, false],
    ["addition", null, 4, true],
  ]);
  expect(lines[3]?.text).toContain("row.buildkite.is_none()");
});

it("extracts old-side deletions and multi-line ranges", () => {
  const diff = sampleDiff(
    ["line 1", "old 2", "old 3", "line 4"].join("\n") + "\n",
    ["line 1", "new 2", "line 4"].join("\n") + "\n",
  );

  const lines = extractDiffSnippet(diff, "old", 2, 3, 2);
  expect(
    lines.filter((line) => line.anchored).map((line) => line.oldLine),
  ).toEqual([2, 3]);
});

it("handles added files and falls back cleanly for lines outside hunks", () => {
  const added = sampleDiff(null, "alpha\nbeta\ngamma\ndelta\n");
  const addedLines = extractDiffSnippet(added, "new", 3, 4, 1);
  expect(addedLines).toEqual([
    {
      kind: "addition",
      oldLine: null,
      newLine: 2,
      text: "beta",
      anchored: false,
    },
    {
      kind: "addition",
      oldLine: null,
      newLine: 3,
      text: "gamma",
      anchored: true,
    },
    {
      kind: "addition",
      oldLine: null,
      newLine: 4,
      text: "delta",
      anchored: true,
    },
  ]);

  const modified = sampleDiff(
    ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10-old"].join("\n") + "\n",
    ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10-new"].join("\n") + "\n",
  );
  const unchangedContext = extractDiffSnippet(modified, "new", 2, 2, 1);
  expect(unchangedContext).toEqual([
    { kind: "context", oldLine: 1, newLine: 1, text: "1", anchored: false },
    { kind: "context", oldLine: 2, newLine: 2, text: "2", anchored: true },
  ]);
});
