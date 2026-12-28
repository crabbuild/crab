import { expect, it } from "vitest";
import { exactJson, parseExactJson } from "./exact-json";

it("round-trips nested signed and unsigned IDs without converting text or decimals", () => {
  const text =
    '{"ids":[-9223372036854775808,18446744073709551615,"9007199254740993",0.5,12]}';
  expect(exactJson(parseExactJson(text))).toBe(text);
});
