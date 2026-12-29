import { expect, it } from "vitest";
import { filterRows, numericOrder } from "./row-filters";

it.each([
  ["9007199254740993", "9007199254740992", 1],
  ["-11.3", "-2", -1],
  ["0.0010", "0.00099", 1],
  ["+001.01", "1.010", 0],
  ["-000.00", "0", 0],
  ["-0.0001", "-0.001", 1],
  ["1e-7", "0.0000002", -1],
  ["-5.200e+21", "-5200000000000000000000", 0],
  ["0", "1e-308", -1],
] as const)("orders %s and %s without rounding", (a, b, sign) => {
  const order = numericOrder(a, b);
  expect(order === undefined ? undefined : Math.sign(order) || 0).toBe(sign);
});
it("combines a decimal threshold and a prefix without coercing nulls or labels", () => {
  const rows = [
    ["-2", "old"],
    ["0.0031", "Online"],
    ["0.003", "Online"],
    [null, "online"],
    ["na", "online"],
    ["2", "other"],
  ];
  const filtered = filterRows(rows, {
    column: "0",
    match: "above",
    query: "0.003",
  });
  expect(
    filterRows(filtered, { column: "1", match: "starts", query: "ON" }),
  ).toEqual([["0.0031", "Online"]]);
});
