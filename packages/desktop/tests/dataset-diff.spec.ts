import { expect, it } from "vitest";
import { datasetChanges, type DatasetPair } from "../src/lib/dataset-diff";

it("matches columns by name and reports row, type, order and nullability changes", () => {
  const before = {
    kind: "parquet" as const, num_rows: 11, num_row_groups: 1, created_by: null, row_group_stats: [],
    columns: [{ name: "id", type: "Int32", nullable: false }, { name: "old", type: "Utf8", nullable: true }],
  };
  const after = { ...before, num_rows: 12, columns: [
    { name: "new", type: "Utf8", nullable: true }, { name: "id", type: "Int64", nullable: true },
  ] };
  expect(datasetChanges({ kind: "dataset", before, after })).toEqual([
    { key: "Rows", before: "11", after: "12" },
    { key: "Column · id", before: "1 · Int32 · required", after: "2 · Int64 · nullable" },
    { key: "Column · old", before: "2 · Utf8 · nullable", after: undefined },
    { key: "Column · new", before: undefined, after: "1 · Utf8 · nullable" },
  ]);
});

it("compares tensor shape and dtype, independent of serialization order", () => {
  const embedding = { name: "embedding", dtype: "F16", shape: [3, 2], nbytes: 12 };
  const bias = { name: "bias", dtype: "I8", shape: [4], nbytes: 4 };
  const before = { kind: "safetensors" as const, tensors: [embedding, bias], tensor_count: 2, header_bytes: 50,
    total_params: "10", total_bytes: "16", metadata: null, dtype_histogram: {} };
  const after = { ...before, tensors: [bias, { ...embedding, dtype: "BF16", shape: [2, 3] }] };
  expect(datasetChanges({ kind: "dataset", before, after })).toEqual([
    { key: "Tensor · embedding", before: "F16 [3 × 2]", after: "BF16 [2 × 3]" },
  ]);
});

it("distinguishes missing fields, literal path separators, numeric strings and nulls", () => {
  const json = (metadata: unknown): DatasetPair["before"] => ({ kind: "json", metadata });
  const before = json({ a: { b: 1 }, "a/b": null });
  const after = json({ a: { b: "1" } });
  expect(datasetChanges({ kind: "dataset", before, after })).toEqual([
    { key: "Metadata/a/b", before: "1", after: '"1"' },
    { key: "Metadata/a~1b", before: "null", after: undefined },
  ]);
});
