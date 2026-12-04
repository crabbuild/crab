// Serialize whole-file WebCrypto work: digest copies its BufferSource. A worker
// protects responsiveness, not a constant-memory promise for large assets.
let tail: Promise<unknown> = Promise.resolve();
function digest(file: File, signal: AbortSignal): Promise<string> {
  signal.throwIfAborted();
  const worker = new Worker(
    new URL("./file-identity.worker.ts", import.meta.url),
    { type: "module", name: "Crab file SHA256" },
  );
  return new Promise((resolve, reject) => {
    const close = () => {
      worker.terminate();
      signal.removeEventListener("abort", cancel);
    };
    const cancel = () => {
      close();
      reject(
        signal.reason ?? new DOMException("Hashing cancelled", "AbortError"),
      );
    };
    signal.addEventListener("abort", cancel, { once: true });
    worker.onerror = () => {
      close();
      reject(new Error("File hashing is unavailable. No upload was sent."));
    };
    worker.onmessage = (event: MessageEvent<unknown>) => {
      close();
      const value = event.data;
      if (
        typeof value === "object" &&
        value !== null &&
        "sha256" in value &&
        typeof value.sha256 === "string" &&
        /^[0-9a-f]{64}$/.test(value.sha256)
      )
        resolve(value.sha256);
      else
        reject(new Error("The file could not be hashed. No upload was sent."));
    };
    worker.postMessage(file);
  });
}
export function hashFile(file: File, signal: AbortSignal): Promise<string> {
  const work = tail.then(() => digest(file, signal));
  tail = work.catch(() => undefined);
  // Queued cancellation is visible immediately without releasing the preceding
  // owner's active worker or allowing a later file to bypass the queue.
  return new Promise((resolve, reject) => {
    const cancel = () =>
      reject(
        signal.reason ?? new DOMException("Hashing cancelled", "AbortError"),
      );
    signal.addEventListener("abort", cancel, { once: true });
    if (signal.aborted) cancel();
    work
      .then(resolve, reject)
      .finally(() => signal.removeEventListener("abort", cancel));
  });
}
