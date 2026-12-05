import { displayHex } from "@/lib/api";
import { queryFormat } from "../files/previews/data/query";

export const MANIFEST_PATH = "crab-datasets.json";
const MAX_SPLIT_FILES = 128;

type Split = { name: string; files: string[] };
type Configuration = { name: string; splits: Split[] };
export type DatasetManifest = {
  card?: string;
  configurations: Configuration[];
};

function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("Expected an object in the dataset manifest.");
  return value as Record<string, unknown>;
}

function namedEntries<T>(
  value: unknown,
  label: string,
  parse: (name: string, entry: Record<string, unknown>) => T,
) {
  if (!Array.isArray(value) || !value.length)
    throw new Error(`Declare at least one ${label} in the dataset manifest.`);
  const names = new Set<string>();
  return value.map((item: unknown) => {
    const entry = object(item);
    const name = entry.name;
    if (
      typeof name !== "string" ||
      !name ||
      name.length > 100 ||
      name !== name.trim() ||
      /[\x00-\x1f\x7f]/.test(name) ||
      names.has(name)
    )
      throw new Error(`Each ${label} needs a unique name of 1–100 characters.`);
    names.add(name);
    return parse(name, entry);
  });
}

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

export function parseDatasetManifest(text: string): DatasetManifest {
  const manifest = object(JSON.parse(text));
  if (manifest.version !== 1)
    throw new Error("The dataset manifest must declare version 1.");
  return {
    card: manifest.card === undefined ? undefined : pathHex(manifest.card),
    configurations: namedEntries(
      manifest.configurations,
      "configuration",
      (name, config) => ({
        name,
        splits: namedEntries(config.splits, "split", (name, split) => {
          if (
            !Array.isArray(split.files) ||
            !split.files.length ||
            split.files.length > MAX_SPLIT_FILES
          )
            throw new Error(
              `Split "${name}" must list 1–${MAX_SPLIT_FILES} files.`,
            );
          const files = split.files.map(pathHex);
          const formats = files.map((file) => queryFormat(displayHex(file)));
          if (
            new Set(files).size !== files.length ||
            !formats[0] ||
            (files.length > 1 && formats.some((format) => format !== "parquet"))
          )
            throw new Error(
              `Split "${name}" must list one queryable file or distinct Parquet files.`,
            );
          return { name, files };
        }),
      }),
    ),
  };
}

export function datasetPath(value: string | null) {
  return value && /^(?:[0-9a-f]{2}){1,4096}$/.test(value) ? value : undefined;
}
