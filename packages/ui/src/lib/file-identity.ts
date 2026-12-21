// Serialize batches and reuse one worker within each folder. Terminating the
// worker on cancellation closes the active stream and skips the remaining files.
type Progress = (index: number, bytes: number) => void;
let tail: Promise<unknown> = Promise.resolve();
function digest(
  files: File[],
  signal: AbortSignal,
  progress?: Progress,
): Promise<string[]> {
  const hashes: string[] = [];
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
      const value = event.data;
      if (
        typeof value === "object" &&
        value !== null &&
        "bytes" in value &&
        typeof value.bytes === "number"
      ) {
        progress?.(hashes.length, value.bytes);
        return;
      }
      if (
        typeof value === "object" &&
        value !== null &&
        "sha256" in value &&
        typeof value.sha256 === "string" &&
        /^[0-9a-f]{64}$/.test(value.sha256)
      ) {
        hashes.push(value.sha256);
        if (hashes.length < files.length) {
          progress?.(hashes.length, 0);
          worker.postMessage(files[hashes.length]);
          return;
        }
        close();
        resolve(hashes);
      } else {
        close();
        reject(new Error("The file could not be hashed. No upload was sent."));
      }
    };
    worker.postMessage(files[0]);
  });
}
export function hashFile(file: File, signal: AbortSignal): Promise<string> {
  return hashFiles([file], signal).then(([hash]) => hash);
}
export function hashFiles(
  files: File[],
  signal: AbortSignal,
  progress?: Progress,
): Promise<string[]> {
  if (!files.length) return Promise.resolve([]);
  const work = tail.then(() => digest(files, signal, progress));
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
