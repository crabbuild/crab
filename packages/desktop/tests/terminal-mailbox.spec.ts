import { createHmac, randomBytes } from "node:crypto";
import { existsSync, readFileSync, renameSync, watch, writeFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { openMailbox } from "../services/terminal-mailbox";

vi.mock("node:fs", async original => {
  const fs = await original<typeof import("node:fs")>();
  return { ...fs, watch: vi.fn(fs.watch) };
});

afterEach(() => vi.unstubAllGlobals());

it.each([false, true])("delivers authenticated requests once and cleans up on exit (dropped events: %s)", async dropped => {
  if (dropped) {
    const fs = await vi.importActual<typeof import("node:fs")>("node:fs");
    vi.mocked(watch).mockImplementationOnce(dir => fs.watch(dir, () => {}));
  }
  const key = randomBytes(32).toString("hex");
  const env: Record<string, string> = {
    CRAB_DESKTOP_TOKEN: key, CRAB_DESKTOP_PORT: "1234", CRAB_DESKTOP_TERMINAL_ID: "helper",
  };
  const post = vi.fn(async () => Response.json([{ from: "parent", text: "hello" }]));
  vi.stubGlobal("fetch", post);
  const failed = vi.fn();
  const close = openMailbox(env, failed);
  const dir = env.CRAB_DESKTOP_MAILBOX;
  function submit(args: string[], token = key) {
    const id = randomBytes(16).toString("hex");
    const file = join(dir, id);
    const body = JSON.stringify(args);
    const proof = createHmac("sha256", token).update(id).update(body).digest("base64url");
    writeFileSync(file, proof + "\n" + body);
    renameSync(file, file + ".request");
    return file;
  }
  try {
    const invalid = submit(["receive"], "different terminal");
    const forbidden = submit(["send", "another", "data"]);
    const valid = submit(["receive"]);
    await vi.waitFor(() => {
      expect(existsSync(invalid + ".request")).toBe(false);
      expect(existsSync(forbidden + ".reply")).toBe(true);
      expect(existsSync(valid + ".reply")).toBe(true);
    }, dropped ? { timeout: 3500 } : undefined);
    expect(post).toHaveBeenCalledTimes(1);
    expect(JSON.parse(readFileSync(valid + ".reply", "utf8"))).toEqual({ value: [{ from: "parent", text: "hello" }] });
    expect(JSON.parse(readFileSync(forbidden + ".reply", "utf8")).error.code).toEqual("REQUEST_FAILED");
    expect(failed).toHaveBeenCalledOnce();
  } finally {
    close();
  }
  expect(existsSync(dir)).toBe(false);
});

it("delivers an approved instruction through the Pi steering queue only once", async () => {
  const env: Record<string, string> = { CRAB_DESKTOP_TOKEN: randomBytes(32).toString("hex") };
  const close = openMailbox(env, vi.fn());
  const events = new Map<string, () => void>();
  const sendUserMessage = vi.fn();
  try {
    for (const [key, value] of Object.entries(env)) vi.stubEnv(key, value);
    const { default: steering } = await import("../services/pi-steer.mjs");
    steering({ on: (name: string, listener: () => void) => events.set(name, listener), sendUserMessage });
    events.get("agent_start")?.();
    await expect(close.steer("Check tests")).resolves.toEqual({ accepted: true });
    expect(sendUserMessage.mock.calls).toEqual([["Check tests", { deliverAs: "steer" }]]);
  } finally {
    events.get("agent_end")?.();
    close();
    vi.unstubAllEnvs();
  }
});
