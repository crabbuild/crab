import { createHash, randomUUID } from "node:crypto";
import { mkdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import type { SafeStorage } from "./host";
import type { AcpChat } from "./acp-chat";

export type SavedTurn = AcpChat & { prompt: string; model?: string; effort?: string };
export type ChatKey = { owner: string; runId: string; cwd: string; agent: string };

export class AcpHistory {
  private pending: Promise<unknown> = Promise.resolve();
  constructor(private root: string, private vault: SafeStorage) {}

  access(key: ChatKey, turns?: SavedTurn[] | null) {
    const operation = this.pending.then(() => this.change(key, turns));
    this.pending = operation.catch(() => {});
    return operation;
  }

  private async change({ owner, runId, cwd, agent }: ChatKey, turns?: SavedTurn[] | null) {
    if (!owner || !cwd || !agent || !/^@[a-f0-9-]{36}$/.test(runId)) throw new Error("Invalid conversation");
    const scope = createHash("sha256").update(JSON.stringify([owner, runId, cwd, agent])).digest("hex");
    const file = path.join(this.root, scope + ".enc");
    if (turns === null) {
      await rm(file, { force: true });
      return;
    }
    if (!await this.vault.isAsyncEncryptionAvailable() || process.platform === "linux" &&
        ["basic_text", "unknown"].includes(this.vault.getSelectedStorageBackend())) throw new Error("Unlock your device keyring to save or reopen chats");
    if (!turns) {
      const decrypted = await this.vault.decryptStringAsync(await readFile(file));
      const saved = JSON.parse(decrypted.result);
      if (saved.scope !== scope || !Array.isArray(saved.turns) || !saved.turns.length) throw new Error("Conversation does not match this checkout");
      return saved.turns as SavedTurn[];
    }
    // Only completed, user-visible turns. Never serialize request IDs,
    // outstanding permissions, form answers, or the launch attachment envelope.
    const snapshot = turns.slice(-8).map(({ prompt, model, effort, messages, session, context, usage, inputs, settings, models, levels, error }) =>
      ({ prompt, model, effort, messages, session, context, usage, inputs, settings, models, levels, error }));
    const value = JSON.stringify({ scope, turns: snapshot });
    if (!snapshot.length || Buffer.byteLength(value) > 2 * 1024 * 1024) throw new Error("Conversation exceeds the local history limit");
    const encrypted = await this.vault.encryptStringAsync(value);
    await mkdir(this.root, { recursive: true, mode: 0o700 });
    const temp = file + "." + randomUUID();
    try {
      await writeFile(temp, encrypted, { mode: 0o600, flag: "wx" });
      await rename(temp, file);
    } finally { await rm(temp, { force: true }); }
  }
}
