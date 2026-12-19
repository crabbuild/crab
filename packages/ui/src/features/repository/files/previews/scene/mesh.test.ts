import { afterEach, describe, it, expect, vi } from "vitest";
import { scanShape } from "./scan";
import { parseTextMesh } from "./mesh";
import { resourcePath } from "./gltf";

describe("mesh previews", () => {
  const vertices = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\n";
  it("triangulates relative OBJ indices and ignores a truncated face", () => {
    const mesh = parseTextMesh(
      vertices + "f -4/1 -3/2 -2/3 -1/4\nf 0 1 2",
      true,
      true,
    );
    expect(mesh.indices).toEqual(new Uint32Array([0, 1, 2, 0, 2, 3]));
  });
  it("rejects indices outside the OBJ vertex list", () => {
    expect(() => parseTextMesh(vertices + "f 2 3 5", true, false)).toThrow(
      /missing vertex/,
    );
  });
  it("drops incomplete triangles from an ASCII STL prefix", () => {
    const text = vertices.replaceAll("v ", "vertex ");
    expect(parseTextMesh(text, false, true).positions.length).toBe(9);
  });
  it("resolves linked textures inside the repository", () => {
    expect(resourcePath("612f62", "../c%20d")).toBe("612f632064");
  });
  it.each([
    "%2Ffile",
    "../outside",
    "https://other/file",
    "file:local",
    "a%5Cb",
    "//other/file",
  ])("rejects external resource %s", (uri) => {
    expect(() => resourcePath("", uri)).toThrow();
  });
});

describe("shape scans", () => {
  afterEach(() => vi.unstubAllGlobals());

  const triangles = new Uint8Array(100);
  const view = new DataView(triangles.buffer);
  for (let i = 0; i < 6; i++)
    view.setFloat32(12 + Math.floor(i / 3) * 50 + (i % 3) * 4, i + 1, true);

  it.each([
    ["obj", new TextEncoder().encode("v 1 2 3\nvn 7 8 9\nv 4 5 6")],
    ["ascii", new TextEncoder().encode(" vertex 1 2 3\r\n vertex 4 5 6\n")],
    ["stl", triangles],
    [16, new Uint8Array(new Float32Array([1, 2, 3, 99, 4, 5, 6]).buffer)],
  ] as const)("reads %s records split across chunks", async (layout, bytes) => {
    const stream = new ReadableStream({
      start(controller) {
        for (let i = 0; i < bytes.length; i += 7)
          controller.enqueue(bytes.slice(i, i + 7));
        controller.close();
      },
    });
    vi.stubGlobal("fetch", async () => new Response(stream));
    const length = bytes.length;
    const mesh = await scanShape(
      { url: "/mesh", size: length, start: 0, length, layout },
      () => {},
    );
    expect([...mesh.positions]).toEqual([1, 2, 3, 4, 5, 6]);
  });
});
