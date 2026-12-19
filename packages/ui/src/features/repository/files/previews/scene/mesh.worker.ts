import { scanShape } from "./scan";
import { loadMesh, type Scan } from "./mesh";

self.onmessage = async ({
  data,
}: MessageEvent<
  { url: string; size: number; format: string; native: boolean } | Scan
>) => {
  try {
    const mesh =
      "layout" in data
        ? await scanShape(data, (percent) => self.postMessage(percent))
        : data.format === "obj" || data.format === "stl"
          ? await loadMesh(
              data.url,
              data.size,
              data.format === "obj",
              data.native,
            )
          : await (await import("./cad")).loadCad(data);

    const transfer = [mesh.positions.buffer];
    if (mesh.cad) transfer.push(mesh.cad.colors.buffer);
    if (mesh.indices) transfer.push(mesh.indices.buffer);
    self.postMessage(mesh, { transfer });
  } catch (error) {
    self.postMessage({
      error: error instanceof Error ? error.message : "Cannot read mesh.",
    });
  }
};
