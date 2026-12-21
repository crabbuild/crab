import { expect, it } from "vitest";
import {
  droppedFiles,
  lfsPaths,
  maxFiles,
  maxInlineBytes,
  selectUploads,
} from "./upload";

function selection(name: string, size = 1) {
  const file = new File([], name.split("/").at(-1)!);
  Object.defineProperty(file, "size", { value: size });
  return { name, file };
}

it("moves only files over the inline limit to LFS", () => {
  expect([
    ...lfsPaths([
      selection("small", maxInlineBytes),
      selection("large", maxInlineBytes + 1),
    ]),
  ]).toEqual(["large"]);
});

it("moves the largest eligible file first when a folder exceeds the inline budget", () => {
  const files = [
    selection(".gitattributes", maxInlineBytes),
    selection("data", maxInlineBytes - 1),
    ...[1, 2, 3].map((n) => selection(String(n), 850 * 1024)),
  ];
  expect([...lfsPaths(files)]).toEqual(["data"]);
});

it.each([
  "a/../file",
  "a/.git/file",
  "/a",
  "a//b",
  "a/./b",
  "a/\\b",
  "界".repeat(86),
])("refuses an invalid relative path %s", (name) => {
  expect(() => selectUploads([], [selection(name)], "")).toThrow(
    "Invalid repository path",
  );
});
it("counts the destination directory in the path limit", () => {
  expect(() =>
    selectUploads([], [selection("child")], "61".repeat(1020)),
  ).toThrow("Invalid repository path");
});
it("rejects folder and file collisions across separate selections", () => {
  expect(() =>
    selectUploads([selection("data/bin")], [selection("data")], ""),
  ).toThrow("both a file and a folder");
});
it("accepts 1,000 nested files including a multi-GiB LFS object", () => {
  const rows = Array.from({ length: 999 }, (_, index) =>
    selection(`data/${index}`),
  );
  const files = selectUploads(
    rows,
    [selection("data/large.bin", 5 * 1024 ** 3 + 1)],
    "",
  );
  expect([...lfsPaths(files)]).toEqual(["data/large.bin"]);
});
it("rejects an oversized selection as a whole", () => {
  expect(() =>
    selectUploads(
      [],
      Array.from({ length: maxFiles + 1 }, (_, n) => selection(String(n))),
      "",
    ),
  ).toThrow("1,000 files");
});

it("drains each dropped directory reader and preserves nested names across batches", async () => {
  const file = {
    name: "same",
    isFile: true,
    file: (resolve: (file: File) => void) =>
      resolve(new File(["text"], "same")),
  };
  function directory(name: string, ...batches: unknown[][]) {
    return {
      name,
      isDirectory: true,
      createReader: () => ({
        readEntries: (resolve: (entries: unknown[]) => void) =>
          resolve(batches.shift() ?? []),
      }),
    };
  }
  const top = directory(
    "docs",
    [file],
    [directory("nested", [file]), directory(".git", [file])],
  );
  const transfer = {
    items: [{ kind: "file", webkitGetAsEntry: () => top }],
  } as unknown as DataTransfer;
  expect((await droppedFiles(transfer)).map((row) => row.name)).toEqual([
    "docs/same",
    "docs/nested/same",
  ]);
});
