import { add, hierarchy, type Node, type Report } from "./report";

export function prefab(bytes: Uint8Array, partial: boolean) {
  const report: Report = { format: "Unity Prefab", rows: [] };
  const text = new TextDecoder().decode(bytes);
  const docs = text.split(/^--- !u!/m);
  if (docs.length === 1)
    throw new Error(
      "Expected a Unity text prefab. Save with Force Text serialization.",
    );
  const objects = new Map<string, Node>(),
    transforms = new Map<string, string>();
  const links = new Map<string, string>();
  const dependencies = new Map<string, Set<string>>();
  const classes = new Map<string, number>();
  for (const doc of docs.slice(1, 10001)) {
    const match = /^\d+ &(-?\d+).*\r?\n(\w+):/.exec(doc);
    if (!match) continue;
    const [, id, kind] = match;
    classes.set(kind, (classes.get(kind) ?? 0) + 1);
    if (kind === "GameObject") {
      const name = /^  m_Name: (.*)$/m.exec(doc)?.[1] || id;
      objects.set(id, { name, detail: "GameObject · " + id });
    } else if (kind === "Transform" || kind === "RectTransform") {
      const owner = /m_GameObject: \{fileID: (-?\d+)/.exec(doc)?.[1];
      const parent = /m_Father: \{fileID: (-?\d+)/.exec(doc)?.[1];
      if (owner) {
        transforms.set(id, owner);
        if (parent) links.set(owner, parent);
      }
    }
    for (const [, guid] of doc.matchAll(/\bguid:\s*([\da-f]{32})\b/gi)) {
      if (/^0+$/.test(guid)) continue;
      if (!dependencies.has(guid)) dependencies.set(guid, new Set());
      dependencies.get(guid)!.add(kind);
    }
  }
  for (const [id, parent] of links) {
    const node = objects.get(id);
    if (node) node.parent = transforms.get(parent);
  }
  hierarchy(report, objects);
  for (const [name, count] of classes)
    add(report, "Components", name, count.toLocaleString() + " serialized");
  for (const [guid, uses] of dependencies)
    add(report, "Dependencies", guid, [...uses].join(", "));
  if (partial || docs.length > 10001)
    report.note =
      "Partial prefab · inspecting the first 8 MiB and up to 10,000 records.";
  return report;
}

// FPackageFileSummary has version-dependent fields before each table. Read only
// the saved summary and local names. Never mount packages or follow references.
export function unreal(bytes: Uint8Array, map: boolean): Report {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  let offset = 0;
  const read = () => {
    const n = view.getInt32(offset, true);
    offset += 4;
    return n;
  };
  function string() {
    const length = read();
    const end = offset + Math.abs(length) * (length < 0 ? 2 : 1);
    if (end > bytes.length || Math.abs(length) > 65536)
      throw new Error("Invalid or incomplete Unreal string.");
    const text = new TextDecoder(length < 0 ? "utf-16le" : "utf-8").decode(
      bytes.subarray(offset, end),
    );
    offset = end;
    return text.replace(/\0$/, "");
  }
  if (read() >>> 0 !== 0x9e2a83c1)
    throw new Error("Expected an Unreal package header.");
  const legacy = read();
  if (legacy > -6 || legacy < -9)
    throw new Error("Unsupported Unreal package version.");
  read();
  const v4 = read(),
    v5 = legacy <= -8 ? read() : 0;
  const report: Report = {
    format: map ? "Unreal Engine map" : "Unreal Engine asset",
    rows: [],
  };
  add(
    report,
    "Package",
    "File version",
    v4 ? "UE4 " + v4 + (v5 ? " · UE5 " + v5 : "") : "Unversioned",
  );
  read();
  if (v5 >= 1016) offset += 24;
  const custom = read();
  if (custom < 0 || custom > 4096)
    throw new Error("Invalid Unreal custom version count.");
  offset += custom * 20;
  if (v5 < 1016) read();
  const name = string(),
    flags = read() >>> 0;
  if (name) add(report, "Package", "Package", name);
  add(report, "Package", "Flags", "0x" + flags.toString(16).padStart(8, "0"));
  const count = read(),
    names = read();
  if (count < 0 || names < 0) throw new Error("Invalid Unreal name table.");
  add(report, "Package", "Names", count.toLocaleString());
  let table = 0,
    imports = 0,
    importOffset = 0,
    softCount = 0,
    softOffset = 0;
  if (v4 >= 510) {
    if (v5 >= 1008) offset += 8;
    if (!(flags & 0x80000000) && v4 >= 516) string();
    offset += 8;
    add(report, "Package", "Exports", String(read()));
    read();
    imports = read();
    importOffset = read();
    add(report, "Package", "Imports", String(imports));
    if (v5 >= 1015) offset += 16;
    if (v5 >= 1014) offset += 4;
    offset += 4;
    softCount = read();
    softOffset = read();
    offset += 4;
    table = read();
  } else
    report.note =
      "Version-specific tables unavailable. Paths are candidates from the name table.";
  offset = names;
  const namesByIndex: string[] = [];
  for (let i = 0; i < Math.min(count, 100000); i++) {
    if (offset + 4 > bytes.length) break;
    const length = view.getInt32(offset, true);
    if (offset + 4 + Math.abs(length) * (length < 0 ? 2 : 1) > bytes.length)
      break;
    namesByIndex.push(string());
    if (!v4 || v4 >= 504) offset += 4;
  }
  if (namesByIndex.length < count)
    report.note =
      "Partial name table. Some references are outside the preview.";
  const paths = new Map<string, string>();
  function reference(value: string | undefined, kind: string) {
    if (value && value !== name && /^\/[\w.-]+\//.test(value))
      paths.set(value, kind);
  }
  // FObjectImport adds the owning package for editor builds and an
  // optional-resource flag in UE5. FName is a name index and instance number.
  const hasPackage = v4 >= 520 && !(flags & 0x80000000);
  const stride = 28 + (hasPackage ? 8 : 0) + (v5 >= 1003 ? 4 : 0);
  for (let i = 0; i < Math.min(imports, 100000); i++) {
    const at = importOffset + i * stride;
    if (at + stride > bytes.length) break;
    reference(namesByIndex[view.getInt32(at + 20, true)], "Imported package");
    if (hasPackage)
      reference(namesByIndex[view.getInt32(at + 28, true)], "Import owner");
  }
  if (v4 >= 514 && softOffset > 0) {
    for (let i = 0; i < Math.min(softCount, 100000); i++) {
      const at = softOffset + i * 8;
      if (at + 8 > bytes.length) break;
      reference(
        namesByIndex[view.getInt32(at, true)],
        "Soft package reference",
      );
    }
  }
  if (v4 < 510)
    for (const value of namesByIndex) reference(value, "Path in name table");
  for (const [path, kind] of paths) add(report, "Dependencies", path, kind);
  if (table > 0 && table + 4 <= bytes.length) {
    offset = table;
    const total = read();
    for (let i = 0; i < Math.min(64, total); i++) {
      const type = string(),
        asset = string(),
        pos = read();
      add(report, "Objects", asset, type);
      if (report.thumbnail || pos < 0 || pos + 12 > bytes.length) continue;
      const w = view.getInt32(pos, true),
        h = Math.abs(view.getInt32(pos + 4, true)),
        length = view.getInt32(pos + 8, true);
      if (
        w <= 0 ||
        h <= 0 ||
        w > 2048 ||
        h > 2048 ||
        length <= 0 ||
        length > 2 ** 20 ||
        pos + 12 + length > bytes.length
      )
        continue;
      const start = pos + 12;
      if (
        view.getUint32(start) === 0x89504e47 ||
        view.getUint16(start) === 0xffd8
      )
        report.thumbnail = bytes.slice(start, start + length);
    }
  }
  return report;
}
