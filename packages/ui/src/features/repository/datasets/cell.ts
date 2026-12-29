import { parseExactJson } from "@/lib/exact-json";
import { classNameFor } from "./model";

export type CellEdit = {
  row: number;
  field: string;
  expected: unknown;
  input: string;
};

export function editCells(
  text: string,
  changes: CellEdit[],
  classes?: Record<string, string[]>,
) {
  if (!changes.length || changes.length > 100)
    throw new Error("Stage 1 to 100 changes.");
  // Viewer ordinals ignore blank lines and survive sorting and filtering.
  const lines = text.split("\n");
  const positions: number[] = [];
  for (let i = 0; i < lines.length; i++) if (lines[i].trim()) positions.push(i);
  for (const change of changes) {
    const index = positions[change.row];
    if (index === undefined) throw new Error("Row missing from source.");
    lines[index] = editLine(lines[index], change, classes);
  }
  return lines.join("\n");
}

// Replace only the scalar token. Serializing the row would round unrelated
// identifiers and change whitespace, escaping and key order.
function editLine(
  line: string,
  { field, expected, input }: CellEdit,
  classes?: Record<string, string[]>,
) {
  const original = parseExactJson(line);
  if (
    !original ||
    typeof original !== "object" ||
    Array.isArray(original) ||
    !Object.hasOwn(original, field) ||
    Reflect.get(original, field) !== expected
  )
    throw new Error("Source cell differs from this row.");
  const value: unknown = JSON.parse(input);
  if (
    (value !== null && typeof value === "object") ||
    (typeof value === "number" &&
      (!Number.isFinite(value) || Math.abs(value) > Number.MAX_SAFE_INTEGER))
  )
    throw new Error("Enter a JSON string, safe number, boolean or null.");
  if (
    value !== null &&
    expected !== null &&
    typeof value !== typeof expected &&
    !(
      typeof expected === "bigint" &&
      typeof value === "number" &&
      Number.isSafeInteger(value)
    )
  )
    throw new Error("Keep the original JSON type or use null.");
  if (
    value !== null &&
    classes &&
    Object.hasOwn(classes, field) &&
    classNameFor(classes, field, value) === undefined
  )
    throw new Error("Choose a declared class ID or -1 for unlabeled.");
  let depth = 0;
  let start = -1,
    end = -1;
  let key = false;
  const tokens = /"(?:[^"\\]|\\.)*"|[{}[\]:,]|[^\s{}[\]:,"]+/g;
  for (const match of line.matchAll(tokens)) {
    const token = match[0];
    if (token === "{" || token === "[") {
      depth++;
      key = depth === 1;
      continue;
    }
    if (token === "}" || token === "]") {
      depth--;
      continue;
    }
    if (depth !== 1) continue;
    if (token === ",") {
      key = true;
      continue;
    }
    if (!key) continue;
    key = false;
    if (JSON.parse(token) !== field) continue;
    if (start !== -1) throw new Error("Duplicate field in source.");
    const literal = /^\s*:\s*("(?:[^"\\]|\\.)*"|[^\s,}]+)/.exec(
      line.slice(match.index + token.length),
    );
    if (!literal || /^[{[]/.test(literal[1]))
      throw new Error("Select a scalar field.");
    end = match.index + token.length + literal[0].length;
    start = end - literal[1].length;
  }
  if (start < 0 || value === expected)
    throw new Error("Enter a different value.");
  return line.slice(0, start) + input.trim() + line.slice(end);
}
