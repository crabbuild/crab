import { previewBytes } from "./bytes";
import { MAX_PREVIEW_BYTES } from "./model";

function fits(width: number, height: number) {
  return (
    width > 0 &&
    height > 0 &&
    width <= 16384 &&
    height <= 16384 &&
    width * height <= 8_388_608
  );
}

function checkDimensions(width: number, height: number) {
  if (!fits(width, height))
    throw new Error(
      "Preview limited to 8,388,608 pixels and 16,384 per side. Download for full resolution.",
    );
}

// Read the data window before the decoder allocates floating-point planes.
// Only flat, single-part scanline files have the bounded layout used here.
export function exrSize(bytes: Uint8Array) {
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  if (
    bytes.length < 9 ||
    data.getUint32(0, true) !== 20000630 ||
    (data.getUint32(4, true) & ~0x400) !== 2
  )
    throw new Error("Expected a single-part scanline EXR.");
  let at = 8;
  function string() {
    const end = bytes.indexOf(0, at);
    if (end < 0 || end - at > 255) throw new Error("Invalid EXR header.");
    const s = new TextDecoder().decode(bytes.subarray(at, end));
    at = end + 1;
    return s;
  }
  let dimensions;
  while (at < bytes.length && bytes[at]) {
    const name = string();
    const type = string();
    const size = data.getUint32(at, true);
    at += 4;
    if (at + size > bytes.length || at + size > 1024 * 1024)
      throw new Error("Invalid or oversized EXR header.");
    if (name === "dataWindow" && type === "box2i" && size === 16) {
      const width = data.getInt32(at + 8, true) - data.getInt32(at, true) + 1;
      const height =
        data.getInt32(at + 12, true) - data.getInt32(at + 4, true) + 1;
      checkDimensions(width, height);
      dimensions = { width, height };
    }
    if (name === "channels" && (size > 2048 || bytes[at + size - 1] !== 0))
      throw new Error("Unsupported EXR channels.");
    at += size;
  }
  if (!dimensions || at >= bytes.length)
    throw new Error("Missing EXR data window.");
  return dimensions;
}

// TIFF stores a block of luminance samples followed by one shared chroma pair.
// GeoTIFF's readRGB expects one chroma pair per pixel on non-JPEG strips.
async function tiffRGB(image: import("geotiff").GeoTIFFImage) {
  const dir = image.getFileDirectory();
  const compression = dir.getValue("Compression") ?? 1;
  if (dir.getValue("PhotometricInterpretation") !== 6 || compression === 7)
    return image.readRGB({ enableAlpha: true, interleave: true });
  const [sx, sy] = (await dir.loadValue("YCbCrSubSampling")) ?? [2, 2];
  if (sx === 1 && sy === 1)
    return image.readRGB({ enableAlpha: true, interleave: true });
  const width = image.getWidth(),
    height = image.getHeight(),
    rows = image.getTileHeight();
  if (
    image.isTiled ||
    image.planarConfiguration !== 1 ||
    image.getSamplesPerPixel() !== 3 ||
    image.getBitsPerSample() !== 8 ||
    ![1, 2, 4].includes(sx) ||
    ![1, 2, 4].includes(sy) ||
    !rows ||
    (rows < height && rows % sy) ||
    ![1, 5, 8, 32773, 32946].includes(compression) ||
    ((await dir.loadValue("Predictor")) ?? 1) !== 1
  )
    throw new Error("Expected 8-bit interleaved YCbCr strips.");
  const { getDecoder, rgb } = await import("geotiff");
  const decoder = await getDecoder(compression, {
    tileWidth: width,
    tileHeight: rows,
    predictor: 1,
    bitsPerSample: 8,
    planarConfiguration: 1,
    samplesPerPixel: 3,
  });
  const raster = Object.assign(new Uint8Array(width * height * 3), {
    width,
    height,
  });
  for (let top = 0; top < height; top += rows) {
    const strip = new Uint8Array(
      (await image.getTileOrStrip(0, top / rows, 0, decoder)).data,
    );
    const end = Math.min(top + rows, height);
    const block = sx * sy;
    if (
      strip.length <
      Math.ceil((end - top) / sy) * Math.ceil(width / sx) * (block + 2)
    )
      throw new Error("Incomplete TIFF color strip.");
    let i = 0;
    for (let y = top; y < end; y += sy)
      for (let x = 0; x < width; x += sx) {
        for (let dy = 0; dy < sy && y + dy < end; dy++)
          for (let dx = 0; dx < sx && x + dx < width; dx++) {
            const at = ((y + dy) * width + x + dx) * 3;
            raster[at] = strip[i + dy * sx + dx];
            raster[at + 1] = strip[i + block];
            raster[at + 2] = strip[i + block + 1];
          }
        i += block + 2;
      }
  }
  return rgb.fromYCbCr(raster);
}

export async function raster(
  bytes: Uint8Array<ArrayBuffer>,
  kind: "exr" | "hdr" | "tiff",
) {
  if (kind === "tiff") {
    const { fromArrayBuffer } = await import("geotiff");
    const image = await (await fromArrayBuffer(bytes.buffer)).getImage();
    const width = image.getWidth(),
      height = image.getHeight();
    checkDimensions(width, height);
    const bits = image.getBitsPerSample();
    if (
      ![8, 16].includes(bits) ||
      image.getSampleFormat() !== 1 ||
      image.getSamplesPerPixel() > 4 ||
      image.getTileWidth() * image.getTileHeight() > 8_388_608
    )
      throw new Error(
        "Expected an 8-bit or 16-bit TIFF with up to four channels.",
      );
    const rgb = await tiffRGB(image);
    const stride = rgb.length / (width * height);
    if (stride !== 3 && stride !== 4)
      throw new Error("Unsupported TIFF colors.");
    const pixels = new Uint8ClampedArray(width * height * 4);
    const scale = rgb instanceof Uint16Array ? 257 : 1;
    for (let i = 0; i < width * height; i++) {
      for (let k = 0; k < 3; k++)
        pixels[i * 4 + k] = rgb[i * stride + k] / scale;
      pixels[i * 4 + 3] = stride === 4 ? rgb[i * stride + 3] / scale : 255;
    }
    return { width, height, pixels, label: `TIFF · ${bits}-bit · First image` };
  }
  const { FloatType } = await import("three");
  if (kind === "exr") exrSize(bytes);
  else {
    const header = new TextDecoder().decode(bytes.subarray(0, 8192));
    const size = header.match(/^-Y\s+(\d+)\s+\+X\s+(\d+)\s*$/m);
    if (!size)
      throw new Error("Expected a Radiance HDR with -Y +X orientation.");
    checkDimensions(Number(size[2]), Number(size[1]));
  }
  const loader =
    kind === "exr"
      ? new (await import("three/addons/loaders/EXRLoader.js")).EXRLoader()
      : new (await import("three/addons/loaders/HDRLoader.js")).HDRLoader();
  const { width, height, data } = loader
    .setDataType(FloatType)
    .parse(bytes.buffer);
  if (!(data instanceof Float32Array) || data.length !== width * height * 4)
    throw new Error("Expected complete floating-point RGBA data.");
  return {
    width,
    height,
    pixels: data,
    inverted: kind === "exr",
    label: kind === "exr" ? "OpenEXR" : "Radiance HDR",
  };
}

export async function loadKtx(url: string, size: number, selected?: number) {
  const bytes = await previewBytes(
    url,
    size,
    0,
    size <= 4 * 1024 * 1024 ? size : 80 + 24 * 32,
  );
  const data = new DataView(bytes.buffer);
  const signature = [171, 75, 84, 88, 32, 50, 48, 187, 13, 10, 26, 10];
  if (bytes.length < 104 || signature.some((n, i) => n !== bytes[i]))
    throw new Error("Invalid KTX2 header.");
  const word = (at: number) => data.getUint32(at, true);
  const format = word(12),
    w = word(20),
    h = word(24),
    levels = word(40) || 1;
  if (
    !w ||
    !h ||
    word(28) ||
    word(32) ||
    word(36) !== 1 ||
    levels > 32 ||
    levels > Math.floor(Math.log2(Math.max(w, h))) + 1
  )
    throw new Error("Expected a single 2D KTX2 texture.");
  const mip =
    selected ??
    Math.min(
      levels - 1,
      Math.max(0, Math.ceil(Math.log2(Math.max(w, h) / 2048))),
    );
  if (!Number.isInteger(mip) || mip < 0 || mip >= levels)
    throw new Error("Invalid mip level.");
  const width = Math.max(1, Math.floor(w / 2 ** mip)),
    height = Math.max(1, Math.floor(h / 2 ** mip));
  checkDimensions(width, height);
  const label = `KTX2 · ${format ? "RGBA8" : "Basis"} · Mip ${mip} of ${w} × ${h}`;
  let firstMip = 0;
  while (
    firstMip < mip &&
    !fits(
      Math.max(1, Math.floor(w / 2 ** firstMip)),
      Math.max(1, Math.floor(h / 2 ** firstMip)),
    )
  )
    firstMip++;
  const result = { width, height, label, mip, levels, firstMip };
  if (!format) {
    if (size > MAX_PREVIEW_BYTES || w * h > 16_777_216)
      throw new Error(
        "Basis textures are limited to 50 MiB and 16,777,216 source pixels.",
      );
    const { BasisUniversal, TranscoderTextureFormat } =
      await import("@h00w/basis-universal-transcoder");
    const { default: wasm } =
      await import("@h00w/basis-universal-transcoder/basis_capi_transcoder.wasm?url");
    const engine = await BasisUniversal.getInstance((imports) =>
      WebAssembly.instantiateStreaming(fetch(wasm), imports),
    );
    const decoder = engine.createKTX2Transcoder();
    try {
      const payload =
        bytes.length === size ? bytes : await previewBytes(url, size, 0, size);
      if (!decoder.init(payload) || !decoder.startTranscoding())
        throw new Error("Unsupported Basis data.");
      const output = decoder.transcodeImageLevel({
        format: TranscoderTextureFormat.cTFRGBA32,
        level: mip,
      });
      if (output?.data.length !== width * height * 4)
        throw new Error("Could not transcode KTX2.");
      return { ...result, pixels: new Uint8ClampedArray(output.data) };
    } finally {
      decoder.dispose();
    }
  }
  if (![37, 43].includes(format) || word(44))
    throw new Error("KTX2 supports Basis and uncompressed RGBA8 textures.");
  const start = Number(data.getBigUint64(80 + 24 * mip, true));
  const length = Number(data.getBigUint64(88 + 24 * mip, true));
  if (
    start % 4 ||
    start < 80 + 24 * levels ||
    start + length > size ||
    length !== width * height * 4
  )
    throw new Error("Invalid KTX2 mip range.");
  const slice =
    bytes.length === size
      ? bytes.subarray(start, start + length)
      : await previewBytes(url, size, start, length);
  return {
    ...result,
    pixels: new Uint8ClampedArray(slice.buffer, slice.byteOffset, length),
  };
}
