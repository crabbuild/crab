import { displayCell } from "../model";

export const operators = {
  contains: "Contains",
  equals: "Equals",
  starts: "Starts with",
  above: "Greater than",
  below: "Less than",
  null: "Is null",
  present: "Is not null",
};

export type RowFilter = {
  column: string;
  match: keyof typeof operators;
  query: string;
};

// Arrow delivers 64-bit IDs and decimals as strings. Compare sign and
// magnitude directly so adjacent IDs never round to the same JS number.
function decimal(text: string) {
  const parts = /^([+-]?)(\d+)(?:\.(\d+))?(?:e([+-]?\d{1,6}))?$/i.exec(text);
  if (!parts) return;
  const fraction = parts[3] ?? "";
  const digits = (parts[2] + fraction).replace(/^0+/, "");
  if (!digits) return { sign: 0, magnitude: 0, digits };
  return {
    sign: parts[1] === "-" ? -1 : 1,
    magnitude: digits.length - fraction.length + Number(parts[4] ?? 0),
    digits: digits.replace(/0+$/, ""),
  };
}

export function numericOrder(left: string, right: string) {
  const a = decimal(left);
  const b = decimal(right);
  if (!a || !b) return;
  return (
    a.sign - b.sign ||
    a.sign *
      (a.magnitude - b.magnitude ||
        (a.digits < b.digits ? -1 : a.digits > b.digits ? 1 : 0))
  );
}

export function filterRows(
  rows: unknown[][],
  { column, match, query }: RowFilter,
) {
  const term = (match === "equals" ? query : query.trim()).toLocaleLowerCase();
  if (!term && match !== "null" && match !== "present") return rows;
  if (column === "all")
    return rows.filter((row) =>
      row.some((value) =>
        displayCell(value).toLocaleLowerCase().includes(term),
      ),
    );
  return rows.filter((row) => {
    const value = row[Number(column)];
    if (match === "null") return value == null;
    if (match === "present") return value != null;
    if (value == null) return false;
    const text = displayCell(value).toLocaleLowerCase();
    if (match === "above" || match === "below") {
      const order = numericOrder(text, term);
      return order !== undefined && (match === "above" ? order > 0 : order < 0);
    }
    if (match === "equals") return text === term;
    return match === "starts" ? text.startsWith(term) : text.includes(term);
  });
}
