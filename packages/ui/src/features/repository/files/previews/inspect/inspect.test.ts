import { describe, expect, it } from "vitest";
import { strToU8, zipSync } from "fflate";
import { fbx } from "./fbx";
import { prefab, unreal } from "./engine";
import { rootUsd, usd } from "./usd";
import { photoshopInfo } from "../photoshop";

describe("authoring asset inspection", () => {
  it("keeps 64-bit FBX IDs distinct in the hierarchy", () => {
    const file = strToU8(
      'Model: 9007199254740992, "Model::Main", "Null"\nModel: 9007199254740993, "Model::Body", "Mesh"\nC: "OO",9007199254740993,9007199254740992',
    );
    expect(fbx(file).rows.map((row) => row.name)).toEqual([
      "Main",
      "Main / Body",
    ]);
  });
  it("resolves Unity transform parents and groups component dependencies by GUID", () => {
    const guid = "abcdef12".repeat(4);
    const file = strToU8(
      "--- !u!1 &1\nGameObject:\n  m_Name: Root\n--- !u!1 &2\nGameObject:\n  m_Name: Child\n--- !u!4 &3\nTransform:\n  m_GameObject: {fileID: 1}\n--- !u!4 &4\nTransform:\n  m_GameObject: {fileID: 2}\n  m_Father: {fileID: 3}\n--- !u!114 &5\nMonoBehaviour:\n  m_Script: {guid: " +
        guid +
        "}\n  m_Link: {guid: " +
        guid +
        "}\n",
    );
    expect(
      prefab(file, false)
        .rows.filter((row) => row.section !== "Components")
        .map((row) => row.name),
    ).toEqual(["Root", "Root / Child", guid]);
  });
  it("does not interpret arbitrary bytes as a package", () => {
    expect(() => unreal(new Uint8Array(80), false)).toThrow(/Unreal/);
  });
  it("extracts a USDZ root without the rest of the archive", () => {
    const root = strToU8(
      '#usda 1.0\ndef Xform "Root"\n{\n def Mesh "Body"\n {\n int[] faceVertexCounts = [3, 4]\n }\n}',
    );
    const file = zipSync(
      { "scene.usda": root, "texture.png": new Uint8Array(1024) },
      { level: 0 },
    );
    const { start, length } = rootUsd(file.subarray(0, 256), file.length);
    expect(usd(file.subarray(start, start + length)).rows).toContainEqual({
      section: "Meshes",
      name: "/Root/Body",
      detail: "2 faces",
    });
  });
  it("rejects compressed USDZ entries before decoding", () => {
    const file = zipSync({ "scene.usda": new Uint8Array(1024) });
    expect(() => rootUsd(file, file.length)).toThrow(/uncompressed/);
  });
  it.each([1, 2])(
    "locates the layer section independently of the flattened image for version %i",
    (version) => {
      const bytes = new Uint8Array(48);
      bytes.set(strToU8("8BPS"));
      bytes[5] = version;
      bytes[13] = 3;
      bytes[17] = 1;
      bytes[21] = 1;
      bytes[23] = 8;
      const end = version === 1 ? 38 : 42;
      bytes[end - 1] = 200;
      expect(photoshopInfo(bytes, 2 ** 33).layerEnd).toBe(end + 200);
    },
  );
});
