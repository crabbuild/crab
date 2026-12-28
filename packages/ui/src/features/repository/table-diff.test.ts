import { expect, it } from "vitest";
import { compareSchema, migrationSql, risks } from "./table-diff";

const id = { id: 1, name: "id", type: "long", required: true };
const label = { id: 2, name: "label", type: "string", required: false };
const base = { fields: [id, label] };

it("matches renamed fields by ID and splits reused names into a drop and addition", () => {
  expect(
    compareSchema(base, {
      fields: [
        { ...id, name: "key" },
        { ...label, id: 3 },
      ],
    })?.fields,
  ).toMatchObject([
    { id: 1, change: "Modified" },
    { id: 2, change: "Removed" },
    { id: 3, change: "Added" },
  ]);
});

it.each([
  { fields: [id, { ...label, doc: "New description" }] },
  { fields: [id, { ...label, "initial-default": "Other" }] },
  { fields: [id, { ...label, required: true }] },
  { fields: [id, label], "identifier-field-ids": [1] },
  { fields: [{ ...id, type: "int" }, label] },
])("detects changes to field metadata %#", (schema) => {
  expect(compareSchema(base, schema)?.counts).toEqual({
    Added: 0,
    Removed: 0,
    Modified: 1,
    Unchanged: 1,
  });
});

it("detects a changed nested field within its parent", () => {
  const nested = (fields: unknown[]) => ({
    fields: [{ ...label, type: { type: "struct", fields } }],
  });
  expect(
    compareSchema(nested([id]), nested([{ ...id, name: "new_id" }]))?.counts
      .Modified,
  ).toBe(1);
});

it("ignores shifts from insertion and detects reordering of retained fields", () => {
  const inserted = { id: 3, name: "code", type: "string", required: false };
  expect(
    [
      compareSchema(base, { fields: [inserted, id, label] }),
      compareSchema(base, { fields: [inserted, label, id] }),
    ].map((result) => result?.counts.Modified),
  ).toEqual([0, 2]);
});

it.each([
  null,
  { fields: [id, id] },
  { fields: [{ name: "id", type: "int" }] },
])("rejects unavailable or ambiguous schemas %#", (schema) => {
  expect(compareSchema(base, schema)).toBeUndefined();
});

it("warns on name-bound references but allows a widening numeric change", () => {
  const changes = compareSchema(
    { fields: [{ ...id, type: "int" }, label] },
    { fields: [id, { ...label, name: "channel", required: true }] },
  );
  expect(changes?.fields.map(risks)).toEqual([[], ["Renamed", "Now required"]]);
});

it("restores name and order by ID while excluding additions", () => {
  const changes = compareSchema(base, {
    fields: [
      { ...label, name: 'new "label"' },
      { ...id, id: 5, name: "added" },
      id,
    ],
  });
  expect(migrationSql(changes!.fields)).toBe(
    'SELECT\n  "id",\n  "new ""label""" AS "label"\nFROM data\nLIMIT 100',
  );
});

it("does not alias an unrelated column into a dropped slot", () => {
  const changes = compareSchema(base, { fields: [id, { ...label, id: 5 }] });
  expect(migrationSql(changes!.fields)).toBeUndefined();
});

it.each([
  ["decimal(9, 2)", "decimal(13,2)", []],
  ["decimal(9, 2)", "decimal(13,4)", ["Type changed"]],
  ["long", "int", ["Type changed"]],
])("checks directional promotion from %s to %s", (a, b, expected) => {
  const schema = (type: string) => ({ fields: [{ ...id, type }] });
  expect(risks(compareSchema(schema(a), schema(b))!.fields[0])).toEqual(
    expected,
  );
});
