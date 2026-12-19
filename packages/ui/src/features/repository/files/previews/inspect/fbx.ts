import { add, hierarchy, type Node, type Report } from "./report";

// Only inspect node headers and object connections. Binary property arrays
// contain compressed geometry and key data and can be skipped by offset.
export function fbx(bytes: Uint8Array, partial = false) {
  const decoder = new TextDecoder();
  const report: Report = { format: "FBX", rows: [] };
  const nodes = new Map<string, Node>(),
    parents = new Map<string, string>();
  const types = new Set([
    "Model",
    "Geometry",
    "Material",
    "AnimationStack",
    "AnimationLayer",
    "AnimationCurve",
  ]);
  let curves = 0,
    visited = 0;
  function record(type: string, p: string[]) {
    if (type === "C" && p[0] === "OO") {
      parents.set(p[1], p[2]);
      return;
    }
    if (!types.has(type)) return;
    const [id, raw = "", kind] = p;
    const name = raw.split("\0")[0].replace(/^\w+::/, "") || id;
    if (type === "Model") nodes.set(id, { name, detail: kind || "Model" });
    if (type === "Geometry" && kind === "Mesh")
      add(report, "Meshes", name, "Geometry · " + id);
    if (type === "Material") add(report, "Materials", name, "Material · " + id);
    if (type === "AnimationStack" || type === "AnimationLayer")
      add(
        report,
        "Animations",
        name,
        type === "AnimationStack" ? "Clip" : "Layer",
      );
    if (type === "AnimationCurve") curves++;
  }
  if (decoder.decode(bytes.subarray(0, 21)) === "Kaydara FBX Binary  \0") {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
    const version = view.getUint32(23, true);
    report.format += " · " + version;
    const width = version >= 7500 ? 8 : 4;
    const integer = (at: number) =>
      width === 8
        ? Number(view.getBigUint64(at, true))
        : view.getUint32(at, true);
    function block(at: number, end: number, depth: number) {
      while (at + 3 * width + 1 <= Math.min(end, bytes.length)) {
        const next = integer(at);
        if (!next) return;
        const count = integer(at + width),
          length = integer(at + 2 * width);
        at += width * 3;
        const size = bytes[at++];
        const tag = decoder.decode(bytes.subarray(at, at + size));
        at += size;
        const child = at + length;
        if (++visited > 150000 || next < child || next > end)
          throw new Error("Invalid or oversized FBX node table.");
        if (child > bytes.length) return;
        if (depth === 0 && (tag === "Objects" || tag === "Connections"))
          block(child, next, 1);
        else if (depth === 1 && (types.has(tag) || tag === "C")) {
          const p: string[] = [];
          for (let i = 0; i < Math.min(count, 3); i++) {
            const token = String.fromCharCode(bytes[at++]);
            if (token === "L") {
              p.push(String(view.getBigInt64(at, true)));
              at += 8;
            } else if (token === "I") {
              p.push(String(view.getInt32(at, true)));
              at += 4;
            } else if (token === "S") {
              const n = view.getUint32(at, true);
              at += 4;
              if (at + n > child) throw new Error("Invalid FBX string.");
              p.push(decoder.decode(bytes.subarray(at, at + Math.min(n, 512))));
              at += n;
            } else break;
          }
          if (p.length >= 2) record(tag, p);
        }
        at = next;
      }
    }
    block(27, partial ? Number.MAX_SAFE_INTEGER : bytes.length, 0);
  } else {
    const lines = decoder.decode(bytes).split(/\r?\n/);
    for (const line of lines) {
      const match =
        /^\s*(Model|Geometry|Material|AnimationStack|AnimationCurve|AnimationLayer):\s*(-?\d+),\s*"([^"]*)",\s*"([^"]*)"/.exec(
          line,
        );
      if (match) record(match[1], match.slice(2));
      const link = /^\s*C:\s*"OO",\s*(-?\d+),\s*(-?\d+)/.exec(line);
      if (link) parents.set(link[1], link[2]);
    }
  }
  if (curves)
    add(report, "Animations", "Animation curves", curves.toLocaleString());
  for (const [id, node] of nodes) node.parent = parents.get(id);
  hierarchy(report, nodes);
  return report;
}
