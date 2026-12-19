import { previewBytes } from "../bytes";

const TEXT_LIMIT = 12 * 1024 * 1024;
const FACE_LIMIT = 400_000;

export type Scan = {
  url: string;
  size: number;
  start: number;
  length: number;
  layout: "obj" | "ascii" | "stl" | number;
};

export type MeshData = {
  scan?: Scan;
  cad?: {
    unit: "mm" | "m";
    colors: Uint8Array;
    parts: { name: string; start: number; count: number }[];
  };
  positions: Float32Array;
  indices?: Uint32Array;
  points?: boolean;
  sample?: string;
};

export function parseTextMesh(
  text: string,
  obj: boolean,
  partial: boolean,
): MeshData {
  const vertices: number[] = [];
  const indices: number[] = [];
  let start = 0;
  while (start < text.length) {
    const end = text.indexOf("\n", start);
    if (end < 0 && partial) break;
    const line = text.slice(start, end < 0 ? undefined : end).trimStart();
    start = end < 0 ? text.length : end + 1;
    if (line.length > 65536) throw new Error("Mesh line is too long.");
    if (obj ? /^v\s/.test(line) : /^vertex\s/i.test(line)) {
      const [, x, y, z] = line.split(/\s+/, 4);
      vertices.push(Number(x), Number(y), Number(z));
      if (vertices.length >= FACE_LIMIT * 9) {
        partial = true;
        break;
      }
    } else if (obj && /^f\s/.test(line)) {
      const face = line.split("#", 1)[0].trim().split(/\s+/).slice(1);
      const count = vertices.length / 3;
      const corners = face.map((value) => {
        const index = Number(value.split("/", 1)[0]);
        const id = index < 0 ? count + index : index - 1;
        if (!Number.isInteger(id) || id < 0 || id >= count)
          throw new Error("OBJ face refers to a missing vertex.");
        return id;
      });
      if (indices.length / 3 + corners.length - 2 > FACE_LIMIT) {
        partial = true;
        break;
      }
      for (let i = 2; i < corners.length; i++)
        indices.push(corners[0], corners[i - 1], corners[i]);
    }
  }
  if (!obj && partial) vertices.length -= vertices.length % 9;
  if (!vertices.length || (!obj && vertices.length % 9))
    throw new Error("No complete mesh data in the preview.");
  return {
    positions: new Float32Array(vertices),
    indices: indices.length ? new Uint32Array(indices) : undefined,
    points: obj && !indices.length,
    sample: partial ? "Partial preview · start of file" : undefined,
  };
}

export async function loadMesh(
  url: string,
  size: number,
  obj: boolean,
  native: boolean,
): Promise<MeshData> {
  // Coalesce the first sample with the header. A second request for the
  // same native storage block would repeat verification of the whole block.
  const bands = native ? 1 : 4;
  const perSample = 131072 / bands;
  const large = size > 84 + FACE_LIMIT * 50;
  const prefix = await previewBytes(
    url,
    size,
    0,
    size <= TEXT_LIMIT
      ? size
      : obj
        ? TEXT_LIMIT
        : large
          ? 84 + perSample * 50
          : 84,
  );
  if (!obj && size >= 84) {
    const count = new DataView(prefix.buffer).getUint32(80, true);
    if (count && 84 + count * 50 === size) {
      const sections = large ? bands : 1;
      const perBand = large ? perSample : count;
      const positions = new Float32Array(perBand * sections * 9);
      for (let band = 0; band < sections; band++) {
        const first =
          sections === 1
            ? 0
            : Math.floor(((count - perBand) * band) / (sections - 1));
        const block =
          prefix.length === size || (band === 0 && large)
            ? prefix.subarray(84)
            : await previewBytes(url, size, 84 + first * 50, perBand * 50);
        const data = new DataView(block.buffer, block.byteOffset, block.length);
        for (let i = 0; i < perBand; i++)
          for (let k = 0; k < 9; k++)
            positions[(band * perBand + i) * 9 + k] = data.getFloat32(
              i * 50 + 12 + k * 4,
              true,
            );
      }
      return {
        positions,
        scan: large
          ? { url, size, start: 84, length: size - 84, layout: "stl" }
          : undefined,
        sample: large
          ? `Sample of ${count.toLocaleString()} triangles${native ? " · start of file" : ""}`
          : undefined,
      };
    }
    if (!/^\s*solid\b/i.test(new TextDecoder().decode(prefix.subarray(0, 84))))
      throw new Error("Invalid binary STL triangle count.");
  }
  const decoder = new TextDecoder();
  const more = !obj && size > TEXT_LIMIT;
  let text = decoder.decode(prefix, { stream: more });
  if (more) {
    const rest = await previewBytes(
      url,
      size,
      prefix.length,
      TEXT_LIMIT - prefix.length,
    );
    text += decoder.decode(rest);
  }
  const mesh = parseTextMesh(text, obj, size > TEXT_LIMIT);
  if (mesh.sample)
    mesh.scan = {
      url,
      size,
      start: 0,
      length: size,
      layout: obj ? "obj" : "ascii",
    };
  return mesh;
}
