import { photoshopInfo } from "../photoshop";
import { previewBytes } from "../bytes";
import { fbx } from "./fbx";
import { prefab, unreal } from "./engine";
import type { composite } from "./composite";

let layers: ReturnType<typeof composite> | undefined;
const mib = 1024 ** 2;
async function inspect(format: string, url: string, size: number) {
  const engine = format === "uasset" || format === "umap";
  const limit = engine ? 65536 : format === "prefab" ? 8 * mib : 32 * mib;
  const partial = size > limit;
  if (format === "usdz" && size > 4 * mib) {
    const { rootUsd, usd } = await import("./usd");
    const prefix = await previewBytes(url, size, 0, 65536);
    const { start, length } = rootUsd(prefix, size);
    const data = new Uint8Array(length);
    const first = prefix.subarray(start, start + length);
    data.set(first);
    if (first.length < length)
      data.set(
        await previewBytes(
          url,
          size,
          start + first.length,
          length - first.length,
        ),
        first.length,
      );
    const report = usd(data);
    report.format = "USDZ";
    report.note = "Root layer only. Other layers and textures were skipped.";
    return report;
  }
  if (partial && !engine && format !== "prefab" && format !== "fbx")
    throw new Error(
      "Scene inspection is limited to 32 MiB. Download this project for full inspection.",
    );
  let bytes = await previewBytes(url, size, 0, Math.min(size, limit));
  if (engine) {
    // Fetch additional header bytes only for recognized Unreal packages.
    // An opaque or incorrectly named file must stay within the hex budget.
    if (
      bytes.length < 4 ||
      new DataView(bytes.buffer).getUint32(0, true) !== 0x9e2a83c1
    )
      return { generic: bytes };
    if (partial) {
      const length = Math.min(size, 4 * mib);
      const rest = await previewBytes(url, size, limit, length - limit);
      const header = new Uint8Array(length);
      header.set(bytes);
      header.set(rest, limit);
      bytes = header;
    }
    const report = unreal(bytes, format === "umap");
    if (size > bytes.length)
      report.note =
        "First 4 MiB only. Some references or thumbnails may be missing.";
    return report;
  }
  if (format === "prefab") return prefab(bytes, partial);
  if (format === "fbx") {
    const report = fbx(bytes, partial);
    if (partial)
      report.note =
        "First 32 MiB only. Connections or objects later in the file are omitted.";
    return report;
  }
  if (format === "blend") return (await import("./blender")).blender(bytes);
  return (await import("./usd")).usd(bytes);
}

type Message =
  | { format: string; url: string; size: number; prefix?: Uint8Array }
  | { visible: boolean[] };
self.onmessage = async ({ data }: MessageEvent<Message>) => {
  try {
    if ("visible" in data) {
      if (!layers) return;
      const bitmap = layers.draw(data.visible);
      self.postMessage({ bitmap }, { transfer: [bitmap] });
    } else if (data.prefix) {
      const { prefix, size, url } = data;
      const { layerEnd } = photoshopInfo(prefix, size);
      if (layerEnd > 32 * mib)
        throw new Error("Photoshop layer preview is limited to 32 MiB.");
      const bytes = new Uint8Array(Math.max(layerEnd, prefix.length));
      bytes.set(prefix);
      if (layerEnd > prefix.length)
        bytes.set(
          await previewBytes(
            url,
            size,
            prefix.length,
            layerEnd - prefix.length,
          ),
          prefix.length,
        );
      layers = (await import("./composite")).composite(bytes);
      const bitmap = layers.draw(layers.rows.map((row) => row.visible));
      self.postMessage(
        { bitmap, rows: layers.rows, approximate: layers.approximate },
        { transfer: [bitmap] },
      );
    } else {
      const report = await inspect(data.format, data.url, data.size);
      if ("generic" in report) self.postMessage(report);
      else if (!report.rows.length)
        throw new Error(
          report.note || "No supported objects found in this file.",
        );
      else self.postMessage({ report });
    }
  } catch (e) {
    self.postMessage({
      error: e instanceof Error ? e.message : "Cannot inspect this asset.",
    });
  }
};
