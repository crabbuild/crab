import { expect, test } from "vitest";
import { restored, rowRequest, sortedSql, type Selection } from "./filters";

test("shared integer ranges retain their exact JSON literals", () => {
  const conditions = [
    { column: "key", op: "ge", value: "9007199254740993" },
    { column: "key", op: "lt", value: "9007199254740997" },
  ];
  const selection = restored(
    new URLSearchParams({ criteria: JSON.stringify(conditions) }),
  );
  const request = rowRequest(selection);
  expect(request).toMatchObject({
    action: "filter",
    conditions:
      '[{"column":"key","op":"ge","value":9007199254740993},{"column":"key","op":"lt","value":9007199254740997}]',
  });
});

test("sort drafts quote fields and text predicates", () => {
  const selection: Selection = {
    action: "filter",
    conditions: [{ column: 'a"b', op: "eq", value: JSON.stringify("O'Brien") }],
  };
  expect(sortedSql(selection, "price", true, false)).toBe(
    'SELECT * FROM data WHERE "a""b" = \'O\'\'Brien\' ORDER BY "price" DESC LIMIT 100',
  );
});
