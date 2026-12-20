import { rpc } from "../ipc";
import { requestConfirmation } from "./application-dialogs";
import type { LeafTab } from "./terminal-split-tree";

interface Helper {
  parent: string;
  name: string;
  cwd: string;
  branch?: string;
  reported: boolean;
  exitCode?: number;
  wake?: () => void;
}

interface Owner {
  controller: AbortController;
  repoId: string;
  root: string;
  ownerPath: string;
  foreground: () => boolean;
  append: (tab: LeafTab) => void;
}

function describe({ name, cwd, branch, exitCode, reported }: Helper) {
  return { name, cwd, branch, reported, state: exitCode === undefined ? "running" : "exited", exitCode };
}

// One instance per mounted checkout. Addresses are relative to the caller,
// never arbitrary terminal IDs, and messages never enter the PTY input stream.
export class TerminalHelpers {
  private children = new Map<string, Helper>();
  private inbox = new Map<string, { from: string; text: string }[]>();
  private launching = new Map<string, AbortController>();

  owns(id: string) {
    return this.children.has(id);
  }

  async handle(id: string, args: string[], owner: Owner) {
    const [action, name, text] = args;
    const self = this.children.get(id);
    const jobs = [...this.children].filter(([, job]) => job.parent === id);
    if (self?.exitCode !== undefined) throw new Error("Helper exited");
    if (action === "context" && args.length === 1) return self?.cwd ?? owner.root;
    if (action === "run") {
      if (self || !owner.foreground()) throw new Error("Select the parent terminal to launch a helper");
      if (this.launching.has(id) || jobs.length >= 8) throw new Error("Finish the launch or close a helper tab first");
      this.launching.set(id, owner.controller);
      try {
        return await this.run(id, args, owner);
      } finally {
        if (this.launching.get(id) === owner.controller) this.launching.delete(id);
      }
    }
    if (action === "list" && args.length === 1) return jobs.map(([, job]) => describe(job));
    if (action === "receive" && args.length === 1) {
      const messages = this.inbox.get(id) ?? [];
      this.inbox.delete(id);
      return messages;
    }
    const child = jobs.find(([, job]) => job.name === name);
    if (action === "send" && args.length === 3 && text.trim() && text.length <= 4096) {
      const to = self && name === "parent" ? self.parent : child?.[0];
      if (!to || child?.[1].exitCode !== undefined) throw new Error("No running recipient");
      const messages = this.inbox.get(to) ?? [];
      if (messages.length >= 32) throw new Error("Recipient inbox full");
      messages.push({ from: self?.name ?? "parent", text });
      this.inbox.set(to, messages);
      if (self) {
        self.reported = true;
        self.wake?.();
      }
      return { queued: true };
    }
    if (!child || args.length !== 2) throw new Error("Check the helper name and crab terminal --help");
    const [childId, job] = child;
    if (action === "stop" && job.exitCode === undefined) {
      await window.crab.termKill(childId);
      return { stopping: name };
    }
    if (action !== "wait") throw new Error("Expected wait or stop for a running helper");
    if (job.wake) throw new Error("Already waiting for this helper");
    const messages = () => this.inbox.get(id);
    const index = () => messages()?.findIndex(item => item.from === name) ?? -1;
    if (index() < 0 && job.exitCode === undefined) {
      await new Promise<void>(resolve => {
        const timer = setTimeout(() => job.wake?.(), 30000);
        const wake = () => {
          owner.controller.signal.removeEventListener("abort", wake);
          clearTimeout(timer);
          delete job.wake;
          resolve();
        };
        job.wake = wake;
        owner.controller.signal.addEventListener("abort", wake, { once: true });
      });
      owner.controller.signal.throwIfAborted();
    }
    if (!this.children.has(childId)) throw new Error("Terminal closed");
    const i = index();
    if (i >= 0) return messages()?.splice(i, 1)[0];
    return job.exitCode === undefined ? { timeout: true } : describe(job);
  }

  private async run(parent: string, args: string[], owner: Owner) {
    const [, bg, flag, name, ...rest] = args;
    if (bg !== "--bg" || flag !== "--name" || !name || !/^[a-zA-Z0-9][\w-]{0,31}$/.test(name) || name === "parent") {
      throw new Error("Expected run --bg --name <name> [--worktree <branch>|--shared] [--model <model>] <codex|claude> <task>");
    }
    for (const job of this.children.values()) {
      if (job.parent === parent && job.name === name) throw new Error("Helper name already in use");
    }
    const suffix = name + "-" + crypto.randomUUID().slice(0, 8);
    const shared = rest[0] === "--shared";
    let branch: string | undefined;
    if (shared) rest.shift();
    else {
      branch = rest[0] === "--worktree" ? rest.splice(0, 2)[1] : "codex/" + suffix;
      if (!branch || !/^[\w][\w.-]*(\/[\w][\w.-]*)*$/.test(branch) || branch.includes("..") || branch.length > 128) {
        throw new Error("Invalid worktree branch");
      }
    }
    let model: string | undefined;
    if (rest[0] === "--model") {
      model = rest.splice(0, 2)[1];
      if (!model || !/^[a-zA-Z0-9][\w./:-]{0,127}$/.test(model)) throw new Error("Invalid model name");
    }
    const [agent, task] = rest;
    if (rest.length !== 2 || (agent !== "codex" && agent !== "claude") || !task.trim() || task.length > 600) {
      throw new Error("Choose codex or claude and quote a task of up to 600 characters");
    }
    const check = () => {
      if (owner.controller.signal.aborted || !owner.foreground()) throw new Error("Parent terminal no longer active");
    };
    const agents = await window.crab.termAgentList();
    if (!agents.some(a => a.binary === agent && a.available)) throw new Error(agent + " CLI unavailable");
    if (branch && !(await window.crab.getCapabilities(owner.repoId)).canWorktree) throw new Error("Worktrees unavailable");
    let cwd = shared ? owner.root : owner.root.replace(/[\\/]+$/, "") + "-crab-" + suffix;
    const destination = branch ? "a new pointer-only worktree at HEAD on " + branch : "your current checkout including local changes";
    check();
    const label = model ? agent + " (" + model + ")" : agent;
    const permissions = agent === "claude"
      ? "Allow Claude Code to receive messages and reply to this parent without further prompts."
      : "Codex uses its configured permissions and provider.";
    const approved = await requestConfirmation(
      "Run " + label + " as " + name + " in " + destination + "?\n" + cwd + "\n" + permissions + "\nTask: " + task, owner.controller.signal,
    );
    if (!approved) throw new Error("Launch declined or expired");
    check();
    if (branch) {
      const result = await rpc.gitWorktreeAdd(owner.repoId, {
        path: cwd, branch, create_branch: true, start_point: "HEAD", hydration: "pointers_only",
      });
      if (!result.created || !result.path) throw new Error("Worktree was not created");
      cwd = result.path;
    }
    try {
      check();
      const { id } = await window.crab.termSpawn({
        cwd, ownerPath: owner.ownerPath, sessionType: "in-process", helper: { agent, task, model },
      });
      if (owner.controller.signal.aborted) {
        await window.crab.termKill(id);
        throw new Error("Parent terminal closed");
      }
      const job = { parent, name, cwd, branch, reported: false };
      this.children.set(id, job);
      owner.append({ id, title: name, shell: "", cwd, helper: true, presetName: name, resolvedSessionType: "in-process" });
      return describe(job);
    } catch (error) {
      if (!branch) throw error;
      throw new Error(String(error) + ". Worktree retained at " + cwd);
    }
  }

  exit(id: string, code: number) {
    const job = this.children.get(id);
    if (!job) {
      this.close(id);
      return;
    }
    job.exitCode = code;
    job.wake?.();
    this.inbox.delete(id);
    // A CLI can exit successfully after denying its own tool request.
    return job.reported;
  }

  close(id: string) {
    this.launching.get(id)?.abort();
    this.launching.delete(id);
    this.inbox.delete(id);
    for (const [key, job] of this.children) {
      if (key !== id && job.parent !== id) continue;
      if (key !== id && job.exitCode === undefined) void window.crab.termKill(key);
      job.wake?.();
      this.children.delete(key);
      this.inbox.delete(key);
      const messages = this.inbox.get(job.parent);
      if (messages) this.inbox.set(job.parent, messages.filter(message => message.from !== job.name));
    }
  }
}
