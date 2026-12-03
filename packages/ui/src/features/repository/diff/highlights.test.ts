import { expect, it } from "vitest";
import { commentedLinesCss } from "./highlights";

function thread(
  overrides: Partial<{
    number: number;
    side: "old" | "new";
    start_line: number;
    end_line: number;
    resolved: boolean;
    outdated: boolean;
    vanished: boolean;
  }> = {},
) {
  return {
    number: 1,
    side: "new" as const,
    start_line: 3,
    end_line: 6,
    resolved: false,
    outdated: false,
    vanished: false,
    ...overrides,
  };
}

it("returns undefined when no active threads or selections exist", () => {
  expect(
    commentedLinesCss({
      threads: [
        thread({ number: 1, resolved: true }),
        thread({ number: 2, outdated: true }),
        thread({ number: 3, vanished: true }),
      ],
      selections: [],
      layout: "split",
    }),
  ).toBeUndefined();
});

it("highlights open multi-line new and old ranges on their respective split panes", () => {
  const css = commentedLinesCss({
    threads: [
      thread({ number: 1, side: "new", start_line: 3, end_line: 5 }),
      thread({ number: 2, side: "old", start_line: 10, end_line: 11 }),
    ],
    selections: [],
    layout: "split",
  });
  expect(css).toContain(
    '[data-additions] [data-line="3"]:not([data-selected-line])',
  );
  expect(css).toContain(
    '[data-additions] [data-line="4"]:not([data-selected-line])',
  );
  expect(css).toContain(
    '[data-additions] [data-line="5"]:not([data-selected-line])',
  );
  expect(css).toContain(
    '[data-additions] [data-column-number="3"]:not([data-selected-line])',
  );
  expect(css).toContain(
    '[data-deletions] [data-line="10"]:not([data-selected-line])',
  );
  expect(css).toContain(
    '[data-deletions] [data-column-number="11"]:not([data-selected-line])',
  );
  expect(css).not.toContain('[data-additions] [data-line="10"]');
});

it("scopes old and new highlights cleanly in unified layout", () => {
  const css = commentedLinesCss({
    threads: [
      thread({ number: 1, side: "new", start_line: 4, end_line: 4 }),
      thread({ number: 2, side: "old", start_line: 7, end_line: 7 }),
    ],
    selections: [],
    layout: "unified",
  });
  expect(css).toContain(
    '[data-unified] [data-line="4"]:not([data-line-type="change-deletion"]):not([data-selected-line])',
  );
  expect(css).toContain(
    '[data-unified] [data-line="7"][data-line-type="change-deletion"]:not([data-selected-line])',
  );
  expect(css).toContain(
    '[data-unified] [data-alt-line="7"][data-line-type="context"]:not([data-selected-line])',
  );
});

it("highlights resolved threads only when targeted and includes active selections", () => {
  const css = commentedLinesCss({
    threads: [
      thread({
        number: 5,
        side: "new",
        start_line: 2,
        end_line: 2,
        resolved: true,
      }),
      thread({
        number: 6,
        side: "new",
        start_line: 9,
        end_line: 9,
        resolved: true,
      }),
    ],
    selections: [{ side: "new", start: 12, end: 13 }],
    layout: "split",
    targetThread: 6,
  });
  expect(css).not.toContain('[data-line="2"]');
  expect(css).toContain('[data-line="9"]');
  expect(css).toContain('[data-line="12"]');
  expect(css).toContain('[data-line="13"]');
});

it("deduplicates overlapping ranges and caps very large spans", () => {
  const css = commentedLinesCss({
    threads: [
      thread({ number: 1, side: "new", start_line: 1, end_line: 600 }),
      thread({ number: 2, side: "new", start_line: 10, end_line: 12 }),
    ],
    selections: [],
    layout: "split",
  })!;
  expect(css).toContain('[data-additions] [data-line="500"]');
  expect(css).not.toContain('[data-additions] [data-line="501"]');
  expect(css.match(/\[data-additions\] \[data-line="10"\]/g)).toHaveLength(1);
});
