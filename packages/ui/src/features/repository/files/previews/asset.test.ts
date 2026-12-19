import { afterEach, describe, expect, it, vi } from "vitest";
import { previewBytes } from "./bytes";
import { photoshopInfo } from "./photoshop";
import { ddsLevel, decodeDds, decodeTga } from "./texture";

describe("texture decoding", () => {
  it("maps bottom-right origin grayscale RLE packets into top-left pixels", () => {
    const bytes = new Uint8Array(24);
    bytes[2] = 11;
    bytes.set([2, 0, 2, 0, 8, 16, 129, 50, 1, 20, 10], 12);
    const { pixels } = decodeTga(bytes);
    expect([...pixels]).toEqual([
      10, 10, 10, 255, 20, 20, 20, 255, 50, 50, 50, 255, 50, 50, 50, 255,
    ]);
  });

  it.each([
    [1, 0, 0x81, "truncated"],
    [255, 255, 0, "pixels"],
  ])(
    "rejects invalid TGA with width bytes %i %i",
    (low, high, packet, error) => {
      const bytes = new Uint8Array(20);
      bytes[2] = 11;
      bytes.set([low, high, 1, 0, 8, 0, packet, 30], 12);
      expect(() => decodeTga(bytes)).toThrow(String(error));
    },
  );

  it.each([
    ["DXT1", [0, 0, 0, 248, 3], [0, 0, 0, 0]],
    ["DXT3", [12, 0, 0, 0, 0, 0, 0, 0, 0, 248], [255, 0, 0, 204]],
    ["DXT5", [250, 40, 2, 0, 0, 0, 0, 0, 0, 248], [255, 0, 0, 220]],
    ["DXT5", [0, 40, 7, 0, 0, 0, 0, 0, 0, 248], [255, 0, 0, 255]],
  ] as const)(
    "decodes %s alpha and clips edge blocks",
    (format, block, expected) => {
      const bytes = new Uint8Array(128 + (format === "DXT1" ? 8 : 16));
      bytes.set(new TextEncoder().encode("DDS "));
      bytes[4] = 124;
      bytes[12] = bytes[16] = 1;
      bytes[76] = 32;
      bytes[80] = 4;
      bytes.set(new TextEncoder().encode(format), 84);
      bytes.set(block, 128);
      const level = ddsLevel(bytes, bytes.length);
      expect([...decodeDds(bytes.subarray(128), level).pixels]).toEqual(
        expected,
      );
    },
  );
});

describe("Photoshop resources", () => {
  it("reads a padded thumbnail resource and ignores one crossing the prefix boundary", () => {
    const bytes = new Uint8Array(80);
    bytes.set(new TextEncoder().encode("8BPS"));
    bytes[5] = 1;
    bytes[13] = 3;
    bytes[17] = bytes[21] = 10;
    bytes[23] = 8;
    bytes[25] = 3;
    bytes[33] = 46;
    bytes.set(new TextEncoder().encode("8BIM"), 34);
    bytes.set([4, 12, 2, 65, 66, 0, 0, 0, 0, 32], 38);
    bytes[51] = 1;
    bytes.set([255, 216, 255, 217], 76);
    expect(photoshopInfo(bytes, bytes.length).thumbnail).toEqual(
      bytes.slice(76),
    );
    expect(
      photoshopInfo(bytes.slice(0, 79), bytes.length).thumbnail,
    ).toBeUndefined();
  });

  it("rejects arbitrary bytes named .psd", () => {
    expect(() => photoshopInfo(new Uint8Array(34), 34)).toThrow("header");
  });
});

describe("preview byte budget", () => {
  afterEach(() => vi.unstubAllGlobals());
  it.each([
    [200, "", 2],
    [206, "bytes 0-1/900", 2],
    [206, "bytes 0-1/100", 1],
    [206, "bytes 0-1/100", 3],
  ] as const)(
    "rejects invalid %i response %s with %i bytes",
    async (status, range, length) => {
      const fetch = vi.fn(
        async () =>
          new Response(new Uint8Array(length), {
            status,
            headers: { "Content-Range": range },
          }),
      );
      vi.stubGlobal("fetch", fetch);
      await expect(previewBytes("/asset", 100, 0, 2)).rejects.toThrow();
      expect(fetch).toHaveBeenCalledTimes(1);
    },
  );
});

it("expands a TIFF strip with a shared chroma pair for four pixels", async () => {
  const { raster } = await import("./raster");
  const tags = [
    [256, 4, 1, 2],
    [257, 4, 1, 2],
    [258, 3, 3, 158],
    [259, 3, 1, 32773],
    [262, 3, 1, 6],
    [273, 4, 1, 164],
    [277, 3, 1, 3],
    [278, 4, 1, 2],
    [279, 4, 1, 7],
    [284, 3, 1, 1],
    [530, 3, 2, 0x20002],
    [531, 3, 1, 1],
  ];
  const bytes = new Uint8Array(171);
  bytes.set([73, 73, 42, 0, 8, 0, 0, 0, tags.length]);
  const view = new DataView(bytes.buffer);
  tags.forEach(([id, type, count, value], i) => {
    const at = 10 + i * 12;
    view.setUint16(at, id, true);
    view.setUint16(at + 2, type, true);
    view.setUint32(at + 4, count, true);
    view.setUint32(at + 8, value, true);
  });
  bytes.set([8, 0, 8, 0, 8, 0, 5, 20, 60, 100, 180, 128, 128], 158);
  const { pixels } = await raster(bytes, "tiff");
  expect([...pixels]).toEqual([
    20, 20, 20, 255, 60, 60, 60, 255, 100, 100, 100, 255, 180, 180, 180, 255,
  ]);
});
