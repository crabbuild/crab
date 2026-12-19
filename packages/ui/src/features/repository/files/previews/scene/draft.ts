// Mechanical kernels can spend minutes resolving a large assembly. Show
// raw points only, never infer placements, units or dimensions from them.
export function draftPoints(bytes: Uint8Array, step: boolean) {
  const text = new TextDecoder().decode(bytes);
  const pattern = step
    ? /\bCARTESIAN_POINT\s*\(\s*'(?:[^']|'')*'\s*,\s*\(([^()]{1,128})\)/gi
    : /^(?:110|116),([^;\r\n]{1,60});.{0,70}P\s*\d+\s*$/gm;
  const positions = new Float32Array(120000 * 3);
  let seen = 0;
  for (const match of text.matchAll(pattern)) {
    const values = match[1].replace(/[dD]/g, "E").split(",");
    if (values.length !== 3 && (step || values.length !== 6)) continue;
    for (let i = 0; i < values.length; i += 3) {
      const x = Number(values[i]),
        y = Number(values[i + 1]),
        z = Number(values[i + 2]);
      if (
        !Number.isFinite(Math.fround(Math.abs(x) + Math.abs(y) + Math.abs(z)))
      )
        continue;
      // Reservoir sampling keeps the end of long files represented too.
      const index =
        seen < positions.length / 3
          ? seen
          : Math.floor(Math.random() * (seen + 1));
      seen++;
      if (index >= positions.length / 3) continue;
      positions[index * 3] = x;
      positions[index * 3 + 1] = z;
      positions[index * 3 + 2] = -y;
    }
  }
  if (seen < 3) return;
  const sample = positions.subarray(0, seen * 3);
  if (sample.some((value, i) => value !== sample[i % 3])) return sample;
}
