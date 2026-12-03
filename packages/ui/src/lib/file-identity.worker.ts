self.onmessage = async (event: MessageEvent<File>) => {
  try {
    const bytes = await event.data.arrayBuffer();
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    const sha256 = Array.from(new Uint8Array(digest), (byte) =>
      byte.toString(16).padStart(2, "0"),
    ).join("");
    self.postMessage({ sha256 });
  } catch {
    self.postMessage({
      error:
        "The file could not be hashed. Reselect the original file before uploading.",
    });
  }
};
