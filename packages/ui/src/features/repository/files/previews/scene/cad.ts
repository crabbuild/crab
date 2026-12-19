import ifcWasm from "web-ifc/web-ifc.wasm?url";
import { previewBytes, previewChunks } from "../bytes";
import { draftPoints, sampleBytes, surfaceLimitMiB } from "./draft";
import type { MeshData } from "./mesh";

const MIB = 1024 ** 2;
const complexity =
  "Model exceeds the preview geometry budget. Export a smaller assembly or download the original.";

// Keep a single draw call even for thousands of occurrences. Ranges let the
// viewer isolate a product without retaining the converter or copying its mesh.
class Assembly {
  readonly parts: NonNullable<MeshData["cad"]>["parts"] = [];
  positions = new Float32Array(3072);
  colors = new Uint8Array(3072);
  indices = new Uint32Array(3072);
  vertices = 0;
  count = 0;

  add(
    values: Float32Array,
    faces: Uint32Array,
    matrix: ArrayLike<number>,
    color?: readonly number[],
    unit?: number,
  ) {
    if (!faces.length) return;
    const stride = unit === undefined ? 6 : 3;
    const n = values.length / stride;
    const end = this.vertices + n;
    const length = this.count + faces.length;
    if (
      !Number.isInteger(n) ||
      faces.length % 3 ||
      end > 2_000_000 ||
      length > 4_500_000
    )
      throw new Error(complexity);
    if (end * 3 > this.positions.length) {
      const size = Math.min(
        6_000_000,
        Math.max(end * 3, this.positions.length * 2),
      );
      const positions = new Float32Array(size);
      const colors = new Uint8Array(size);
      positions.set(this.positions);
      colors.set(this.colors);
      this.positions = positions;
      this.colors = colors;
    }
    if (length > this.indices.length) {
      const indices = new Uint32Array(
        Math.min(4_500_000, Math.max(length, this.indices.length * 2)),
      );
      indices.set(this.indices);
      this.indices = indices;
    }
    const [r, g, b] = (color ?? [0.15, 0.35, 0.59]).map((c) =>
      Math.round(255 * Math.min(1, Math.max(0, c))),
    );
    const p = this.positions;
    for (
      let i = 0, j = this.vertices * 3;
      i < values.length;
      i += stride, j += 3
    ) {
      // Both transforms are column-major. web-ifc maps directly into
      // Y-up metres. STEP placements operate on Z-up metre coordinates.
      const scale = unit ?? 1;
      const x = values[i] * scale,
        y = values[i + 1] * scale,
        z = values[i + 2] * scale;
      const m = matrix;
      const worldX = m[0] * x + m[4] * y + m[8] * z + m[12];
      const worldY = m[1] * x + m[5] * y + m[9] * z + m[13];
      const worldZ = m[2] * x + m[6] * y + m[10] * z + m[14];
      p[j] = unit === undefined ? worldX : worldX * 1000;
      p[j + 1] = unit === undefined ? worldY : worldZ * 1000;
      p[j + 2] = unit === undefined ? worldZ : -worldY * 1000;
      this.colors[j] = r;
      this.colors[j + 1] = g;
      this.colors[j + 2] = b;
    }
    for (const index of faces) {
      if (!Number.isInteger(index) || index < 0 || index >= n)
        throw new Error("Invalid CAD face.");
      this.indices[this.count++] = this.vertices + index;
    }
    this.vertices = end;
  }

  part(name: string, start: number) {
    if (this.count === start) return;
    if (this.parts.length >= 50000) throw new Error(complexity);
    this.parts.push({
      name: name.slice(0, 128),
      start,
      count: this.count - start,
    });
  }

  finish(unit: "m" | "mm"): MeshData {
    if (!this.count)
      throw new Error(
        "No surfaces to display. Check the format or export a solid or surface model.",
      );
    return {
      positions: this.positions.subarray(0, this.vertices * 3),
      indices: this.indices.subarray(0, this.count),
      cad: {
        unit,
        parts: this.parts,
        colors: this.colors.subarray(0, this.vertices * 3),
      },
    };
  }
}

async function readIfc(bytes: Uint8Array) {
  const { IfcAPI, GEOM_TRIANGLES } = await import("web-ifc");
  const api = new IfcAPI();
  await api.Init(() => new URL(ifcWasm, self.location.href).href, true);
  const id = api.OpenModel(bytes, {
    COORDINATE_TO_ORIGIN: true,
    CIRCLE_SEGMENTS: 24,
    MEMORY_LIMIT: 512 * MIB,
  });
  if (id < 0) throw new Error("Cannot open this IFC model.");
  const result = new Assembly();
  let percent = -1;
  try {
    api.StreamAllMeshes(id, (mesh, index, total) => {
      const next = Math.floor((index * 100) / total);
      if (next > percent) {
        percent = next;
        self.postMessage(`Building IFC geometry · ${next}%`);
      }
      const start = result.count;
      const type = api.GetNameFromTypeCode(api.GetLineType(id, mesh.expressID));
      for (let i = 0; i < mesh.geometries.size(); i++) {
        const placed = mesh.geometries.get(i);
        if (placed.geomType !== GEOM_TRIANGLES) continue;
        const geom = api.GetGeometry(id, placed.geometryExpressID);
        try {
          const v = api.GetVertexArray(
            geom.GetVertexData(),
            geom.GetVertexDataSize(),
          );
          const faces = api.GetIndexArray(
            geom.GetIndexData(),
            geom.GetIndexDataSize(),
          );
          const { x, y, z } = placed.color;
          const color = placed.hasColor
            ? [x, y, z]
            : type === "IFCSLAB"
              ? [0.5, 0.56, 0.63]
              : undefined;
          result.add(v, faces, placed.flatTransformation, color);
        } finally {
          geom.delete();
        }
      }
      result.part(`${type} #${mesh.expressID}`, start);
    });
    return result.finish("m");
  } finally {
    api.CloseModel(id);
  }
}

async function readMechanical(bytes: Uint8Array, step: boolean) {
  const { parseSTEP, parseIGES, Tessellator } =
    await import("@margoengine/brep");
  const parse = step ? parseSTEP : parseIGES;
  const model = parse(bytes, { maxInstances: 50000 });
  if (model.bodies.reduce((sum, body) => sum + body.faces.length, 0) > 250_000)
    throw new Error(complexity);
  const kernel = new Tessellator(model.file, model.faceColors, {
    relativeDeflection: 0.001,
    angle: 0.3,
    maxFaceVertices: 20000,
  });
  const result = new Assembly();
  // A unique body can release its temporary positions, normals and face
  // table as soon as the viewer geometry has been assembled.
  const remaining = new Uint32Array(model.bodies.length);
  for (const instance of model.instances) remaining[instance.body]++;
  const meshes = new Map<number, ReturnType<typeof kernel.body>>();
  let missing = 0,
    percent = -1;
  for (const [i, instance] of model.instances.entries()) {
    const next = Math.floor((i * 100) / model.instances.length);
    if (next > percent) {
      percent = next;
      self.postMessage(`Building surfaces · ${next}%`);
    }
    const body = model.bodies[instance.body];
    const mesh = meshes.get(instance.body) ?? kernel.body(body);
    if (--remaining[instance.body]) meshes.set(instance.body, mesh);
    else meshes.delete(instance.body);
    missing += mesh.failures.length;
    const start = result.count;
    const first = result.vertices * 3;
    result.add(
      mesh.positions,
      mesh.indices,
      instance.matrix,
      body.color,
      mesh.unit,
    );
    // Margo splits vertices at face boundaries, so local styles don't
    // require geometry groups or a separate draw call for each face.
    for (const face of mesh.faces) {
      if (!face.color) continue;
      const rgb = face.color
        .slice(0, 3)
        .map((value) => Math.round(value * 255));
      for (let j = face.first; j < face.first + face.count; j++)
        result.colors.set(rgb, first + mesh.indices[j] * 3);
    }
    const name = body.name || model.products[instance.product]?.name;
    result.part(`Part ${i + 1}${name ? " · " + name : ""}`, start);
  }
  const data = result.finish("mm");
  if (missing || model.warnings.length)
    data.sample = `Partial preview · ${missing} unmeshed faces · ${model.warnings.length} import warnings`;
  return data;
}

export async function loadCad({
  url,
  size,
  format,
}: {
  url: string;
  size: number;
  format: string;
}): Promise<MeshData> {
  const ifc = format === "ifc";
  const step = format === "step" || format === "stp";
  const limit = surfaceLimitMiB(format);
  if (!limit) throw new Error("Unsupported CAD format.");
  // IGES places its parameter records after the directory. STEP and IFC
  // typically start listing coordinates near the beginning of the file.
  const start = ifc || step ? 0 : size - sampleBytes;
  if (size > limit * MIB) {
    const sample = await previewBytes(url, size, start, sampleBytes);
    const positions = draftPoints(sample, format);
    if (!positions)
      throw new Error(
        "No usable 3D coordinates in the sampled range. Export a smaller assembly or download the original.",
      );
    return {
      positions,
      points: true,
      sample: `${start ? "Last" : "First"} 4 MiB · Source points only · Assembly placements not applied`,
    };
  }
  const bytes = new Uint8Array(size);
  let offset = 0,
    percent = -1;
  for await (const chunk of previewChunks(url, size, 0, size)) {
    bytes.set(chunk, offset);
    const end = start + sampleBytes;
    if (size >= sampleBytes && offset < end && offset + chunk.length >= end) {
      const draft = draftPoints(bytes.subarray(start, end), format);
      if (draft) self.postMessage({ draft }, { transfer: [draft.buffer] });
    }
    offset += chunk.length;
    const next = Math.floor((offset * 100) / size);
    if (next > percent) {
      percent = next;
      self.postMessage(`Loading ${format.toUpperCase()} · ${next}%`);
    }
  }
  self.postMessage(`Converting ${format.toUpperCase()} surfaces…`);
  return ifc ? readIfc(bytes) : readMechanical(bytes, step);
}
