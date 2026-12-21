import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { expect, it } from "vitest";
import { spawnAcp } from "../services/acp-session";
import { helperLaunch } from "../services/terminal-agent-command";
import { AgentOutput } from "../services/terminal-agent-output";
import { providerIds } from "../services/terminal-providers";

// Explicit opt-in only. Each provider can bill two short turns to the local account.
for (const agent of providerIds) {
  const enabled = process.env.CRAB_LIVE_ACP?.split(",").includes(agent);
  it.skipIf(!enabled)(agent + " answers and recalls a nonce in the same ACP session", async () => {
    const nonce = randomUUID().slice(0, 8);
    const cli = await helperLaunch({ agent, task: "qualification", acp: true }, false);
    const cwd = mkdtempSync(path.join(tmpdir(), "crab-acp-live-"));
    async function turn(prompt: string, session?: string) {
      const output = new AgentOutput(agent);
      const child = spawnAcp(cli.file, cli.args, cwd, { ...process.env, ...cli.env } as Record<string, string>, { prompt, session }, output.result);
      child.onData(() => {
        const pending = output.result.acp?.permission;
        if (pending) child.write(pending.id + ":");
      });
      const timer = setTimeout(() => child.kill(), 90000);
      try {
        output.finish(await new Promise<number>(done => child.onExit(done)));
        expect(output.result.exitCode, output.result.acp?.error).toBe(0);
        expect(output.result.finalAnswer?.includes(nonce)).toBe(true);
        return output.result.acp?.session;
      } finally {
        clearTimeout(timer);
      }
    }
    try {
      const id = await turn("Use no tools. Remember this code and reply only with it. " + nonce);
      expect(id).toBeTruthy();
      expect(await turn("Use no tools. Reply with only the code from my previous message.", id)).toBe(id);
    } finally {
      rmSync(cwd, { recursive: true, force: true });
    }
  }, 190000);
}
