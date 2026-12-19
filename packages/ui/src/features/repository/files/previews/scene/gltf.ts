import { LoadingManager, TextureLoader } from "three";
import { GLTFLoader } from "three/addons/loaders/GLTFLoader.js";
import {
  endpoint,
  request,
  parentHex,
  encodePath,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { storedContent } from "../../content";
import { previewBytes } from "../bytes";
import type { MeshData } from "./mesh";

const MIB = 1024 * 1024;
const FULL = 32 * MIB;
const MANIFEST = 8 * MIB;

type Resource = { uri?: string; byteLength: number };
type Manifest = {
  asset: { version: string };
  buffers: Resource[];
  images?: { uri?: string; bufferView?: number }[];
  textures?: unknown[];
  scenes: { nodes?: number[] }[];
  extensionsRequired?: string[];
  bufferViews: {
    buffer: number;
    byteOffset?: number;
    byteStride?: number;
    byteLength: number;
    extensions?: unknown;
  }[];
  accessors: {
    count: number;
    type: string;
    componentType: number;
    byteOffset?: number;
    bufferView: number;
    sparse?: unknown;
  }[];
  meshes: {
    primitives: { indices?: number; attributes: { POSITION: number } }[];
  }[];
  nodes: {
    children?: number[];
    mesh?: number;
    extensions?: { EXT_mesh_gpu_instancing?: unknown };
  }[];
  animations?: { channels: unknown[] }[];
};

export function resourcePath(directory: string, uri: string) {
  const path = decodeURIComponent(uri);
  if (!path || /[:\\?#\x00-\x1f]/.test(path) || path.startsWith("/"))
    throw new Error("Only relative repository resources can be previewed.");
  let parent = directory;
  const children: string[] = [];
  for (const segment of path.split("/")) {
    if (!segment || segment === ".") continue;
    if (segment !== "..") children.push(segment);
    else if (!children.length) {
      if (!parent) throw new Error("Resource is outside the repository.");
      parent = parentHex(parent);
    } else children.pop();
  }
  if (!children.length) throw new Error("Missing resource filename.");
  return (parent ? parent + "2f" : "") + encodePath(children.join("/"));
}

export type ModelSource = {
  native: boolean;
  url: string;
  size: number;
  format: string;
  repo: Repository;
  rev: string;
  directory: string;
};

type Source = { url: string; size: number; base: number; native: boolean };

function inspect(doc: Manifest) {
  if (
    doc.asset.version !== "2.0" ||
    !doc.meshes?.length ||
    !doc.buffers?.length
  )
    throw new Error("Expected a glTF 2.0 mesh.");
  if (
    doc.extensionsRequired?.some((name) =>
      [
        "KHR_draco_mesh_compression",
        "EXT_meshopt_compression",
        "KHR_texture_basisu",
      ].includes(name),
    )
  )
    throw new Error(
      "Compressed glTF geometry or textures require downloading the original.",
    );
  if (
    !doc.scenes?.length ||
    doc.scenes.length > 64 ||
    (doc.textures?.length ?? 0) > 32 ||
    doc.bufferViews.length > 8192 ||
    doc.nodes.length > 4096 ||
    doc.meshes.length > 1024 ||
    doc.accessors.length > 8192 ||
    doc.buffers.length > 16 ||
    (doc.images?.length ?? 0) > 32 ||
    (doc.animations ?? []).reduce((sum, a) => sum + a.channels.length, 0) > 4096
  )
    throw new Error("This scene has too many parts for interactive preview.");
  const seen = new Set<number>();
  let draws = 0;
  let submitted = 0;
  function visit(index: number, depth: number) {
    const node = doc.nodes[index];
    if (
      !node ||
      depth > 100 ||
      seen.has(index) ||
      node.extensions?.EXT_mesh_gpu_instancing
    )
      throw new Error("Unsupported scene hierarchy or instancing.");
    seen.add(index);
    if (node.mesh !== undefined) {
      for (const primitive of doc.meshes[node.mesh].primitives) {
        if (++draws > 2048) throw new Error("Too many mesh primitives.");
        // Fitting visits every position per instance even on indexed meshes.
        submitted += Math.max(
          doc.accessors[primitive.attributes.POSITION].count,
          primitive.indices === undefined
            ? 0
            : doc.accessors[primitive.indices].count,
        );
      }
    }
    for (const child of node.children ?? []) visit(child, depth + 1);
  }
  const children = new Set(doc.nodes.flatMap((n) => n.children ?? []));
  doc.nodes.forEach((_, i) => {
    if (!children.has(i)) visit(i, 0);
  });
  if (
    seen.size !== doc.nodes.length ||
    doc.scenes.some(
      (scene) =>
        scene.nodes &&
        (scene.nodes.length > doc.nodes.length ||
          scene.nodes.some((i) => !seen.has(i) || children.has(i))),
    )
  )
    throw new Error("Invalid or oversized scene hierarchy.");
  let elements = 0;
  for (const a of doc.accessors) {
    if (
      !Number.isSafeInteger(a.count) ||
      a.count < 1 ||
      a.sparse ||
      a.bufferView === undefined
    )
      throw new Error("Invalid or sparse glTF accessor.");
    elements += a.count;
  }
  for (const buffer of doc.buffers) {
    if (!Number.isSafeInteger(buffer.byteLength) || buffer.byteLength < 1)
      throw new Error("Invalid glTF buffer length.");
  }
  for (const view of doc.bufferViews) {
    const start = view.byteOffset ?? 0;
    const stride = view.byteStride;
    if (
      !Number.isSafeInteger(start) ||
      start < 0 ||
      !Number.isSafeInteger(view.byteLength) ||
      view.byteLength < 1 ||
      start + view.byteLength > doc.buffers[view.buffer].byteLength ||
      (stride !== undefined &&
        (!Number.isInteger(stride) || stride < 4 || stride > 252 || stride % 4))
    )
      throw new Error("Invalid glTF buffer view.");
  }
  return (
    submitted > 6_000_000 ||
    elements > 8_000_000 ||
    doc.buffers.reduce((s, b) => s + b.byteLength, 0) > FULL ||
    doc.bufferViews.reduce((s, b) => s + b.byteLength, 0) > 2 * FULL
  );
}

async function samplePositions(
  doc: Manifest,
  source: (index: number) => Promise<Source>,
  signal: AbortSignal,
  prefix: Uint8Array,
): Promise<MeshData> {
  const a = doc.accessors[doc.meshes[0].primitives[0].attributes.POSITION];
  const view = doc.bufferViews[a.bufferView];
  const stride = view.byteStride ?? 12;
  const offset = (view.byteOffset ?? 0) + (a.byteOffset ?? 0);
  const length = (a.count - 1) * stride + 12;
  if (
    a.componentType !== 5126 ||
    a.type !== "VEC3" ||
    view.extensions ||
    !Number.isSafeInteger(stride) ||
    stride < 12 ||
    stride > 252 ||
    !Number.isSafeInteger(offset) ||
    offset < 0 ||
    length + (a.byteOffset ?? 0) > view.byteLength ||
    offset + length > doc.buffers[view.buffer].byteLength
  )
    throw new Error("Large model sampling needs uncompressed float positions.");
  const { url, size, base, native } = await source(view.buffer);
  const first = base + offset;
  // Each disjoint native range can hydrate another entire xorb. Spend the
  // same browser budget on a contiguous prefix until the user requests a scan.
  const partial = length > 4 * MIB;
  const bands = partial && !native ? 4 : 1;
  const chunk = Math.min(a.count, Math.floor((4 * MIB) / (stride * bands)));
  const positions = new Float32Array(bands * chunk * 3);
  let written = 0;
  for (let i = 0; i < bands; i++) {
    const start =
      bands === 1 ? 0 : Math.floor(((a.count - chunk) * i) / (bands - 1));
    const at = first + start * stride;
    let count = chunk;
    // Reuse positions in the manifest read instead of fetching the same
    // verified storage block three times for the header, JSON and positions.
    const available = base
      ? Math.floor((prefix.length - at - 12) / stride) + 1
      : 0;
    const reuse = available >= count || (partial && available >= chunk / 2);
    if (reuse) count = Math.min(count, available);
    const bytes = reuse
      ? prefix.subarray(at)
      : await previewBytes(url, size, at, (count - 1) * stride + 12, signal);
    const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    for (let j = 0; j < count; j++)
      for (let k = 0; k < 3; k++)
        positions[(written + j) * 3 + k] = data.getFloat32(
          j * stride + k * 4,
          true,
        );
    written += count;
  }
  return {
    positions: positions.subarray(0, written * 3),
    scan:
      written < a.count
        ? { url, size, start: first, length, layout: stride }
        : undefined,
    points: true,
    sample:
      native && partial
        ? "Position sample · start of first primitive, local space"
        : "Position sample · first primitive, local space",
  };
}

export async function loadGltf(input: ModelSource, signal: AbortSignal) {
  const { url, size, format, repo, rev, directory } = input;
  const binary = format === "glb";
  if (!binary && size > MANIFEST)
    throw new Error(
      "glTF JSON exceeds 8 MiB. Use GLB or a separate binary buffer.",
    );
  let bytes = await previewBytes(
    url,
    size,
    0,
    binary && size > FULL ? (input.native ? 4 * MIB : MIB) : size,
    signal,
  );
  const prefix = bytes;
  let base = 0;
  let binLength = 0;
  if (binary) {
    const header = new DataView(bytes.buffer);
    if (
      size < 20 ||
      header.getUint32(0, true) !== 0x46546c67 ||
      header.getUint32(4, true) !== 2 ||
      header.getUint32(8, true) !== size ||
      header.getUint32(16, true) !== 0x4e4f534a
    )
      throw new Error("Invalid GLB 2.0 header.");
    const length = header.getUint32(12, true);
    if (length > MANIFEST || length + 20 > size)
      throw new Error("Invalid GLB manifest or JSON exceeds 8 MiB.");
    base = 28 + length;
    if (size > FULL && base > prefix.length) {
      const rest = await previewBytes(
        url,
        size,
        prefix.length,
        base - prefix.length,
        signal,
      );
      bytes = new Uint8Array(base);
      bytes.set(prefix);
      bytes.set(rest, prefix.length);
    }
    bytes = bytes.subarray(20);
    if (bytes.length > length) {
      const bin = new DataView(bytes.buffer, bytes.byteOffset + length, 8);
      binLength = bin.getUint32(0, true);
      if (bin.getUint32(4, true) !== 0x004e4942 || binLength + base > size)
        throw new Error("Invalid GLB binary chunk.");
    }
    bytes = bytes.subarray(0, length);
  }
  const doc = JSON.parse(
    new TextDecoder("utf-8", { fatal: true }).decode(bytes),
  ) as Manifest;
  const sample = inspect(doc);
  const resources = new Map<string, Source>();
  async function external(uri: string) {
    const path_hex = resourcePath(directory, uri);
    const cached = resources.get(path_hex);
    if (cached) return cached;
    if (resources.size >= 8)
      throw new Error(
        "More than eight linked files. Export a self-contained GLB.",
      );
    const params = { rev, path_hex };
    const { data } = await request<FilePreview>(
      endpoint(repo, "file-preview", params),
      signal,
      repo.id,
    );
    const stored = storedContent(data.classification);
    const length = stored ? data.stored_size : data.size;
    if (
      data.commit !== rev ||
      !/^100(644|755)$/.test(data.mode) ||
      length === undefined ||
      !Number.isSafeInteger(length) ||
      length < 0
    )
      throw new Error("Linked file unavailable at this commit.");
    const result = {
      url: endpoint(repo, stored?.route ?? "blob", params),
      size: length,
      base: 0,
      native: data.classification === "CrabPointer",
    };
    resources.set(path_hex, result);
    return result;
  }
  async function buffer(index: number) {
    const b = doc.buffers[index];
    const source = b.uri
      ? await external(b.uri)
      : { url, size, base, native: input.native };
    if (
      (!b.uri && (!binary || index !== 0 || binLength < b.byteLength)) ||
      source.size - source.base < b.byteLength
    )
      throw new Error("Incomplete glTF buffer.");
    return source;
  }
  if (sample || size > FULL)
    return samplePositions(doc, buffer, signal, prefix);

  let remaining = FULL - size;
  const cache = new Map<string, Uint8Array<ArrayBuffer>>();
  async function linked(uri: string) {
    if (
      /^data:(application\/(octet-stream|gltf-buffer)|image\/(jpeg|png|webp));base64,/i.test(
        uri,
      )
    ) {
      return Uint8Array.from(atob(uri.slice(uri.indexOf(",") + 1)), (c) =>
        c.charCodeAt(0),
      );
    }
    const file = await external(uri);
    const cached = cache.get(file.url);
    if (cached) return cached;
    remaining -= file.size;
    if (remaining < 0)
      throw new Error("Scene and linked assets exceed 32 MiB.");
    const payload = await previewBytes(
      file.url,
      file.size,
      0,
      file.size,
      signal,
    );
    cache.set(file.url, payload);
    return payload;
  }
  const buffers: Uint8Array<ArrayBuffer>[] = [];
  for (const [index, b] of doc.buffers.entries()) {
    if (!b.uri) await buffer(index);
    const data = b.uri
      ? await linked(b.uri)
      : new Uint8Array(bytes.buffer, base, b.byteLength);
    if (data.length < b.byteLength) throw new Error("Incomplete glTF buffer.");
    buffers.push(data);
    delete b.uri;
  }
  function viewBytes(index: number) {
    const view = doc.bufferViews[index];
    const start = view.byteOffset ?? 0;
    return buffers[view.buffer].subarray(start, start + view.byteLength);
  }
  // The server permits blob images but restricts fetch to authorized origins.
  // Give Three buffer views directly and constrain image loads to local URLs.
  const urls = new Set<string>();
  try {
    let pixels = 0;
    for (const image of doc.images ?? []) {
      const data = image.uri
        ? await linked(image.uri)
        : viewBytes(image.bufferView!);
      pixels += texturePixels(data);
      if (pixels > 16_777_216)
        throw new Error("Scene textures exceed 16 megapixels.");
      image.uri = URL.createObjectURL(new Blob([data]));
      delete image.bufferView;
      urls.add(image.uri);
    }
    const manager = new LoadingManager();
    manager.addHandler(/^blob:/, new TextureLoader(manager));
    manager.setURLModifier((uri) => {
      if (urls.has(uri)) return uri;
      throw new Error("Blocked remote scene resource.");
    });
    const loader = new GLTFLoader(manager);
    loader.register(() => ({
      name: "CrabBufferViews",
      loadBufferView: async (index) => viewBytes(index).slice().buffer,
    }));
    const result = await loader.parseAsync(JSON.stringify(doc), "");
    return { object: result.scene, animations: result.animations };
  } finally {
    urls.forEach((uri) => URL.revokeObjectURL(uri));
  }
}

// Bound decoded texture memory before handing encoded images to the browser.
function texturePixels(bytes: Uint8Array) {
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  function pixels(w: number, h: number) {
    if (!w || !h || w > 8192 || h > 8192)
      throw new Error("Model texture dimensions exceed 8192 pixels per side.");
    return w * h;
  }
  if (data.getUint32(0) === 0x89504e47 && data.getUint32(12) === 0x49484452)
    return pixels(data.getUint32(16), data.getUint32(20));
  if (data.getUint16(0) === 0xffd8) {
    let at = 2;
    while (at + 9 <= bytes.length && bytes[at] === 255) {
      const marker = bytes[at + 1];
      if (marker >= 192 && marker <= 195)
        return pixels(data.getUint16(at + 7), data.getUint16(at + 5));
      if (marker === 218) break;
      at += 2 + data.getUint16(at + 2);
    }
  }
  if (data.getUint32(8) === 0x57454250) {
    const type = data.getUint32(12);
    if (type === 0x56503858)
      return pixels(
        1 + (data.getUint32(24, true) & 0xffffff),
        1 + (data.getUint32(26, true) >>> 8),
      );
    if (type === 0x56503820)
      return pixels(
        data.getUint16(26, true) & 16383,
        data.getUint16(28, true) & 16383,
      );
    if (type === 0x5650384c)
      return pixels(
        1 + (data.getUint32(21, true) & 16383),
        1 + ((data.getUint32(21, true) >>> 14) & 16383),
      );
  }
  throw new Error("Expected a PNG, JPEG or WebP model texture.");
}
