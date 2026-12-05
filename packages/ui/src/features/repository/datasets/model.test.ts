import { describe, expect, it } from "vitest";
import { parseDatasetManifest, pathHex } from "./model";

function manifest(files: string[]) {
  return JSON.stringify({
    version: 1,
    card: "README.md",
    configurations: [{ name: "default", splits: [{ name: "train", files }] }],
  });
}

describe("dataset manifests", () => {
  it("retains the order and exact Git paths of a Parquet split", () => {
    const files = ["data/échantillon.parquet", "data/00.parquet"];
    const { card, configurations } = parseDatasetManifest(manifest(files));
    expect(card).toBe(pathHex("README.md"));
    expect(configurations[0].splits[0].files).toEqual(files.map(pathHex));
  });

  it.each([
    ["path traversal", ["../private.parquet"]],
    ["duplicate shards", ["a.parquet", "a.parquet"]],
    ["mixed formats", ["a.parquet", "b.sqlite"]],
    ["unsupported data", ["model.bin"]],
    ["empty split", []],
  ])("rejects %s", (_, files) => {
    expect(() => parseDatasetManifest(manifest(files))).toThrow();
  });
});
