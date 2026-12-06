import { describe, expect, it } from "vitest";
import { datasetPath, pathHex } from "./model";

describe("dataset paths", () => {
  it("encodes exact UTF-8 Git paths for file links", () => {
    const encoded = pathHex("data/é.parquet");
    expect(encoded).toBe("646174612fc3a92e70617271756574");
    expect(datasetPath(encoded)).toBe(encoded);
  });

  it.each([
    "../private.parquet",
    "/data.parquet",
    "data//part.parquet",
    "a\0b",
  ])("rejects an invalid repository-relative path %s", (path) => {
    expect(() => pathHex(path)).toThrow();
  });
  it("rejects a file selector with incomplete hex bytes", () => {
    expect(datasetPath("c3a")).toBeUndefined();
  });
});
