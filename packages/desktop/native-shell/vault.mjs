import { createCipheriv, createDecipheriv, randomBytes } from "node:crypto";
import { AsyncEntry } from "@napi-rs/keyring";

// The vault belongs to a native profile. Keep its encryption key in the OS
// credential store and never substitute a plaintext backend when locked.
export function profileVault(profile) {
  let pending;
  function key() {
    return pending ??= (async () => {
      const entry = new AsyncEntry("dev.crab.desktop.native", profile);
      const saved = await entry.getPassword();
      if (saved !== null) return Buffer.from(saved, "base64");
      const bytes = randomBytes(32);
      await entry.setPassword(bytes.toString("base64"));
      return bytes;
    })().catch(error => {
      pending = undefined;
      throw error;
    });
  }

  return {
    async isAsyncEncryptionAvailable() {
      try { await key(); return true; } catch { return false; }
    },
    getSelectedStorageBackend: () => "keyring",
    async encryptStringAsync(text) {
      const nonce = randomBytes(12);
      const cipher = createCipheriv("aes-256-gcm", await key(), nonce);
      const ciphertext = Buffer.concat([cipher.update(text, "utf8"), cipher.final()]);
      return Buffer.concat([nonce, cipher.getAuthTag(), ciphertext]);
    },
    async decryptStringAsync(bytes) {
      const decipher = createDecipheriv("aes-256-gcm", await key(), bytes.subarray(0, 12));
      decipher.setAuthTag(bytes.subarray(12, 28));
      return { shouldReEncrypt: false, result: Buffer.concat([decipher.update(bytes.subarray(28)), decipher.final()]).toString("utf8") };
    },
  };
}
