import { describe, it, expect } from "vitest";
import { lfsPaths, maxInlineTotal } from "../files/upload";
import { addSources, datasetCard } from "./publishing";

const details = {
  title: "Product reviews",
  description: "Text samples",
  license: "mit",
  language: "en, fr",
  config: "default",
};
const source = (name: string, text = "id\n1") => ({
  name,
  file: new File([text], name),
});
const train = addSources([], [source("train.csv")]);

describe("Dataset publication", () => {
  it("groups explicit paths, quotes YAML values and preserves previous prose", () => {
    const files = addSources(train, [
      source('train "2".csv'),
      source("valid/one.csv"),
      source("test.csv"),
    ]);
    const previous = "# Notes\r\n\r\nOriginal.\r\n";
    const result = datasetCard(details, files, previous);
    expect(result.splits).toEqual(3);
    expect(result.content).toContain(
      'path: ["data/train.csv","data/train \\"2\\".csv"]',
    );
    expect(result.content).toContain(
      'split: "validation"\n    path: ["data/valid/one.csv"]',
    );
    expect(result.content.endsWith(previous)).toBe(true);
  });
  it.each([
    "../bad.csv",
    ".hidden.csv",
    "bad*.csv",
    "test.CSV",
    "test.jsonl",
    "train.csv",
    "test.zip",
    "train[0].csv",
  ])("refuses ambiguous or incompatible path %s", (path) => {
    expect(() => addSources(train, [source(path)])).toThrow();
  });
  it("counts shared parent directories once against the discovery limit", () => {
    const files = Array.from({ length: 29 }, (_, i) =>
      source("nested/" + i + "/train.csv"),
    );
    const selected = addSources([], files);
    expect(() => addSources(selected, [source("more/test.csv")])).toThrow(
      /30 folders/,
    );
  });
  it("rejects empty files", () => {
    expect(() => addSources([], [source("empty.csv", "")])).toThrow(/empty/);
  });
  it.each(["all", "invalid-name", "train/test", ""])(
    "rejects invalid split %s",
    (split) => {
      expect(() => datasetCard(details, [{ ...train[0], split }], "")).toThrow(
        /split/,
      );
    },
  );
  it("refuses to shadow existing card metadata", () => {
    expect(() =>
      datasetCard(details, train, "\ufeff---\r\nlicense: mit\r\n---\r\n"),
    ).toThrow(/front matter/);
  });
  it("reserves the encoded card bytes before selecting LFS objects", () => {
    const files = Array.from({ length: 5 }, (_, i) =>
      source(i + ".csv", "a".repeat(Math.floor(maxInlineTotal / 5))),
    );
    expect(lfsPaths(files).size).toBe(0);
    const card = datasetCard(details, train, "é".repeat(100));
    expect(lfsPaths(files, card.size).size).toBe(1);
    expect(() => datasetCard(details, train, "é".repeat(461000))).toThrow(
      /900 KiB/,
    );
  });
});
