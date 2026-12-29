import { mkdtempSync, writeFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { spawnSync } from "node:child_process";
import { capture, workflow } from "./quality-workflow";
import { expect, it } from "vitest";
import type { Ready, Column } from "./profile";
import { qualityGate } from "./quality-gate";
import { duplicates } from "./quality-checks";
import { qualityReport } from "./quality";

const field: Column = {
  name: "x",
  absent: 0,
  nulls: 0,
  types: { boolean: 0, number: 0, array: 0, text: 100, object: 0 },
  categories: [],
  numeric: null,
};
const data: Ready = {
  commit: "a".repeat(40),
  config: "default",
  split: "train",
  state: "ready",
  rows: 100,
  truncated: false,
  columns: [field],
};
it("uses a strict missing threshold and counts null and absent separately", () => {
  const column = {
    ...field,
    types: { ...field.types, text: 95 },
    absent: 2,
    nulls: 3,
  };
  const profile = { ...data, columns: [column] };
  expect(qualityReport(profile, "repo", 5).flagged).toBe(0);
  expect(qualityReport(profile, "repo", 1).fields[0]).toMatchObject({
    missing: 5,
    absent: 2,
    nulls: 3,
    findings: ["Missing above limit"],
  });
});
it("distinguishes partial coverage from empty data and complete checks", () => {
  expect(
    [
      data,
      { ...data, sharded: true },
      { ...data, truncated: true },
      { ...data, columns: [] },
      { ...data, rows: 0, columns: [] },
    ].map((p) => qualityReport(p, "repo", 0).status),
  ).toEqual([
    "No findings",
    "Limited coverage",
    "Limited coverage",
    "Limited coverage",
    "Empty split",
  ]);
});
it("does not infer a constant from an incomplete category list or expose values", () => {
  const result = qualityReport(
    {
      ...data,
      columns: [99, 100].map((count) => ({
        ...field,
        categories: [{ value: "private", count }],
      })),
    },
    "repo",
    0,
  );
  expect(result.fields.map((f) => f.findings)).toEqual([
    [],
    ["Constant value"],
  ]);
  expect(JSON.stringify(result)).not.toContain("private");
});
it("flags mixed types and empty fields regardless of the missing limit", () => {
  const result = qualityReport(
    {
      ...data,
      columns: [
        { ...field, types: { ...field.types, text: 99, number: 1 } },
        { ...field, types: { ...field.types, text: 0 }, nulls: 100 },
      ],
    },
    "repo",
    25,
  );
  expect(result.fields.map((f) => f.findings)).toEqual([
    ["Mixed types"],
    ["No populated values"],
  ]);
});

const baseline = qualityReport(data, "repo", 0);

it("reads list and mapped class names in ID order and rejects ambiguous IDs", () => {
  const script = `
import runpy
check = runpy.run_path("src/features/repository/datasets/check-split.py")
labels = check["labels"]
def read(names):
    return labels([{"name": "x", "dtype": {"class_label": {"names": names}}}])
for names in [["cat", "dog"], {1: "dog", 0: "cat"}, {"1": "dog", "0": "cat"}]:
    assert read(names) == {"x": ["cat", "dog"]}
encode = check["encoder"]([{"name": "items", "list": [
    {"name": "label", "dtype": {"class_label": {"names": ["cat", "dog"]}}},
    {"name": "detail", "struct": [{"name": "note", "dtype": "string"}]}
]}])
assert encode({"items": [{"label": "cat"}, {"label": "1", "detail": {}}]}) == {
    "items": [{"label": 0, "detail": None}, {"label": 1, "detail": {"note": None}}]}
assert encode({"items": [{"extra": 3}]})["items"][0]["extra"] == 3
for invalid in [{0: "cat", "0": "dog"}, {"1": "dog"}, {True: "cat"}, "cat"]:
    try:
        read(invalid)
    except SystemExit:
        continue
    raise AssertionError(invalid)
`;
  const result = spawnSync("python3", ["-I", "-c", script], {
    encoding: "utf8",
  });
  expect(result.status, result.stderr).toBe(0);
});

it("rejects class ID remapping even when every observed value stays the same", () => {
  const typed = (names: string[]) =>
    qualityReport(
      {
        ...data,
        class_names: { x: names },
        columns: [
          { ...field, types: { ...field.types, text: 0, number: 100 } },
        ],
      },
      "repo",
      0,
    );
  const approved = typed(["cat", "dog"]);
  expect(qualityGate(approved, typed(["cat", "dog"]), data.commit).passed).toBe(
    true,
  );
  expect(
    qualityGate(approved, typed(["dog", "cat"]), data.commit).failures,
  ).toEqual(["x · class labels changed"]);
});
it("detects added, removed and retyped fields and enforces the missing pp boundary", () => {
  const current = qualityReport(
    {
      ...data,
      columns: [{ ...field, nulls: 1, types: { ...field.types, text: 99 } }],
    },
    "repo",
    0,
  );
  expect(qualityGate(baseline, current, data.commit).passed).toBe(false);
  expect(qualityGate(baseline, current, data.commit, 1).passed).toBe(true);
  const drift = qualityReport(
    { ...data, columns: [{ ...field, name: "y" }] },
    "repo",
    0,
  );
  expect(qualityGate(baseline, drift, data.commit).failures).toEqual([
    "x · field removed",
    "y · field added",
  ]);
  expect(
    qualityGate(
      baseline,
      qualityReport(
        {
          ...data,
          columns: [
            { ...field, types: { ...field.types, text: 0, number: 100 } },
          ],
        },
        "repo",
        0,
      ),
      data.commit,
    ).passed,
  ).toBe(false);
});
it.each([
  { partial: true },
  { rows: 0 },
  { split: "test" },
  { repository_id: "other" },
  { commit: "b".repeat(40) },
  { fields: [baseline.fields[0], baseline.fields[0]] },
  { rows: 99 },
])("rejects mismatched or incomplete evidence %o", (invalid) => {
  expect(() =>
    qualityGate(baseline, { ...baseline, ...invalid }, data.commit),
  ).toThrow();
});
it("enforces uniqueness only with a matching complete scan", () => {
  const contract = { ...baseline, uniqueness: { field: "x", duplicates: 0 } };
  expect(() => qualityGate(contract, baseline, data.commit)).toThrow();
  expect(
    qualityGate(
      contract,
      { ...contract, uniqueness: { field: "x", duplicates: 1 } },
      data.commit,
    ).passed,
  ).toBe(false);
});
it("counts duplicates across reordered object fields without conflating large IDs", () => {
  const rows = [
    { id: 9007199254740993n, v: { a: 1, b: 2 } },
    { v: { b: 2, a: 1 }, id: 9007199254740993n },
    { id: 9007199254740992n },
    { id: 9007199254740993n },
  ].map((row, row_idx) => ({ row_idx, row }));
  expect(duplicates(rows, null)).toEqual({
    count: 1,
    examples: [{ first: 1, repeat: 2 }],
  });
  expect(duplicates(rows, "id").count).toBe(2);
});

it("runs the exact approved step against candidate files and blocks drift", () => {
  const dir = mkdtempSync(join(tmpdir(), "dataset-check-"));
  try {
    const file = "train's ${{ github.sha }}.jsonl";
    const report = qualityReport(
      {
        ...data,
        rows: 4,
        columns: [{ ...field, types: { ...field.types, text: 4 } }],
      },
      "repo",
      0,
    );
    const manifest = (files: string[]) =>
      writeFileSync(
        join(dir, "crab-datasets.json"),
        JSON.stringify({
          version: 1,
          configurations: [
            { name: "default", splits: [{ name: "train", files }] },
          ],
        }),
      );
    manifest([file]);
    const run = (rows: unknown[], unique = false) => {
      writeFileSync(
        join(dir, file),
        rows.map((row) => JSON.stringify(row)).join("\n"),
      );
      const source = workflow(
        {
          ...report,
          uniqueness: unique ? { field: "x", duplicates: 0 } : undefined,
        },
        [file],
        "daily",
        25,
        "manifest",
        50,
      );
      expect(source).not.toContain(file);
      const script = source.split("run: |\n")[1].replace(/^ {10}/gm, "");
      return spawnSync("sh", ["-e", "-c", script], {
        cwd: dir,
        encoding: "utf8",
        env: { PATH: process.env.PATH, GITHUB_SHA: "b".repeat(40) },
      });
    };
    const item = { x: "private" };
    const ok = run([item, item, item, {}]);
    expect(ok.stderr).toBe("");
    expect(ok.status).toBe(0);
    expect(JSON.parse(ok.stdout)).toMatchObject({
      commit: "b".repeat(40),
      rows: 4,
      drift: [],
    });
    expect(run([item, item]).status).toBe(0);
    expect(run([item, {}]).status).toBe(1);
    expect(run([{ x: 1 }]).status).toBe(1);
    const duplicate = run([item, item], true);
    expect(duplicate.status).toBe(1);
    expect(JSON.parse(duplicate.stdout).duplicates).toBe(1);
    expect(duplicate.stdout).not.toContain("private");
    expect(JSON.parse(run([item]).stdout).drift).toContainEqual([
      "rows",
      "decrease",
      1,
    ]);
    manifest([file, "extra.jsonl"]);
    expect(run([item, item]).stderr).toContain("Split membership");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("enforces nested types and exact class share boundaries in the downloaded check", () => {
  const dir = mkdtempSync(join(tmpdir(), "quality-drift-"));
  try {
    const file = "train.jsonl";
    const labels = { label: ["cat", "dog"] };
    const report = qualityReport(
      {
        ...data,
        rows: 4,
        class_names: labels,
        columns: [
          { ...field, types: { ...field.types, text: 0, array: 4 } },
          {
            ...field,
            name: "label",
            types: { ...field.types, text: 0, number: 4 },
          },
        ],
      },
      "repo",
      0,
    );
    const baseline = [0, 0, 1, 1].map((label, row_idx) => ({
      row_idx,
      row: { label, x: [{ "a/b": "private" }] },
    }));
    const evidence = capture(baseline, labels);
    expect(JSON.stringify(evidence)).not.toContain("private");
    for (const counts of [
      { label: [1, 1] },
      { label: [4] },
      { label: [-1, 5] },
    ]) {
      expect(() =>
        workflow(report, [file], "daily", 0, "manifest", 0, {
          ...evidence,
          counts,
          shift: 25,
        }),
      ).toThrow("Incomplete detailed checks");
    }
    const source = workflow(report, [file], "daily", 0, "manifest", 0, {
      ...evidence,
      shift: 25,
    });
    const script = source.split("run: |\n")[1].replace(/^ {10}/gm, "");
    writeFileSync(
      join(dir, "crab-datasets.json"),
      JSON.stringify({
        version: 1,
        configurations: [
          { name: "default", splits: [{ name: "train", files: [file] }] },
        ],
      }),
    );
    const run = (ids: number[], x: unknown = [{ "a/b": "other" }]) => {
      writeFileSync(
        join(dir, file),
        ids.map((label) => JSON.stringify({ label, x })).join("\n"),
      );
      return spawnSync("sh", ["-e", "-c", script], {
        cwd: dir,
        encoding: "utf8",
        env: { PATH: process.env.PATH, GITHUB_SHA: data.commit },
      });
    };
    const ok = run([0, 0, 0, 1]);
    expect(ok.status, ok.stderr).toBe(0);
    expect(JSON.parse(run([0, 0, 0, 0]).stdout).drift).toContainEqual([
      "label",
      "class share",
      1,
    ]);
    expect(run([0, 0, 0, 1], [{ "a/b": 2 }]).stderr).toContain(
      "nested field or type",
    );
    expect(run([0, 0, 0, 1], []).status).toBe(1);
    expect(run([0, 0, 0, 3]).stderr).toContain("Invalid class ID");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
