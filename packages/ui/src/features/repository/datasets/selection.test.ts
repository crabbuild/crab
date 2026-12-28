import { expect, test, vi } from "vitest";
import { allMatches, selectionCsv, snapshot, type Position } from "./selection";

const split = { commit: "a".repeat(40), config: "default", split: "train" };
const row = {
  row_idx: 8,
  row: { id: 9007199254740993n, nested: { value: 9007199254740995n } },
};
test("a sharded selection follows an empty page and stops on the last cursor", async () => {
  const load = vi.fn(async (position: Position) =>
    "cursor" in position
      ? { ...split, rows: [row], next_cursor: null, next_offset: 40 }
      : { ...split, rows: [], next_cursor: "opaque", next_offset: 20 },
  );
  const result = await allMatches(split, load, vi.fn());
  expect([load.mock.calls, new TextDecoder().decode(result.bytes)]).toEqual([
    [[{ offset: "0" }], [{ cursor: "opaque" }]],
    '{"id":9007199254740993,"nested":{"value":9007199254740995}}\n',
  ]);
});
test("a repeated cursor cannot duplicate or release partial rows", async () => {
  await expect(
    allMatches(
      split,
      async () => ({
        ...split,
        rows: [row],
        next_cursor: "stuck",
        next_offset: 1,
      }),
      vi.fn(),
    ),
  ).rejects.toThrow("repeated");
});
test("a scan with no final page stops at the request budget", async () => {
  const load = vi.fn(async (position: Position) => ({
    ...split,
    rows: [],
    next_offset: "offset" in position ? Number(position.offset) + 1 : null,
  }));
  await expect(allMatches(split, load, vi.fn())).rejects.toThrow("10 pages");
  expect(load).toHaveBeenCalledTimes(10);
});
test("the byte limit includes UTF-8 encoding and row delimiters", () => {
  expect(() =>
    snapshot([{ row_idx: 0, row: { value: "é".repeat(4 * 1024 * 1024) } }]),
  ).toThrow("8 MiB");
});
test("CSV handles sparse fields, nested integers and formula-like strings", () => {
  const result = snapshot([
    row,
    { row_idx: 9, row: { "=formula": " +SUM(A1)", amount: -3 } },
  ]);
  expect(selectionCsv(result)).toBe(
    'id,nested,\'=formula,amount\r\n9007199254740993,"{""value"":9007199254740995}",,\r\n,,\' +SUM(A1),-3',
  );
});
