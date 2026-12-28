import { parseExactJson } from "@/lib/exact-json";
// Replace a single scalar token. Re-serializing the row would round unrelated
// 64-bit identifiers and change whitespace, escaping and key order.
export function editCell(
  text: string,
  row: number,
  field: string,
  expected: unknown,
  input: string,
) {
  const lines = text.split("\n");
  let index = -1;
  for (let i = 0; i < lines.length; i++) {
    if (!lines[i].trim()) continue;
    if (row-- === 0) {
      index = i;
      break;
    }
  }
  if (index < 0) throw new Error("Row missing from source.");
  const line = lines[index];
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
  lines[index] = line.slice(0, start) + input.trim() + line.slice(end);
  return lines.join("\n");
}
