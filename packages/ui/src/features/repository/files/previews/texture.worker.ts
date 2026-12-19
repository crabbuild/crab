import type { TextureKind } from "./model";
import { loadTexture } from "./texture";

type Request =
  | { url: string; size: number; kind: TextureKind; mip?: number }
  | { channel: string; rotation: number; flipped: boolean; exposure: number };

let source: Awaited<ReturnType<typeof loadTexture>>;

self.onmessage = async ({ data }: MessageEvent<Request>) => {
  try {
    if ("url" in data)
      source = await loadTexture(data.url, data.size, data.kind, data.mip);
    const { channel, rotation, flipped, exposure } =
      "url" in data
        ? { channel: "RGBA", rotation: 0, flipped: false, exposure: 0 }
        : data;
    const { width, height, label, mip, levels, firstMip } = source;
    const pixels =
      source.pixels instanceof Float32Array
        ? toneMap(source.pixels, width, height, exposure, !!source.inverted)
        : source.pixels;
    // A quarter turn swaps axes. The two remaining signs set the
    // direction of each output axis, including a flip after rotation.
    const swap = rotation % 2 === 1;
    const reverseX = (rotation === 1 || rotation === 2) !== flipped;
    const reverseY = rotation >= 2;
    const frame = new ImageData(swap ? height : width, swap ? width : height);
    const src = new Uint32Array(
      pixels.buffer,
      pixels.byteOffset,
      pixels.length / 4,
    );
    const dest = new Uint32Array(frame.data.buffer);
    const component = channel.length === 1 ? "RGBA".indexOf(channel) : -1;
    // Read straight RGBA before canvas compositing so a fully transparent
    // texel still exposes its packed masks in individual channel views.
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        const i = y * width + x;
        const u = swap ? y : x;
        const v = swap ? x : y;
        const col = reverseX ? frame.width - 1 - u : u;
        const row = reverseY ? frame.height - 1 - v : v;
        const j = row * frame.width + col;
        if (component < 0) {
          dest[j] = src[i];
          if (channel === "RGB") frame.data[4 * j + 3] = 255;
        } else {
          const intensity = pixels[4 * i + component];
          frame.data[4 * j] =
            frame.data[4 * j + 1] =
            frame.data[4 * j + 2] =
              intensity;
          frame.data[4 * j + 3] = 255;
        }
      }
    }
    self.postMessage(
      { frame, label, mip, levels, firstMip },
      { transfer: [frame.data.buffer] },
    );
  } catch (error) {
    self.postMessage({
      error:
        error instanceof Error ? error.message : "Cannot preview this texture.",
    });
  }
};

// Map linear light to display RGB. EXRLoader returns bottom-up rows.
// Keep the original float buffer for every exposure change.
function toneMap(
  data: Float32Array,
  width: number,
  height: number,
  ev: number,
  inverted: boolean,
) {
  const pixels = new Uint8ClampedArray(data.length);
  const gain = 2 ** ev;
  for (let i = 0; i < width * height; i++) {
    const j = inverted
      ? (height - 1 - Math.floor(i / width)) * width + (i % width)
      : i;
    for (let k = 0; k < 3; k++) {
      const value = Math.max(0, data[j * 4 + k] * gain);
      const mapped = value / (1 + value);
      pixels[i * 4 + k] =
        255 *
        (mapped <= 0.0031308
          ? mapped * 12.92
          : 1.055 * mapped ** (1 / 2.4) - 0.055);
    }
    pixels[i * 4 + 3] = 255 * data[j * 4 + 3];
  }
  return pixels;
}
