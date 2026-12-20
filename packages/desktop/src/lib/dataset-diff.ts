import type { NpyPreview, NpzPreview, ParquetPreview, SafetensorsPreview } from "../ipc";

type Dataset = Pick<ParquetPreview, "kind" | "num_rows" | "num_row_groups" | "columns" | "created_by" | "row_group_stats">
  | SafetensorsPreview | NpyPreview | NpzPreview | { kind: "json"; metadata: unknown };
export type DatasetPair = { kind: "dataset"; before: Dataset | null; after: Dataset | null };

function fields(data: Dataset | null) {
  const values = new Map<string, string>();
  if (!data) return values;
  function add(key: string, value: unknown) {
    if (values.has(key)) throw new Error("Ambiguous dataset field " + key);
    values.set(key, typeof value === "string" ? value : JSON.stringify(value));
  }
  function metadata(value: unknown, path: string) {
    if (value && typeof value === "object" && !Array.isArray(value) && Object.keys(value).length) {
      for (const [key, child] of Object.entries(value)) metadata(child, path + "/" + key.replaceAll("~", "~0").replaceAll("/", "~1"));
    } else add(path, JSON.stringify(value));
  }
  if (data.kind === "parquet") {
    add("Rows", data.num_rows);
    add("Row groups", data.num_row_groups);
    add("Writer", data.created_by);
    data.columns.forEach(({ name, type, nullable }, i) => add("Column · " + name, [i + 1, type, nullable ? "nullable" : "required"].join(" · ")));
    data.row_group_stats.forEach(({ column, compression, null_count, distinct_count }, i) =>
      add("First row group · " + (i + 1) + " · " + column, compression + " · nulls " + (null_count ?? "?") + " · distinct " + (distinct_count ?? "?")));
  } else if (data.kind === "json") {
    metadata(data.metadata, "Metadata");
  } else {
    const tensors = data.kind === "npz" ? data.members : data.kind === "npy" ? [{ ...data, name: "array" }] : data.tensors;
    if (data.kind === "safetensors") {
      add("Parameters", data.total_params);
      if (data.metadata) metadata(data.metadata, "Metadata");
    }
    if (data.kind === "npy") add("Order", data.order);
    for (const t of tensors) {
      if (!t.shape || !t.dtype) throw new Error("Unreadable array header for " + t.name);
      add("Tensor · " + t.name, t.dtype + " [" + t.shape.join(" × ") + "]");
    }
  }
  return values;
}

export function datasetChanges(pair: DatasetPair) {
  const a = fields(pair.before), b = fields(pair.after);
  return Array.from(new Set([...a.keys(), ...b.keys()]))
    .filter(key => a.get(key) !== b.get(key))
    .map(key => ({ key, before: a.get(key), after: b.get(key) }));
}
