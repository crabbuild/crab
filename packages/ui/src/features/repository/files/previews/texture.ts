import type { TextureKind } from "./model";
import { raster, loadKtx } from "./raster";
import { previewBytes } from "./bytes";

export function decodeTga(bytes: Uint8Array) {
  if (bytes.length < 18) throw new Error("Incomplete TGA header.");
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  const type = bytes[2];
  const width = data.getUint16(12, true);
  const height = data.getUint16(14, true);
  const depth = bytes[16];
  const flags = bytes[17];
  const gray = type === 3 || type === 11;
  const rle = type === 10 || type === 11;
  if (
    bytes[1] ||
    flags & 0xc0 ||
    (gray ? depth !== 8 : ![2, 10].includes(type) || ![24, 32].includes(depth))
  )
    throw new Error(
      "Open an 8-bit grayscale or 24/32-bit true-color TGA without interleaving.",
    );
  const count = width * height;
  if (!count || width > 8192 || height > 8192 || count > 4096 ** 2)
    throw new Error(
      "TGA previews need 1–16,777,216 pixels and at most 8192 pixels per side.",
    );
  const pixels = new Uint8ClampedArray(count * 4);
  const stride = depth / 8;
  let offset = 18 + bytes[0];
  let index = 0;
  while (index < count) {
    const packet = rle ? bytes[offset++] : 0;
    const repeat = packet & 128;
    const length = rle ? (packet & 127) + 1 : count;
    if (
      index + length > count ||
      offset + stride * (repeat ? 1 : length) > bytes.length
    )
      throw new Error("Invalid or truncated TGA pixel data.");
    for (let n = 0; n < length; n++, index++) {
      const x = index % width;
      const y = Math.floor(index / width);
      const column = flags & 16 ? width - 1 - x : x;
      const row = flags & 32 ? y : height - 1 - y;
      const at = 4 * (row * width + column);
      pixels[at] = bytes[offset + (gray ? 0 : 2)];
      pixels[at + 1] = bytes[offset + (gray ? 0 : 1)];
      pixels[at + 2] = bytes[offset];
      pixels[at + 3] = depth === 32 && flags & 15 ? bytes[offset + 3] : 255;
      if (!repeat) offset += stride;
    }
    if (repeat) offset += stride;
  }
  return {
    pixels,
    width,
    height,
    label: `TGA · ${depth}-bit${rle ? " RLE" : ""}`,
  };
}

export function ddsLevel(bytes: Uint8Array, size: number, selected?: number) {
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  const word = (at: number) => data.getUint32(at, true);
  if (
    bytes.length < 128 ||
    word(0) !== 0x20534444 ||
    word(4) !== 124 ||
    word(76) !== 32
  )
    throw new Error("Invalid DDS header.");
  const format = String.fromCharCode(...bytes.subarray(84, 88));
  if (
    !(word(80) & 4) ||
    !["DXT1", "DXT3", "DXT5"].includes(format) ||
    word(112) & 0x200200 ||
    word(24) > 1
  )
    throw new Error("DDS preview supports 2D DXT1, DXT3 and DXT5 textures.");
  const levels = word(8) & 0x20000 ? word(28) : 1;
  let width = word(16);
  let height = word(12);
  const longest = Math.max(width, height);
  if (
    !width ||
    !height ||
    longest > 65536 ||
    !levels ||
    levels > 1 + Math.floor(Math.log2(longest))
  )
    throw new Error("Invalid DDS dimensions or mip count.");
  const source = `${width} × ${height}`;
  let firstMip = 0;
  let offset = 128;
  // Each mip occupies whole 4×4 blocks, even for a 1×1 image.
  for (let mip = 0; mip < levels; mip++) {
    const length =
      Math.ceil(width / 4) *
      Math.ceil(height / 4) *
      (format === "DXT1" ? 8 : 16);
    if (offset + length > size) throw new Error("Incomplete DDS texture data.");
    if (
      selected !== undefined
        ? selected === mip && Math.max(width, height) <= 4096
        : Math.max(width, height) <= 2048 ||
          (mip === levels - 1 && Math.max(width, height) <= 4096)
    ) {
      const label = `DDS · ${format}${mip ? ` · Mip ${mip} of ${source}` : ""}`;
      return {
        offset,
        length,
        width,
        height,
        format,
        label,
        mip,
        levels,
        firstMip,
      };
    }
    offset += length;
    if (Math.max(width, height) > 4096) firstMip = mip + 1;
    width = Math.max(1, width >> 1);
    height = Math.max(1, height >> 1);
  }
  throw new Error(
    "This DDS has no mip level at or below 4096 × 4096. Download the original to inspect it.",
  );
}

function color565(value: number) {
  return [
    ((value >> 11) * 255) / 31,
    (((value >> 5) & 63) * 255) / 63,
    ((value & 31) * 255) / 31,
  ];
}

export function decodeDds(
  bytes: Uint8Array,
  level: ReturnType<typeof ddsLevel>,
) {
  const { width, height, format, label } = level;
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  const pixels = new Uint8ClampedArray(width * height * 4);
  const stride = format === "DXT1" ? 8 : 16;
  let offset = 0;
  for (let y = 0; y < height; y += 4) {
    for (let x = 0; x < width; x += 4, offset += stride) {
      const base = offset + stride - 8;
      const first = data.getUint16(base, true);
      const second = data.getUint16(base + 2, true);
      const a = color565(first);
      const b = color565(second);
      const three = format === "DXT1" && first <= second;
      const colors = [
        a,
        b,
        a.map((v, i) => (three ? (v + b[i]) / 2 : (2 * v + b[i]) / 3)),
        a.map((v, i) => (three ? 0 : (v + 2 * b[i]) / 3)),
      ];
      const indices = data.getUint32(base + 4, true);
      for (let p = 0; p < 16; p++) {
        const col = x + (p % 4);
        const row = y + (p >> 2);
        if (col >= width || row >= height) continue;
        const at = 4 * (width * row + col);
        const index = (indices >>> (2 * p)) & 3;
        pixels.set(colors[index], at);
        let alpha = three && index === 3 ? 0 : 255;
        if (format === "DXT3") {
          alpha = ((bytes[offset + (p >> 1)] >> (4 * (p % 2))) & 15) * 17;
        } else if (format === "DXT5") {
          // The 3-bit alpha index can straddle two bytes.
          const bit = 3 * p;
          const code =
            (data.getUint16(offset + 2 + (bit >> 3), true) >> (bit % 8)) & 7;
          const low = bytes[offset];
          const high = bytes[offset + 1];
          const steps = low > high ? 7 : 5;
          if (code < 2) alpha = bytes[offset + code];
          else if (steps === 5 && code >= 6) alpha = code === 6 ? 0 : 255;
          else alpha = ((steps + 1 - code) * low + (code - 1) * high) / steps;
        }
        pixels[at + 3] = alpha;
      }
    }
  }
  return {
    width,
    height,
    pixels,
    label,
    mip: level.mip,
    levels: level.levels,
    firstMip: level.firstMip,
  };
}

export async function loadTexture(
  url: string,
  size: number,
  kind: TextureKind,
  selected?: number,
): Promise<{
  width: number;
  height: number;
  label: string;
  pixels: Uint8ClampedArray | Float32Array;
  mip?: number;
  levels?: number;
  firstMip?: number;
  inverted?: boolean;
}> {
  if (kind === "ktx2") return loadKtx(url, size, selected);
  if (kind === "exr" || kind === "hdr" || kind === "tiff")
    return raster(await previewBytes(url, size, 0, size), kind);
  if (kind === "tga") return decodeTga(await previewBytes(url, size, 0, size));
  // A small texture fits in one read. Large textures need only the header
  // and the selected mip, regardless of the size of the base image.
  const header = await previewBytes(
    url,
    size,
    0,
    size <= 4 * 1024 * 1024 ? size : 128,
  );
  const level = ddsLevel(header, size, selected);
  const bytes =
    header.length === size
      ? header.subarray(level.offset, level.offset + level.length)
      : await previewBytes(url, size, level.offset, level.length);
  return decodeDds(bytes, level);
}
