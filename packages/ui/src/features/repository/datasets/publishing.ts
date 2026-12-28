import {
  maxInlineBytes,
  selectUploads,
  type SelectedFile,
} from "../files/upload";
import { pathHex } from "./model";

export type SourceFile = SelectedFile & { split: string };
export type Details = {
  title: string;
  description: string;
  config: string;
  license: string;
  language: string;
};

export function addSources(current: SourceFile[], incoming: SelectedFile[]) {
  if (!incoming.length) throw new Error("Choose at least one data file.");
  if (current.length + incoming.length > 128)
    throw new Error("Choose up to 128 files.");
  const files = selectUploads(current, incoming, pathHex("data"));
  if (files.length !== current.length + incoming.length)
    throw new Error(
      "File names must be unique. Remove the old file before replacing it.",
    );
  const extensions = new Set<string>();
  // Discovery visits up to 32 trees, including the root and data/.
  const folders = new Set<string>();
  for (const { name, file } of files) {
    if (!file.size) throw new Error(name + " is empty.");
    // Card paths are glob patterns. Each wizard entry has to resolve to exactly
    // the file the writer selected, even in a nonempty repository.
    if (
      /[:*?\[\]{}#\x00-\x1f]/.test(name) ||
      name.split("/").some((p) => p.startsWith(".") || p !== p.trim())
    )
      throw new Error(
        "Use visible file names without control characters or glob patterns.",
      );
    for (let i = name.indexOf("/"); i >= 0; i = name.indexOf("/", i + 1))
      folders.add(name.slice(0, i));
    const ext = name.match(/\.(parquet|csv|jsonl|arrow|txt)$/)?.[1];
    if (!ext)
      throw new Error(
        "Choose CSV, JSONL, Parquet, Arrow or TXT files with lowercase extensions.",
      );
    extensions.add(ext);
  }
  if (folders.size > 30)
    throw new Error(
      "Use at most 30 folders under data/ so discovery can read every split.",
    );
  if (extensions.size !== 1)
    throw new Error("Use one file format across all splits.");
  return [
    ...current,
    ...incoming.map((item) => {
      const split = item.name
        .match(
          /(?:^|[\/_.-])(train|test|validation|dev|valid)(?=[\/_.-])/i,
        )?.[1]
        .toLowerCase();
      return {
        ...item,
        split:
          split === "test"
            ? "test"
            : !split || split === "train"
              ? "train"
              : "validation",
      };
    }),
  ];
}

export function detailsError(info: Details) {
  if (!/^[a-zA-Z0-9_][a-zA-Z0-9_-]{0,99}$/.test(info.config))
    return "Use letters, numbers, underscores or internal hyphens for the configuration.";
  if (
    info.language.trim() &&
    info.language
      .split(",")
      .some((code) => !/^[a-z]{2,3}(-[a-z0-9]+)*$/i.test(code.trim()))
  )
    return "Enter comma-separated language codes such as en, fr.";
}

export function datasetCard(
  info: Details,
  files: SourceFile[],
  previous: string,
) {
  if (!info.title.trim() || !files.length)
    throw new Error("Enter a dataset title and add data files.");
  const problem = detailsError(info);
  if (problem) throw new Error(problem);
  if (files.some((f) => !/^\w{1,100}$/.test(f.split) || f.split === "all"))
    throw new Error(
      "Use letters, numbers or underscores for split names. The split name “all” is reserved.",
    );
  if (/^\ufeff?---[ \t]*(?:\r?\n|$)/.test(previous))
    throw new Error(
      "README.md already has front matter. Edit its metadata in the file editor to preserve the existing settings.",
    );
  const groups = new Map<string, string[]>();
  for (const { name, split } of files) {
    const paths = groups.get(split) ?? [];
    paths.push("data/" + name);
    groups.set(split, paths);
  }
  const lines = ["---"];
  if (info.license.trim())
    lines.push("license: " + JSON.stringify(info.license.trim()));
  if (info.language.trim())
    lines.push(
      "language: " +
        JSON.stringify(
          info.language
            .split(",")
            .map((l) => l.trim())
            .filter(Boolean),
        ),
    );
  lines.push(
    "configs:",
    "- config_name: " + JSON.stringify(info.config),
    "  data_files:",
  );
  for (const [name, paths] of groups)
    lines.push(
      "  - split: " + JSON.stringify(name),
      "    path: " + JSON.stringify(paths),
    );
  lines.push("---", "", "# " + info.title.trim(), "");
  if (info.description.trim()) lines.push(info.description.trim(), "");
  if (previous) lines.push(previous);
  const content = lines.join("\n");
  const size = new TextEncoder().encode(content).length;
  if (size > maxInlineBytes)
    throw new Error("The combined README exceeds the 900 KiB inline limit.");
  return { content, size, splits: groups.size };
}
