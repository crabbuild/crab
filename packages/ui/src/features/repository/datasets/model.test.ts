import { describe, expect, it } from "vitest";
import { classNameFor, datasetPath, pathHex } from "./model";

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

describe("dataset class names", () => {
  const classes = { label: ["first", "second"] };
  it("decodes declared integer IDs and preserves unknown values", () => {
    expect(classNameFor(classes, "label", 0)).toBe("first");
    expect(classNameFor(classes, "label", -1)).toBe("Unlabeled");
    for (const raw of ["0", 2, 0.5, null, false, undefined])
      expect(classNameFor(classes, "label", raw)).toBeUndefined();
    expect(classNameFor(classes, "constructor", 0)).toBeUndefined();
  });
});
