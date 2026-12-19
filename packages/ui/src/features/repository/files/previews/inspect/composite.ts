import { initializeCanvas, readPsd, type Layer } from "ag-psd";
import { photoshopInfo } from "../photoshop";

export type LayerRow = {
  name: string;
  visible: boolean;
  depth: number;
  detail: string;
};

export function composite(bytes: Uint8Array) {
  const info = photoshopInfo(bytes, bytes.length);
  if (
    info.width * info.height > 8_388_608 ||
    Math.max(info.width, info.height) > 16384 ||
    info.depth !== 8 ||
    !["RGB", "Grayscale"].includes(info.color)
  )
    throw new Error(
      "Interactive layers require 8-bit RGB or grayscale up to 8 megapixels and 16,384 pixels per side.",
    );
  // ag-psd types the canvas factory for the DOM. Its worker API also accepts
  // OffscreenCanvas, and only uses the 2D drawing context here.
  initializeCanvas(
    (w, h) => new OffscreenCanvas(w, h) as unknown as HTMLCanvasElement,
  );
  const doc = readPsd(bytes, {
    skipThumbnail: true,
    skipLinkedFilesData: true,
    skipCompositeImageData: true,
    imageResourcesWhitelist: [],
    totalMemoryLimit: 96 * 1024 ** 2,
  });
  const canvas = new OffscreenCanvas(doc.width, doc.height);
  const ctx = canvas.getContext("2d")!;
  const rows: LayerRow[] = [];
  const items: {
    layer: Layer;
    parent: number;
    mode: GlobalCompositeOperation;
  }[] = [];
  let approximate = false;
  function visit(layers: Layer[], parent = -1, depth = 0) {
    if (depth > 32 || rows.length + layers.length > 512)
      throw new Error("Too many nested Photoshop layers.");
    for (const layer of layers) {
      const blend = layer.blendMode ?? "normal";
      ctx.globalCompositeOperation = "source-over";
      if (blend !== "normal" && blend !== "pass through") {
        ctx.globalCompositeOperation = blend.replaceAll(
          " ",
          "-",
        ) as GlobalCompositeOperation;
        if (ctx.globalCompositeOperation === "source-over") approximate = true;
      }
      const index = rows.length;
      if (
        layer.mask ||
        layer.clipping ||
        layer.effects ||
        layer.adjustment ||
        layer.vectorMask ||
        (!layer.children && !layer.canvas)
      )
        approximate = true;
      if (layer.children && (blend !== "pass through" || layer.opacity !== 1))
        approximate = true;
      rows.push({
        name: layer.name || "Layer " + (index + 1),
        visible: !layer.hidden,
        depth,
        detail:
          (layer.children ? "Group · " : "") +
          blend +
          " · " +
          Math.round((layer.opacity ?? 1) * 100) +
          "%",
      });
      items.push({ layer, parent, mode: ctx.globalCompositeOperation });
      if (layer.children) visit(layer.children, index, depth + 1);
    }
  }
  visit(doc.children ?? []);
  if (!items.some(({ layer }) => layer.canvas))
    throw new Error("No saved raster layers to composite.");
  function draw(visible: boolean[]) {
    const alpha: number[] = [];
    ctx.clearRect(0, 0, doc.width, doc.height);
    items.forEach(({ layer, parent, mode }, i) => {
      alpha[i] = visible[i] ? (layer.opacity ?? 1) * (alpha[parent] ?? 1) : 0;
      if (!alpha[i] || !layer.canvas) return;
      ctx.globalAlpha = alpha[i];
      ctx.globalCompositeOperation = mode;
      ctx.drawImage(layer.canvas, layer.left ?? 0, layer.top ?? 0);
    });
    return canvas.transferToImageBitmap();
  }
  return { rows, draw, approximate };
}
