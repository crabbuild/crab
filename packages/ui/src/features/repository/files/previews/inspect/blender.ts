import { Gunzip } from "fflate";
import { Decompress } from "fzstd";
import { add, hierarchy, type Node, type Report } from "./report";

function unpack(bytes: Uint8Array) {
  const signature = new DataView(
    bytes.buffer,
    bytes.byteOffset,
    bytes.length,
  ).getUint32(0);
  if (signature !== 0x28b52ffd && signature >>> 16 !== 0x1f8b) return bytes;
  const pieces: Uint8Array[] = [];
  let size = 0;
  function receive(chunk: Uint8Array) {
    size += chunk.length;
    if (size > 64 * 1024 ** 2)
      throw new Error("Blender expansion exceeds 64 MiB.");
    pieces.push(chunk.slice());
  }
  const stream =
    signature === 0x28b52ffd ? new Decompress(receive) : new Gunzip(receive);
  for (let i = 0; i < bytes.length; i += 65536)
    stream.push(bytes.subarray(i, i + 65536), i + 65536 >= bytes.length);
  const output = new Uint8Array(size);
  let offset = 0;
  for (const part of pieces) {
    output.set(part, offset);
    offset += part.length;
  }
  return output;
}

// DNA1 describes the saved build's field layout. Pointer values here are
// opaque block identifiers, never offsets into the input.
export function blender(input: Uint8Array) {
  const bytes = unpack(input);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  const decoder = new TextDecoder();
  const text = (at: number, size: number) =>
    decoder.decode(bytes.subarray(at, at + size)).split("\0")[0];
  const header = text(0, 17);
  const modern = /^BLENDER17-01v\d{4}/.test(header);
  if (!modern && !/^BLENDER[-_]v\d{3}/.test(header))
    throw new Error("Expected a little-endian Blender file.");
  const pointer = header[7] === "_" ? 4 : 8;
  const u32 = (at: number) => view.getUint32(at, true);
  const key = (at: number) =>
    String(pointer === 8 ? view.getBigUint64(at, true) : u32(at));
  const blocks: { code: string; id: string; at: number; size: number }[] = [];
  let dna = 0;
  for (let at = modern ? 17 : 12; at + 8 <= bytes.length; ) {
    const code = text(at, 4);
    if (code === "ENDB") break;
    const size = modern
      ? Number(view.getBigUint64(at + 16, true))
      : u32(at + 4);
    const id = key(at + 8);
    at += modern ? 32 : 16 + pointer;
    if (at + size > bytes.length)
      throw new Error("Incomplete Blender data block.");
    if (code === "DNA1") dna = at;
    if (["OB", "ME", "MA", "AC", "SC", "GR"].includes(code))
      blocks.push({ code, id, at, size });
    if (blocks.length > 50000) throw new Error("Too many Blender objects.");
    at += size;
  }
  if (!dna || text(dna, 8) !== "SDNANAME")
    throw new Error("Missing Blender DNA schema.");
  let cursor = dna + 8;
  const short = () => {
    const n = view.getUint16(cursor, true);
    cursor += 2;
    return n;
  };
  const count = () => {
    const n = u32(cursor);
    cursor += 4;
    if (n > 100000) throw new Error("Oversized Blender schema.");
    return n;
  };
  function strings() {
    const result: string[] = [];
    for (let i = count(); i; i--) {
      const end = bytes.indexOf(0, cursor);
      if (end < 0 || end - cursor > 1024)
        throw new Error("Invalid Blender DNA string.");
      result.push(text(cursor, end - cursor));
      cursor = end + 1;
    }
    cursor = (cursor + 3) & ~3;
    cursor += 4;
    return result;
  }
  const names = strings(),
    types = strings();
  const sizes = types.map(short);
  cursor = ((cursor + 3) & ~3) + 4;
  const fields = new Map<string, number>();
  for (let n = count(); n; n--) {
    const type = types[short()];
    let offset = 0;
    for (let j = short(); j; j--) {
      const index = short(),
        name = names[short()];
      if (!name || !types[index]) throw new Error("Invalid Blender field.");
      if (["ID", "Object", "Mesh", "bAction"].includes(type))
        fields.set(type + "." + name.replace(/^\*|\[.*$/g, ""), offset);
      let length = name.includes("*") ? pointer : sizes[index];
      for (const dim of name.matchAll(/\[(\d+)\]/g)) length *= Number(dim[1]);
      offset += length;
    }
  }
  const nameOffset = fields.get("ID.name");
  if (nameOffset === undefined) throw new Error("Missing Blender ID names.");
  const version = header.slice(modern ? 13 : 9, modern ? 17 : 12);
  const report: Report = {
    format:
      "Blender · " + version.slice(0, -2) + "." + Number(version.slice(-2)),
    rows: [],
  };
  const nodes = new Map<string, Node>();
  const ids = new Map<string, string>();
  for (const { code, id, at, size } of blocks) {
    if (nameOffset + 2 > size) throw new Error("Invalid Blender ID length.");
    const name = text(at + nameOffset, Math.min(258, size - nameOffset)).slice(
      2,
      258,
    );
    ids.set(id, name);
    const field = (key: string) => {
      const off = fields.get(key);
      return off !== undefined && off + pointer <= size ? at + off : undefined;
    };
    if (code === "OB") {
      const parent = field("Object.parent"),
        data = field("Object.data");
      nodes.set(id, {
        name,
        parent: (parent && key(parent)) || undefined,
        detail: data ? key(data) : "0",
      });
    }
    if (code === "ME") {
      const v = field("Mesh.verts_num") ?? field("Mesh.totvert"),
        f = field("Mesh.faces_num") ?? field("Mesh.totpoly");
      add(
        report,
        "Meshes",
        name,
        v && f ? u32(v) + " vertices · " + u32(f) + " faces" : "Mesh",
      );
    }
    if (code === "MA") add(report, "Materials", name, "Material");
    if (code === "AC") add(report, "Animations", name, "Action");
    if (code === "SC" || code === "GR")
      add(report, "Collections", name, code === "SC" ? "Scene" : "Collection");
  }
  for (const node of nodes.values())
    node.detail = ids.get(node.detail) ?? "Object";
  hierarchy(report, nodes);
  return report;
}
