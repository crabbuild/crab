import { previewChunks } from "../bytes";
import type { MeshData, Scan } from "./mesh";

// A contiguous sample can show only a slice of a spatially ordered model.
// An explicit scan streams each record once, retaining a bounded point cloud.
export async function scanShape(
  scan: Scan,
  progress: (percent: number) => void,
): Promise<MeshData> {
  const { url, size, start, length, layout } = scan;
  const limit = 300_000;
  const positions = new Float32Array(limit * 3);
  let seen = 0,
    read = 0,
    percent = 0;
  function point(x: number, y: number, z: number) {
    // Reservoir sampling avoids a vertex count pass on text meshes and
    // fixed-stride aliasing on regular grids.
    const index = seen < limit ? seen : Math.floor(Math.random() * (seen + 1));
    seen++;
    if (index >= limit) return;
    positions[index * 3] = x;
    positions[index * 3 + 1] = y;
    positions[index * 3 + 2] = z;
  }
  const decoder = new TextDecoder();
  let line = "",
    carry = new Uint8Array(0);
  const vertex = layout === "obj" ? /^\s*v\s+/ : /^\s*vertex\s+/i;
  function parseLine(value: string) {
    if (value.length > 65536) throw new Error("Mesh line is too long.");
    if (!vertex.test(value)) return;
    const [, x, y, z] = value.trimStart().split(/\s+/, 4);
    point(Number(x), Number(y), Number(z));
  }
  for await (const chunk of previewChunks(url, size, start, length)) {
    read += chunk.length;
    if (layout === "obj" || layout === "ascii") {
      const text = line + decoder.decode(chunk, { stream: true });
      let at = 0,
        end;
      while ((end = text.indexOf("\n", at)) !== -1) {
        parseLine(text.slice(at, end));
        at = end + 1;
      }
      line = text.slice(at);
      if (line.length > 65536) throw new Error("Mesh line is too long.");
    } else {
      const bytes = new Uint8Array(carry.length + chunk.length);
      bytes.set(carry);
      bytes.set(chunk, carry.length);
      const data = new DataView(bytes.buffer);
      const stride = layout === "stl" ? 50 : layout;
      let at = 0;
      // The final interleaved glTF position may omit trailing attributes.
      while (
        at + (read === length && layout !== "stl" ? 12 : stride) <=
        bytes.length
      ) {
        const offset = at + (layout === "stl" ? 12 : 0);
        point(
          data.getFloat32(offset, true),
          data.getFloat32(offset + 4, true),
          data.getFloat32(offset + 8, true),
        );
        at += stride;
      }
      carry = bytes.slice(at);
    }
    const next = Math.floor((read / length) * 100);
    if (next > percent) {
      percent = next;
      progress(percent);
    }
  }
  if (line) parseLine(line + decoder.decode());
  const result = positions.subarray(0, Math.min(seen, limit) * 3);
  if (!seen || !result.every(Number.isFinite))
    throw new Error("No valid positions in this model.");
  return {
    positions: result,
    points: true,
    sample:
      typeof layout === "number"
        ? "Scanned positions · first primitive, local space"
        : "Scanned positions · entire file",
  };
}
