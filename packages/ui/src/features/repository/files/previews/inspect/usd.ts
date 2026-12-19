import { unzipSync } from "fflate";
import { USDAParser } from "three/addons/loaders/usd/USDAParser.js";
import { USDCParser } from "three/addons/loaders/usd/USDCParser.js";
import { add, type Report } from "./report";

// The first entry of a USDZ package is its uncompressed root layer.
// Locate it from the local ZIP header without fetching the texture archive.
export function rootUsd(prefix: Uint8Array, size: number) {
  const view = new DataView(prefix.buffer, prefix.byteOffset, prefix.length);
  const nameLength = view.getUint16(26, true);
  const start = 30 + nameLength + view.getUint16(28, true);
  const length = view.getUint32(18, true);
  if (
    view.getUint32(0) !== 0x504b0304 ||
    view.getUint16(6, true) & 9 ||
    view.getUint16(8, true) !== 0 ||
    start > prefix.length ||
    !length ||
    length !== view.getUint32(22, true) ||
    start + length > size ||
    length > 32 * 1024 ** 2 ||
    !/\.usd[ac]?$/i.test(
      new TextDecoder().decode(prefix.subarray(30, 30 + nameLength)),
    )
  )
    throw new Error("Expected an uncompressed USDZ root layer up to 32 MiB.");
  return { start, length };
}

export function usd(bytes: Uint8Array) {
  const decoder = new TextDecoder();
  const report: Report = { format: "USD", rows: [] };
  function layer(data: Uint8Array, file: string) {
    const header = decoder.decode(data.subarray(0, 8));
    if (!header.startsWith("#usda") && header !== "PXR-USDC")
      throw new Error("Expected an ASCII or binary USD layer.");
    const binary = header === "PXR-USDC";
    const { specsByPath: specs } = binary
      ? new USDCParser().parseData(data.slice().buffer)
      : new USDAParser().parseData(decoder.decode(data));
    if (file) add(report, "Layers", file, binary ? "USDC" : "USDA");
    for (const [path, { fields, specType }] of Object.entries(specs)) {
      if (path === "/") continue;
      const type = fields.typeName || "Prim";
      const label = file ? file + " · " + path : path;
      if (specType === 6) {
        add(report, "Hierarchy", label, type);
        if (type === "Mesh") {
          const faces =
            specs[path + ".faceVertexCounts"]?.fields.default?.length;
          const material =
            specs[path + ".material:binding"]?.fields.targetPaths?.[0];
          add(
            report,
            "Meshes",
            label,
            [
              faces === undefined
                ? "Mesh"
                : faces === 1
                  ? "1 face"
                  : faces + " faces",
              material,
            ]
              .filter(Boolean)
              .join(" · "),
          );
        }
        if (type === "Material") add(report, "Materials", label, type);
        if (type === "SkelAnimation") add(report, "Animations", label, type);
      }
      const times = fields.timeSamples?.times;
      if (times?.length)
        add(
          report,
          "Animations",
          label,
          times.length + " samples · " + times[0] + " – " + times.at(-1),
        );
    }
  }
  if (bytes[0] === 80 && bytes[1] === 75) {
    report.format = "USDZ";
    let count = 0,
      total = 0;
    const files = unzipSync(bytes, {
      filter: (entry) => {
        if (!/\.usd[ac]?$/i.test(entry.name)) return false;
        total += entry.originalSize;
        if (++count > 32 || total > 32 * 1024 ** 2 || entry.compression !== 0)
          throw new Error(
            "Expected up to 32 uncompressed USD layers within 32 MiB.",
          );
        return true;
      },
    });
    for (const [file, data] of Object.entries(files)) layer(data, file);
    report.note =
      "Authored layers shown separately. External references stay offline.";
  } else layer(bytes, "");
  return report;
}
