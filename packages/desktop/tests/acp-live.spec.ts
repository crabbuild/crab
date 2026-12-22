import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { expect, it } from "vitest";
import { AcpSessions, discoverAcp } from "../services/acp-session";
import { helperLaunch } from "../services/terminal-agent-command";
import { AgentOutput } from "../services/terminal-agent-output";
import { providerIds } from "../services/terminal-providers";

// Explicit opt-in only. Each provider can bill four short turns and one cancelled prompt to the local account.
for (const agent of providerIds) {
  const enabled = process.env.CRAB_LIVE_ACP?.split(",").includes(agent);
  it(agent + " answers and recalls a nonce in the same ACP session", { skip: !enabled, timeout: 300000 }, async () => {
    const nonce = randomUUID().slice(0, 8);
    const cli = await helperLaunch({ agent, task: "qualification", acp: true }, false);
    const cwd = mkdtempSync(path.join(tmpdir(), "crab-acp-live-"));
    const runtime = new AcpSessions();
    const conversationId = randomUUID();
    const env = { ...process.env, ...cli.env } as Record<string, string>;
    const recall = "Use no tools. Reply with only the code from my first message.";
    async function turn(prompt: string, session?: string, action?: "queue" | "stop") {
      const output = new AgentOutput(agent);
      const child = runtime.spawn(cli.file, cli.args, cwd, env, { prompt, session, conversationId, agent }, output);
      let delivered = false;
      child.onData(() => {
        queueMicrotask(() => {
          if (!output.control || delivered || !action) return;
          delivered = true;
          if (action === "stop") child.write("\x03");
          else void output.steer(recall, { display: recall, mode: "queue" });
        });
        const pending = output.result.acp?.permission;
        if (pending) child.write(pending.id + ":");
      });
      const timer = setTimeout(() => child.kill(), 90000);
      try {
        output.finish(await new Promise<number>(done => child.onExit(done)));
        expect(output.result.exitCode, output.result.acp?.error).toBe(action === "stop" ? 130 : 0);
        if (action) expect(delivered).toBe(true);
        if (action === "queue") expect(output.result.acp?.inputs).toMatchObject([{ state: "sent", text: recall }]);
        if (action !== "stop") expect(output.result.finalAnswer?.includes(nonce)).toBe(true);
        return { id: output.result.acp?.session, pid: child.pid, warm: output.result.acp?.warm };
      } finally {
        clearTimeout(timer);
      }
    }
    try {
      const catalog = await discoverAcp(cli.file, cli.args, env);
      for (const model of catalog.models ?? []) expect(model.id).toBeTruthy();
      const { id, pid } = await turn("Use no tools. Remember this code and reply only with it. " + nonce);
      expect(id).toBeTruthy();
      expect(await turn(recall, id, "queue")).toEqual({ id, pid, warm: true });
      expect(await turn(recall, id, "stop")).toEqual({ id, pid, warm: true });
      expect(await turn(recall, id)).toMatchObject({ id, warm: false });
    } finally {
      runtime.close();
      rmSync(cwd, { recursive: true, force: true });
    }
  });
}
