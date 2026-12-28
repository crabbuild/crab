import { expect, it } from "vitest";
import { editCell } from "./cell";

it("edits only the selected scalar in source order without rounding identifiers", () => {
  const text =
    '{"a":1}\r\n \r\n{ "nested": [{"a":1}], "a" : "old\\\"value", "id":9007199254740993 }\r\n';
  expect(editCell(text, 1, "a", 'old"value', '"new"')).toBe(
    text.replace('old\\"value', "new"),
  );
});
it.each([
  ['{"a":1,"\\u0061":1}', 1, "2"],
  ['{"a":2}', 1, "2"],
  ['{"a":1}', 1, "9007199254740993"],
  ['{"a":1}', 1, "{}"],
  ['{"a":1}', 1, "1,2"],
] as const)(
  "rejects ambiguous, stale or invalid changes to %s with %s → %s",
  (line, old, value) => {
    expect(() => editCell(line, 0, "a", old, value)).toThrow();
  },
);

it("checks a stale ID against the exact source token before an edit", () => {
  expect(() =>
    editCell('{"id":9007199254740993}', 0, "id", 9007199254740992n, "0"),
  ).toThrow("Source cell differs");
});
