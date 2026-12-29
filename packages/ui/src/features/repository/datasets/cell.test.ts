import { expect, it } from "vitest";
import { editCells } from "./cell";

function editCell(
  text: string,
  row: number,
  field: string,
  expected: unknown,
  input: string,
) {
  return editCells(text, [{ row, field, expected, input }]);
}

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

it("applies out-of-order edits to sparse lines while preserving the other tokens", () => {
  const source =
    '{"id":9007199254740993,"label":1,"a":false}\r\n \r\n{ "label": 0 }\r\n';
  const edits = [
    { row: 1, field: "label", expected: 0, input: "1" },
    { row: 0, field: "a", expected: false, input: "true" },
    { row: 0, field: "label", expected: 1, input: "-1" },
  ];
  expect(editCells(source, edits, { label: ["cat", "dog"] })).toBe(
    '{"id":9007199254740993,"label":-1,"a":true}\r\n \r\n{ "label": 1 }\r\n',
  );
  expect(() =>
    editCells(source, [
      ...edits,
      { row: 2, field: "label", expected: 0, input: "1" },
    ]),
  ).toThrow("Row missing");
});
it("rejects undeclared class IDs and type changes", () => {
  const edit = { row: 0, field: "label", expected: 0, input: "2" };
  expect(() =>
    editCells('{"label":0}', [edit], { label: ["cat", "dog"] }),
  ).toThrow("declared class ID");
  expect(() => editCells('{"label":0}', [{ ...edit, input: '"cat"' }])).toThrow(
    "JSON type",
  );
});
