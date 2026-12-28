import { sqlIdentifier, type QuerySession } from "./files/previews/data/query";
import { topLevelColumns } from "./table-rows";

export type Change = "Added" | "Removed" | "Modified";
export type Counts = Record<Change | "Unchanged", number>;
type Field = ReturnType<typeof topLevelColumns>[number] & {
  position?: number;
  definition: string;
  defaults: string;
  identifier: boolean;
};
export type Pair = {
  id: number;
  before?: Field;
  after?: Field;
  change?: Change;
};

function schemaFields(schema: unknown) {
  const columns = topLevelColumns(schema);
  const raw = schema as {
    fields?: Record<string, unknown>[];
    "identifier-field-ids"?: number[];
  } | null;
  if (
    !Array.isArray(raw?.fields) ||
    columns.length !== raw.fields.length ||
    (raw["identifier-field-ids"] !== undefined &&
      !Array.isArray(raw["identifier-field-ids"]))
  )
    return;
  const result = new Map<number, Field>();
  for (const [index, column] of columns.entries()) {
    const { id } = column;
    if (id === undefined || !Number.isSafeInteger(id) || result.has(id)) return;
    const source = raw.fields[index];
    const defaults = ["initial-default", "write-default"]
      .filter((k) => k in source)
      .map((k) => k.replace("-default", "") + " " + JSON.stringify(source[k]))
      .join(" · ");
    result.set(id, {
      ...column,
      definition:
        typeof source.type === "string"
          ? source.type
          : JSON.stringify(source.type, null, 2),
      defaults,
      identifier: raw["identifier-field-ids"]?.includes(id) ?? false,
    });
  }
  return result;
}

export function compareSchema(base: unknown, target: unknown) {
  const from = schemaFields(base),
    to = schemaFields(target);
  if (!from || !to) return;
  // Insertions and drops shift absolute positions. Only flag reordering
  // within the set of retained columns.
  const targetOrder = new Map(
    [...to.keys()].filter((id) => from.has(id)).map((id, i) => [id, i + 1]),
  );
  let position = 0;
  // Iceberg reuses a name after a drop, while a rename retains its field ID.
  const fields: Pair[] = [];
  const counts: Counts = { Added: 0, Removed: 0, Modified: 0, Unchanged: 0 };
  for (const id of new Set([...from.keys(), ...to.keys()])) {
    const before = from.get(id),
      after = to.get(id);
    if (before && after) {
      position++;
      if (position !== targetOrder.get(id)) {
        before.position = position;
        after.position = targetOrder.get(id);
      }
    }
    const change = !before
      ? "Added"
      : !after
        ? "Removed"
        : JSON.stringify(before) !== JSON.stringify(after)
          ? "Modified"
          : undefined;
    fields.push({ id, before, after, change });
    counts[change ?? "Unchanged"]++;
  }
  return { fields, counts };
}

export type Shared = Pair & { before: Field; after: Field };
export function shared(field: Pair): field is Shared {
  return !!field.before && !!field.after;
}
export function compatible({ before, after }: Shared) {
  return (
    before.type === after.type ||
    [
      ["int", "long"],
      ["float", "double"],
    ].some((types) => types.includes(before.type) && types.includes(after.type))
  );
}

export const pageSize = 25;

// Both relations are materialized by the Iceberg reader. Only quoted field
// names enter SQL. Row identity never depends on the physical file order.
export async function compareRows(
  session: QuerySession,
  fields: Pair[],
  keys: Shared[],
) {
  const left = keys.map((k) => sqlIdentifier(k.before.name));
  const right = keys.map((k) => sqlIdentifier(k.after.name));
  for (const [table, columns, side] of [
    ["crab_base", left, "From"],
    ["data", right, "To"],
  ] as const) {
    const query = `SELECT count(*), count(DISTINCT (${columns.join(", ")})), count(*) FILTER (WHERE ${columns.map((c) => c + " IS NULL").join(" OR ")}) FROM ${table}`;
    const [total, unique, nulls] = (await session.query(query)).data.rows[0];
    if (Number(nulls) > 0 || total !== unique)
      throw new Error(
        `${side} contains ${Number(nulls) > 0 ? "null" : "duplicate"} keys. Select a unique, non-null key or combine columns.`,
      );
  }
  const join = left.map((name, i) => `a.${name} = b.${right[i]}`).join(" AND ");
  const order = left
    .map((name, i) => `coalesce(a.${name}, b.${right[i]})`)
    .join(", ");
  const values = fields.map((field) => {
    const a = field.before ? "a." + sqlIdentifier(field.before.name) : "NULL";
    const b = field.after ? "b." + sqlIdentifier(field.after.name) : "NULL";
    const changed = !shared(field)
      ? "false"
      : compatible(field)
        ? `${a} IS DISTINCT FROM ${b}`
        : "true";
    return { a, b, changed };
  });
  // A schema addition or removal is reported once, not as a rewrite of
  // every row. Report value changes only on fields shared by both schemas.
  const different = values.map((v) => v.changed).join(" OR ");
  const kind = `CASE WHEN a.${left[0]} IS NULL THEN 'Added' WHEN b.${right[0]} IS NULL THEN 'Removed' WHEN ${different} THEN 'Modified' ELSE 'Unchanged' END`;
  const source = `FROM crab_base a FULL OUTER JOIN data b ON ${join}`;
  const totals = await session.query(
    `SELECT ${kind}, count(*) ${source} GROUP BY 1`,
  );
  const counts: Counts = { Added: 0, Removed: 0, Modified: 0, Unchanged: 0 };
  for (const [status, n] of totals.data.rows)
    counts[status as keyof Counts] = Number(n);
  const select = values
    .map(
      ({ a, b, changed }, i) =>
        `${a} AS a${i},${b} AS b${i},${changed} AS d${i}`,
    )
    .join(", ");
  async function page(filter: Change | undefined, index: number) {
    const where = filter ? `= '${filter}'` : "<> 'Unchanged'";
    const result = await session.query(
      `SELECT ${kind} AS status, ${select} ${source} WHERE (${kind}) ${where} ORDER BY ${order} LIMIT ${pageSize} OFFSET ${index * pageSize}`,
    );
    return result.data.rows.map(([status, ...cells]) => {
      const change = status as Change;
      const columns = fields.flatMap((field, i) => {
        if (
          change === "Modified"
            ? !cells[i * 3 + 2]
            : change === "Added"
              ? !field.after
              : !field.before
        )
          return [];
        return [{ field, before: cells[i * 3], after: cells[i * 3 + 1] }];
      });
      const key = keys.map((field) => {
        const index = fields.findIndex((f) => f.id === field.id) * 3;
        return {
          name: field.after.name,
          value: cells[index] ?? cells[index + 1],
        };
      });
      return { change, key, columns };
    });
  }
  return { counts, page };
}

function widening(before: string, after: string) {
  if (before === "int" && after === "long") return true;
  if (before === "float" && after === "double") return true;
  const decimal = /^decimal\((\d+),\s*(\d+)\)$/;
  const a = decimal.exec(before),
    b = decimal.exec(after);
  return (
    !!a && !!b && Number(a[2]) === Number(b[2]) && Number(a[1]) < Number(b[1])
  );
}

// Preserve the old projection in its original order. A replacement with the
// same name but a new ID must never stand in for a dropped column.
export function migrationSql(fields: Pair[]) {
  const columns: string[] = [];
  for (const { before, after } of fields) {
    if (!before) continue;
    if (!after) return;
    const name = sqlIdentifier(after.name);
    columns.push(
      before.name === after.name
        ? name
        : name + " AS " + sqlIdentifier(before.name),
    );
  }
  if (columns.length)
    return "SELECT\n  " + columns.join(",\n  ") + "\nFROM data\nLIMIT 100";
}

// Name-bound readers can break on a rename even when Iceberg's field ID
// keeps the stored values readable.
export function risks({ before, after }: Pair) {
  if (!after) return ["Column removed"];
  if (!before) return after.required ? ["Required column added"] : [];
  const reasons: string[] = [];
  if (before.name !== after.name) reasons.push("Renamed");
  if (
    before.definition !== after.definition &&
    !widening(before.type, after.type)
  )
    reasons.push("Type changed");
  if (before.required !== after.required)
    reasons.push(after.required ? "Now required" : "Now nullable");
  if (before.identifier && !after.identifier)
    reasons.push("Identifier removed");
  return reasons;
}
