// Photoshop file format, image resources. Only resource 1036 is RGB JPEG.
// Resource 1033 has reversed color channels and cannot be shown as-is.
export function photoshopInfo(bytes: Uint8Array, size: number) {
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  if (bytes.length < 34 || data.getUint32(0) !== 0x38425053)
    throw new Error("Invalid Photoshop header.");
  const version = data.getUint16(4);
  const channels = data.getUint16(12);
  const height = data.getUint32(14);
  const width = data.getUint32(18);
  const depth = data.getUint16(22);
  const mode = data.getUint16(24);
  const max = version === 1 ? 30_000 : 300_000;
  if (
    ![1, 2].includes(version) ||
    !width ||
    !height ||
    width > max ||
    height > max ||
    !channels ||
    channels > 56 ||
    ![1, 8, 16, 32].includes(depth)
  )
    throw new Error("Invalid Photoshop document dimensions or channel data.");
  const modes: Record<number, string> = {
    0: "Bitmap",
    1: "Grayscale",
    2: "Indexed",
    3: "RGB",
    4: "CMYK",
    7: "Multichannel",
    8: "Duotone",
    9: "Lab",
  };
  const format = version === 1 ? "PSD" : "PSB";
  const color = modes[mode] ?? `Mode ${mode}`;
  let offset = 30 + data.getUint32(26);
  if (offset + 4 > size) throw new Error("Invalid Photoshop color data.");
  let layerEnd = size;
  let thumbnail: Uint8Array | undefined;
  if (offset + 4 <= bytes.length) {
    const end = offset + 4 + data.getUint32(offset);
    if (end > size) throw new Error("Incomplete Photoshop image resources.");
    // PSD stores the layer section before the flattened composite. The
    // 64-bit PSB length lets us avoid reading gigabytes of trailing pixels.
    const field = version === 2 ? 8 : 4;
    if (end + field <= bytes.length) {
      const count =
        field === 8 ? Number(data.getBigUint64(end)) : data.getUint32(end);
      if (count > 0 && end + field + count <= size)
        layerEnd = end + field + count;
    }
    offset += 4;
    while (offset + 12 <= Math.min(end, bytes.length)) {
      if (data.getUint32(offset) !== 0x3842494d) break;
      const id = data.getUint16(offset + 4);
      const nameLength = bytes[offset + 6] + 1;
      // Pascal names and resource bodies are each padded to even length.
      offset += 6 + nameLength + (nameLength % 2);
      if (offset + 4 > Math.min(end, bytes.length)) break;
      const length = data.getUint32(offset);
      offset += 4;
      if (offset + length > Math.min(end, bytes.length)) break;
      if (
        id === 1036 &&
        length > 30 &&
        data.getUint32(offset) === 1 &&
        data.getUint16(offset + 28) === 0xffd8
      ) {
        thumbnail = bytes.subarray(offset + 28, offset + length);
        break;
      }
      offset += length + (length % 2);
    }
  }
  return { format, width, height, channels, depth, color, layerEnd, thumbnail };
}
