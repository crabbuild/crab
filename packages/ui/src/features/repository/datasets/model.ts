export const MANIFEST_PATH = "crab-datasets.json";
export type FilterKind = "text" | "boolean" | "number" | "null";
export type FilterSeed = { column: string; kind: FilterKind };

export function classNameFor(
  classes: Record<string, string[]> | undefined,
  column: string,
  value: unknown,
) {
  if (
    !classes ||
    !Object.hasOwn(classes, column) ||
    typeof value !== "number" ||
    !Number.isInteger(value)
  )
    return;
  return value === -1 ? "Unlabeled" : classes[column][value];
}

export type DatasetSplit = {
  config: string;
  split: string;
  files: string[];
  viewer: boolean;
  sharded?: boolean;
  lance?: { format: "lance"; path: string; table_version: string };
};

export type DatasetManifest = {
  tags?: string[];
  commit: string;
  card: string | null;
  definition: "manifest" | "readme" | "layout";
  imported: boolean;
  splits: DatasetSplit[];
};

export function pathHex(value: unknown) {
  if (
    typeof value !== "string" ||
    value.split("/").some((part) => !part || part === "." || part === "..") ||
    value.includes("\0")
  )
    throw new Error(
      "Use a repository-relative file path in the dataset manifest.",
    );
  const bytes = new TextEncoder().encode(value);
  if (
    bytes.length > 4096 ||
    new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes) !== value
  )
    throw new Error(
      "Dataset manifest paths must be valid UTF-8 up to 4096 bytes.",
    );
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}

export function datasetPath(value: string | null) {
  return value && /^(?:[0-9a-f]{2}){1,4096}$/.test(value) ? value : undefined;
}
