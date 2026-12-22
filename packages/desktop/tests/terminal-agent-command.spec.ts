import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { getExpandedEnv } from "../services/env/userShellEnv";
import { agentModels, checkProvider, helperLaunch, registerTerminalAgentCommand, type DetectedAgent } from "../services/terminal-agent-command";

vi.mock("../services/env/userShellEnv", () => ({ getExpandedEnv: vi.fn() }));

describe.skipIf(process.platform === "win32")("local terminal CLI presets", () => {
  let root: string;
  let binary: string;
  let proof: string;
  let settings: string;
  beforeEach(() => {
    root = mkdtempSync(path.join(tmpdir(), "crab-cli-preset-"));
    binary = path.join(root, "claude");
    proof = path.join(root, "output");
    settings = path.join(root, "settings.json");
    vi.stubEnv("CRAB_DESKTOP_SETTINGS_PATH", settings);
    vi.mocked(getExpandedEnv).mockImplementation(async extra => ({ PATH: root, ...extra }));
    writeFileSync(binary, '#!/bin/sh\nprintf "%s\\n" "$@" > "$PROOF"\n', { mode: 0o755 });
  });
  afterEach(() => {
    vi.unstubAllEnvs();
    vi.resetAllMocks();
    rmSync(root, { recursive: true, force: true });
  });

  function configure(config: object) {
    writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { "claude-code": { env: { PROOF: proof }, ...config } } }));
  }

  function terminal(shell = "/bin/sh") {
    const handlers = new Map<string, (...args: unknown[]) => unknown>();
    registerTerminalAgentCommand({ handle: (name, listener) => handlers.set(name, listener) }, () => shell);
    return {
      list: () => handlers.get("crab:term-agent-list")!() as Promise<DetectedAgent[]>,
      launch: (...args: string[]) => handlers.get("crab:term-agent-command")!(null, "claude-code", args) as Promise<{command: string; env: Record<string, string>}>,
    };
  }

  it("discovers local CLIs without executing them or disclosing their environment", async () => {
    configure({});
    const catalog = await terminal().list();
    expect(catalog.filter(item => item.available)).toEqual([
      { type: "claude-code", name: "Claude Code", binary: "claude", available: true, configured: false },
    ]);
    expect(existsSync(proof)).toBe(false);
  });

  it("keeps native CLI discovery separate from managed ACP launches", async () => {
    configure({});
    const request = { agent: "claude", task: "hello", acp: true } as const;
    await expect(helperLaunch(request, false)).rejects.toThrow("ACP adapter unavailable");
    const file = path.join(root, "adapter");
    writeFileSync(file, readFileSync(binary), { mode: 0o755 });
    configure({ acpPath: file, acpArgs: ["acp"], extraArgs: ["--native-only"] });
    expect((await terminal().list()).find(a => a.type === "claude-code")).toMatchObject({ available: true, acp: true });
    expect(await helperLaunch(request, false)).toMatchObject({ file, args: ["acp"], acp: { prompt: expect.stringContaining("hello") } });
    expect(existsSync(proof)).toBe(false);
    configure({ enabled: false, acpPath: file });
    await expect(helperLaunch(request, true)).rejects.toThrow("ACP adapter unavailable");
  });

  it.each([
    ["codex", "codex-acp", []], ["claude", "claude-agent-acp", []], ["antigravity", "agy", ["acp", "--process-per-session"]],
    ["opencode", "opencode", ["acp"]], ["pi", "pi-acp", []],
  ] as const)("discovers and prepares %s through its ACP entry point", async (agent, binaryName, args) => {
    const file = path.join(root, binaryName);
    writeFileSync(file, readFileSync(binary), { mode: 0o755 });
    expect((await terminal().list()).filter(item => item.acp).map(item => item.type)).toEqual([agent === "claude" ? "claude-code" : agent]);
    expect(await helperLaunch({ agent, acp: true, task: "hi" }, false)).toMatchObject({ file, args, acp: { prompt: expect.stringContaining("hi") } });
    expect(existsSync(proof)).toBe(false);
  });

  it("respects a disabled CLI and never substitutes PATH for a missing override", async () => {
    const host = terminal();
    configure({ enabled: false });
    expect((await host.list()).some(item => item.available || item.configured)).toBe(false);
    await expect(host.launch()).rejects.toThrow("not executable");
    configure({ binaryPath: path.join(root, "missing") });
    expect(await host.list()).toContainEqual(expect.objectContaining({ type: "claude-code", available: false, configured: true }));
    await expect(host.launch()).rejects.toThrow("not executable");
  });

  it("preserves argument boundaries in both saved flags and typed option values", async () => {
    const override = path.join(root, "CLI's executable");
    writeFileSync(override, readFileSync(binary), { mode: 0o755 });
    configure({ binaryPath: override, extraArgs: ["saved argument"] });
    const prompt = "what's this? $HOME; echo hello";
    const launch = await terminal().launch("--model", prompt);
    execFileSync("/bin/sh", ["-c", launch.command], { env: launch.env });
    expect(readFileSync(proof, "utf8")).toBe("saved argument\n--model\n" + prompt + "\n");
  });

  it.each(["powershell.exe", "pwsh.exe", "cmd.exe"])("quotes the configured path for %s", async shell => {
    const override = path.join(root, "CLI with spaces");
    writeFileSync(override, readFileSync(binary), { mode: 0o755 });
    configure({ binaryPath: override });
    const result = await terminal(shell).launch("--resume");
    expect(result.command).toBe(shell === "cmd.exe" ? '"' + override + '" "--resume"' : "& '" + override + "' '--resume'");
  });

  it.each([
    ["antigravity", "agy", "--conversation", ["--output-format", "stream-json", "-p"]],
    ["opencode", "opencode", "--session", ["run", "--format", "json"]],
    ["pi", "pi", "--session", ["--extension", expect.stringMatching(/pi-steer\.mjs$/), "--mode", "json", "-p"]],
  ] as const)("launches %s with its exact session and one literal prompt", async (agent, file, resume, mode) => {
    writeFileSync(path.join(root, file), readFileSync(binary), { mode: 0o755 });
    const session = agent === "opencode" ? "ses_0123456789abcdef" : crypto.randomUUID();
    const command = { agent, session, model: "provider/model", task: "inspect; echo $(test)" };
    const result = await helperLaunch(command, true);
    const options = ["--model", command.model, resume, session];
    expect(result.file).toBe(path.join(root, file));
    expect(result.args).toEqual([...(agent === "opencode" ? [...mode, ...options] : [...options, ...mode]),
      expect.stringContaining(command.task)]);
    const invalid = agent === "opencode" ? crypto.randomUUID() : "ses_0123456789abcdef";
    await expect(helperLaunch({ ...command, session: invalid }, true)).rejects.toThrow("Invalid CLI session");
  });

  it.each([
    ["codex", "codex", "-c", "model_reasoning_effort=high"],
    ["claude", "claude", "--effort", "high"],
    ["opencode", "opencode", "--variant", "high"],
    ["pi", "pi", "--thinking", "high"],
  ] as const)("passes the selected model and effort to %s as separate arguments", async (agent, file, flag, value) => {
    writeFileSync(path.join(root, file), readFileSync(binary), { mode: 0o755 });
    const task = { agent, task: "review" };
    const defaults = await helperLaunch(task, false);
    expect(defaults.args).not.toContain("--model");
    expect(defaults.args).not.toContain(flag);
    const { args } = await helperLaunch({ ...task, model: "test-1", effort: "high" }, true);
    const index = args.indexOf("--model");
    expect(args.slice(index, index + 4)).toEqual(["--model", "test-1", flag, value]);
  });

  it("rejects unsupported effort and malformed model overrides at the launch boundary", async () => {
    const task = { agent: "claude", task: "review" } as const;
    await expect(helperLaunch({ ...task, effort: "ultra" }, false)).rejects.toThrow("Unsupported effort");
    await expect(helperLaunch({ ...task, model: "--version" }, false)).rejects.toThrow("Invalid model");
  });

  it("reads only visible model IDs and supported levels from the configured Codex home", async () => {
    writeFileSync(path.join(root, "codex"), readFileSync(binary), { mode: 0o755 });
    writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { codex: { env: { CODEX_HOME: root, PROOF: proof } } } }));
    writeFileSync(path.join(root, "models_cache.json"), JSON.stringify({ models: [
      { slug: "hidden", visibility: "hide" }, { slug: "--bad", visibility: "list" },
      { slug: "active", visibility: "list", supported_reasoning_levels: [{ effort: "low" }, { effort: "unknown" }] },
    ] }));
    expect(await agentModels("codex")).toEqual([{ id: "active", levels: ["low"] }]);
    expect(existsSync(proof)).toBe(false);
  });

  it.each([
    ["pi", "provider model context max-out thinking images\\nlocal small 10k 1k no yes", { id: "local/small", levels: [] }],
    ["opencode", "local/small", { id: "local/small" }],
  ] as const)("limits the %s catalog to model choices", async (agent, rows, expected) => {
    writeFileSync(path.join(root, agent), "#!/bin/sh\nprintf '" + rows + "\\n'\n", { mode: 0o755 });
    expect(await agentModels(agent)).toEqual([expected]);
  });

  it("distinguishes authentication from availability without returning probe output", async () => {
    writeFileSync(binary, `#!/bin/sh
case "$1" in
  --version) echo 2.1.1 ;;
  --help) echo "--output-format stream-json" >&2 ;;
  auth) echo "private account details"; exit 1 ;;
esac
`);
    const diagnostic = await checkProvider("claude");
    expect(diagnostic).toMatchObject({ available: true, version: "2.1.1", auth: "signed-out", compatibility: "supported", model: "unknown" });
    expect(JSON.stringify(diagnostic)).not.toContain("private");
    expect(await checkProvider("pi")).toMatchObject({ available: false, compatibility: "unknown" });
  });

  it("rejects terminal control characters in a single argument", async () => {
    await expect(terminal().launch("first\rsecond")).rejects.toThrow("Unsupported character");
  });
});
