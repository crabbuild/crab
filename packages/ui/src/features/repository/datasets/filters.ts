import { sqlIdentifier, sqlString } from "../files/previews/data/query";

export type Condition = { column: string; op: string; value: string };
export type Sort = { column: string; descending: boolean };
export type Selection =
  | { action: "rows" }
  | { action: "search"; query: string }
  | { action: "filter"; conditions: Condition[] };

export const OPERATORS = [
  ["eq", "Equals", "="],
  ["ne", "Does not equal", "<>"],
  ["lt", "Less than", "<"],
  ["le", "At most", "<="],
  ["gt", "Greater than", ">"],
  ["ge", "At least", ">="],
];

export function restored(params: URLSearchParams): Selection {
  const term = params.get("search");
  if (term) return { action: "search", query: term };
  const raw = params.get("criteria");
  if (!raw) return { action: "rows" };
  const conditions: unknown = JSON.parse(raw);
  if (
    !Array.isArray(conditions) ||
    !conditions.length ||
    conditions.length > 8 ||
    !conditions.every((p: unknown) => {
      if (
        !p ||
        typeof p !== "object" ||
        !("column" in p) ||
        typeof p.column !== "string" ||
        !p.column ||
        !("op" in p) ||
        !OPERATORS.some(([op]) => op === p.op) ||
        !("value" in p) ||
        typeof p.value !== "string"
      )
        return false;
      const v: unknown = JSON.parse(p.value);
      return (
        v === null ||
        typeof v === "string" ||
        typeof v === "boolean" ||
        (typeof v === "number" && Number.isFinite(v))
      );
    })
  )
    throw new Error("Invalid saved filters");
  return { action: "filter", conditions };
}

export function rowRequest(selection: Selection, sort?: Sort) {
  if (selection.action === "search")
    return { action: "search", query: selection.query };
  if (selection.action === "rows" && !sort) return { action: "rows" };
  const order = sort
    ? { sort: sort.column, descending: String(sort.descending) }
    : {};
  const tests = selection.action === "filter" ? selection.conditions : [];
  if (tests.length === 1) {
    const { column, op, value } = tests[0];
    return { action: "filter", column, op, value, ...order };
  }
  return { action: "filter", conditions: encodedConditions(tests), ...order };
}

export function encodedConditions(tests: Condition[]) {
  // Preserve numeric literals beyond JavaScript's exact integer range.
  const conditions = tests.map(
    ({ column, op, value }) =>
      `{"column":${JSON.stringify(column)},"op":${JSON.stringify(op)},"value":${value}}`,
  );
  return "[" + conditions.join(",") + "]";
}

export function sortedSql(
  selection: Selection,
  column: string,
  descending: boolean,
  sharded: boolean,
) {
  const where =
    selection.action === "filter"
      ? selection.conditions
          .map((c) => {
            const v: unknown = JSON.parse(c.value);
            const field = sqlIdentifier(c.column);
            if (v === null)
              return field + (c.op === "eq" ? " IS NULL" : " IS NOT NULL");
            const operator = OPERATORS.find(([op]) => op === c.op)?.[2];
            const literal =
              typeof v === "string"
                ? sharded && /^-?\d+$/.test(v)
                  ? v
                  : sqlString(v)
                : c.value;
            return `${field} ${operator} ${literal}`;
          })
          .join(" AND ")
      : "";
  return `SELECT * FROM data${where ? " WHERE " + where : ""} ORDER BY ${sqlIdentifier(column)} ${descending ? "DESC" : "ASC"} LIMIT 100`;
}
