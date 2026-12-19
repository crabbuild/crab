// A proxy ignoring Range must never turn a small preview into a full download.
export async function* previewChunks(
  url: string,
  size: number,
  start: number,
  length: number,
  signal?: AbortSignal,
) {
  if (
    !Number.isSafeInteger(size) ||
    !Number.isSafeInteger(start) ||
    start < 0 ||
    !Number.isSafeInteger(length) ||
    size < start + length ||
    length < 0
  )
    throw new Error("Invalid file size for preview.");
  const partial = length < size;
  const span = `${start}-${start + length - 1}`;
  const headers = new Headers({ Accept: "application/octet-stream" });
  if (partial) headers.set("Range", `bytes=${span}`);
  const response = await fetch(url, { headers, signal });
  if (
    response.status !== (partial ? 206 : 200) ||
    (partial &&
      response.headers.get("content-range") !== `bytes ${span}/${size}`) ||
    !response.body
  ) {
    await response.body?.cancel();
    throw new Error(
      `Could not load the requested file bytes (HTTP ${response.status}).`,
    );
  }
  const reader = response.body.getReader();
  let offset = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    if (offset + value.length > length) {
      await reader.cancel();
      throw new Error("Preview exceeded the requested size.");
    }
    yield value;
    offset += value.length;
  }
  if (offset !== length) throw new Error("Incomplete preview data.");
}

export async function previewBytes(
  url: string,
  size: number,
  start: number,
  length: number,
  signal?: AbortSignal,
) {
  const chunks = previewChunks(url, size, start, length, signal);
  let bytes;
  let offset = 0;
  for await (const chunk of chunks) {
    bytes ??= new Uint8Array(length);
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  return bytes ?? new Uint8Array(0);
}
