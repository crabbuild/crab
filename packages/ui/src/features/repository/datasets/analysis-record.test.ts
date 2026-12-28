import { it, expect } from "vitest";
import { analysisRecord, type AnalysisSource } from "./analysis-record";
const source: AnalysisSource = {
  repository_id: "repo",
  commit: "a".repeat(40),
  config: "default",
  split: "train",
  engine: "server",
  scan: "full",
  sql: "SELECT id FROM data ORDER BY id",
};
const data = {
  columns: ["id"],
  rows: [["9007199254740992"], ["9007199254740993"]],
  totalRows: 2,
};
it("binds results to each part of the executed source and ordered columns and rows", () => {
  const record = analysisRecord(source, data);
  expect(record.sha256).toMatch(/^[a-f0-9]{64}$/);
  expect(JSON.stringify(record)).not.toContain("9007199254740993");
  expect(analysisRecord({ ...source }, { ...data })).toEqual(record);
  for (const key of Object.keys(source))
    expect(analysisRecord({ ...source, [key]: "other" }, data).sha256).not.toBe(
      record.sha256,
    );
  expect(
    analysisRecord(source, { ...data, rows: [...data.rows].reverse() }).sha256,
  ).not.toBe(record.sha256);
  expect(
    analysisRecord(source, { ...data, columns: ["other"] }).sha256,
  ).not.toBe(record.sha256);
});
it.each([NaN, Infinity, 9007199254740992, { id: "12" }, [1, 2]])(
  "refuses ambiguous values %o",
  (value) => {
    expect(() =>
      analysisRecord(source, { ...data, rows: [[value]], totalRows: 1 }),
    ).toThrow(/scalar/);
  },
);
it("does not report a capped preview as a complete result", () => {
  expect(() => analysisRecord(source, { ...data, note: "capped" })).toThrow(
    /capped/,
  );
});
