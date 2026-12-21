import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";

self.onmessage = async ({ data: file }: MessageEvent<File>) => {
  try {
    const hash = sha256.create();
    const reader = file.stream().getReader();
    let bytes = 0;
    let next = 32 * 1024 * 1024;
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) break;
      hash.update(chunk.value);
      bytes += chunk.value.byteLength;
      if (bytes >= next) {
        self.postMessage({ bytes });
        next = bytes + 32 * 1024 * 1024;
      }
    }
    if (bytes !== file.size) throw new Error("Incomplete file read");
    self.postMessage({ sha256: bytesToHex(hash.digest()) });
  } catch {
    self.postMessage({ error: "File read failed" });
  }
};
