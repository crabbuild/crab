import { rpc } from "../ipc";
import { requestConfirmation } from "./application-dialogs";
import type { LeafTab } from "./terminal-split-tree";
import { isCommit, modelName, runChanges, runLimit, validBranch, verifyRun, type AgentRun } from "./terminal-runs";
import type { ProgramState } from "./terminal-program-status";

interface Activity {
  lastActivityAt: number;
  activity?: ProgramState;
  shown?: ProgramState | "quiet";
}

interface Helper extends AgentRun, Activity {
  parent: string;
  wake?: () => void;
}

interface Owner {
  controller: AbortController;
  repoId: string;
  root: string;
  ownerPath: string;
  foreground: () => boolean;
  append: (tab: LeafTab) => void;
  review?: (run: AgentRun) => void;
}

function record({ runId, name, agent, model, cwd, branch, base, startedAt, reported, exitCode }: AgentRun): AgentRun {
  return { runId, name, agent, model, cwd, branch, base, startedAt, reported, exitCode };
}

// One instance per mounted checkout. Addresses are relative to the caller,
// never arbitrary terminal IDs, and messages never enter the PTY input stream.
export class TerminalHelpers {
  private children = new Map<string, Helper>();
  private inbox = new Map<string, { from: string; text: string }[]>();
  private launching = new Map<string, AbortController>();

  history: AgentRun[] = [];
  private tracking = new Map<string, Activity>();
  private continuing = new Set<string>();

  constructor(
    private readonly changed?: (id: string, state?: ProgramState | "quiet") => void,
    private readonly reportsChanged?: (count: number) => void,
  ) {}

  private countReports() {
    let count = 0;
    for (const [id, messages] of this.inbox) {
      if (!this.children.has(id)) count += messages.length;
    }
    this.reportsChanged?.(count);
  }

  get trackingAgents() {
    return this.tracking.size > 0;
  }

  track(id: string, entry: Activity = { lastActivityAt: Date.now() }) {
    this.tracking.set(id, entry);
    this.refresh(id, entry);
  }

  private state(entry: Activity) {
    return entry.activity ?? (Date.now() - entry.lastActivityAt >= 30_000 ? "quiet" : "working");
  }

  private refresh(id: string, entry: Activity) {
    const state = this.state(entry);
    if (entry.shown === state) return;
    entry.shown = state;
    this.changed?.(id, state);
  }

  checkActivity() {
    for (const [id, entry] of this.tracking) this.refresh(id, entry);
  }

  finishPreset(id: string, code: number) {
    if (!this.children.has(id) && this.tracking.delete(id)) this.changed?.(id, code ? "error" : "done");
  }

  private remember(job: Helper) {
    if (!job.branch) return;
    this.history = [record(job), ...this.history.filter(item => item.runId !== job.runId)].slice(0, runLimit);
  }

  output(id: string) {
    const entry = this.tracking.get(id);
    if (!entry) return;
    entry.lastActivityAt = Date.now();
    if (entry.shown === "quiet") this.refresh(id, entry);
  }

  signal(id: string, state?: ProgramState) {
    const entry = this.tracking.get(id);
    if (!entry) {
      if (!this.children.has(id)) this.changed?.(id, state);
      return;
    }
    entry.activity = state;
    this.refresh(id, entry);
  }

  private describe(job: Helper) {
    const unread = this.inbox.get(job.parent)?.filter(message => message.from === job.name).length ?? 0;
    const running = job.exitCode === undefined;
    return { ...record(job), state: running ? "running" : "exited", unread,
      lastActivityAt: job.lastActivityAt, activity: running ? this.state(job) : undefined } as const;
  }

  // The user can review every run. CLI callers see only their own live
  // children and, from a selected parent, previous isolated worktrees.
  private retained() {
    const open = new Set(Array.from(this.children.values(), job => job.runId));
    return this.history.filter(run => !open.has(run.runId) && !this.continuing.has(run.runId))
      .map(run => ({ ...run, state: run.exitCode === undefined ? "interrupted" : "exited" } as const));
  }

  runs() {
    const live = Array.from(this.children.values(), job => this.describe(job)).reverse();
    return [...live, ...this.retained()];
  }

  owns(id: string) {
    return this.children.has(id);
  }

  async handle(id: string, args: string[], owner: Owner) {
    const [action, name, text] = args;
    const self = this.children.get(id);
    const jobs = [...this.children].filter(([, job]) => job.parent === id);
    if (self?.exitCode !== undefined) throw new Error("Helper exited");
    if (action === "context" && args.length === 1) return self?.cwd ?? owner.root;
    if (action === "signal" && args.length === 2) {
      if (name !== "working" && name !== "blocked" && name !== "idle" && name !== "clear") throw new Error("Invalid activity signal");
      this.signal(id, name === "clear" ? undefined : name);
      return { signal: name };
    }
    const selectedParent = !self && owner.foreground();
    if (action === "history" && args.length === 1 && selectedParent) {
      return this.retained();
    }
    const retained = selectedParent && name?.startsWith("@")
      ? this.retained().find(item => item.runId === name) : undefined;
    if (action === "run" || action === "continue") {
      if (!selectedParent) throw new Error("Select the parent terminal to launch a helper");
      if (this.launching.has(id) || jobs.length >= 8) throw new Error("Finish the launch or close a helper tab first");
      this.launching.set(id, owner.controller);
      try {
        if (action === "continue") {
          if (!retained || args.length !== 3) throw new Error("Choose a retained run ID from history and supply a new task");
          this.continuing.add(retained.runId);
          return await this.run(id, ["run", "--bg", "--name", retained.name, retained.agent, text], owner, retained);
        }
        return await this.run(id, args, owner);
      } finally {
        if (retained && action === "continue") this.continuing.delete(retained.runId);
        if (this.launching.get(id) === owner.controller) this.launching.delete(id);
      }
    }
    if (action === "list" && args.length === 1) return jobs.map(([, job]) => this.describe(job));
    if (action === "receive" && args.length === 1) {
      const messages = this.inbox.get(id) ?? [];
      this.inbox.delete(id);
      if (!self && messages.length) this.countReports();
      return messages;
    }
    const child = jobs.find(([, job]) => job.name === name);
    if (action === "status" && args.length === 2 && child) return this.describe(child[1]);
    if ((action === "review" || action === "changes") && args.length === 2) {
      const run = child?.[1] ?? retained;
      if (!run || self) throw new Error("No matching helper or retained run");
      if (action === "changes") return (await runChanges(owner.repoId, run)).changes;
      if (!selectedParent || !owner.review) throw new Error("Select the parent terminal for review");
      owner.review(record(run));
      return { opened: run.runId };
    }
    if (action === "send" && args.length === 3 && text.trim() && text.length <= 4096) {
      const to = self && name === "parent" ? self.parent : child?.[0];
      if (!to || child?.[1].exitCode !== undefined) throw new Error("No running recipient");
      const messages = this.inbox.get(to) ?? [];
      if (messages.length >= 32) throw new Error("Recipient inbox full");
      messages.push({ from: self?.name ?? "parent", text });
      this.inbox.set(to, messages);
      if (self) {
        self.reported = true;
        this.countReports();
        this.output(id);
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
    if (i >= 0) {
      const message = messages()?.splice(i, 1)[0];
      this.countReports();
      return message;
    }
    return job.exitCode === undefined ? { timeout: true } : this.describe(job);
  }

  private async run(parent: string, args: string[], owner: Owner, retained?: AgentRun) {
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
    if (retained) branch = retained.branch;
    else if (shared) rest.shift();
    else {
      branch = rest[0] === "--worktree" ? rest.splice(0, 2)[1] : "codex/" + suffix;
      if (!validBranch(branch)) {
        throw new Error("Invalid worktree branch");
      }
    }
    let model = retained?.model;
    if (rest[0] === "--model") {
      model = rest.splice(0, 2)[1];
      if (!model || !modelName.test(model)) throw new Error("Invalid model name");
    }
    const [agent, task] = rest;
    if (rest.length !== 2 || (agent !== "codex" && agent !== "claude") ||
        !task.trim() || task.length > 600 || /[\p{Cc}\p{Bidi_Control}]/u.test(task)) {
      throw new Error("Choose codex or claude and quote a task of up to 600 characters");
    }
    const check = () => {
      if (owner.controller.signal.aborted || !owner.foreground()) throw new Error("Parent terminal no longer active");
    };
    const agents = await window.crab.termAgentList();
    if (!agents.some(a => a.binary === agent && a.available)) throw new Error(agent + " CLI unavailable");
    if (branch && !(await window.crab.getCapabilities(owner.repoId)).canWorktree) throw new Error("Worktrees unavailable");
    let base = retained?.base;
    let cwd = retained ? retained.cwd : shared ? owner.root : owner.root.replace(/[\\/]+$/, "") + "-crab-" + suffix;
    const destination = retained ? "the existing worktree on " + branch + " with a new task and no prior conversation" : branch ? "a new pointer-only worktree at HEAD on " + branch : "your current checkout including local changes";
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
    if (retained) {
      await verifyRun(owner.repoId, retained);
    } else if (branch) {
      const result = await rpc.gitWorktreeAdd(owner.repoId, {
        path: cwd, branch, create_branch: true, start_point: "HEAD", hydration: "pointers_only",
      });
      if (!result.created || !result.path) throw new Error("Worktree was not created");
      cwd = result.path;
      if (isCommit(result.worktree?.head)) base = result.worktree.head;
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
      const startedAt = Date.now();
      const job: Helper = { runId: retained?.runId ?? "@" + crypto.randomUUID(), agent, model, startedAt,
        lastActivityAt: startedAt, parent, name, cwd, branch, base, reported: false };
      this.remember(job);
      this.children.set(id, job);
      this.track(id, job);
      owner.append({ id, title: name, shell: "", cwd, helper: true, presetName: name, resolvedSessionType: "in-process" });
      return this.describe(job);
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
    this.tracking.delete(id);
    job.exitCode = code;
    this.remember(job);
    job.wake?.();
    this.inbox.delete(id);
    // A CLI can exit successfully after denying its own tool request.
    return job.reported;
  }

  close(id: string) {
    this.tracking.delete(id);
    this.launching.get(id)?.abort();
    this.launching.delete(id);
    this.inbox.delete(id);
    for (const [key, job] of this.children) {
      if (key !== id && job.parent !== id) continue;
      if (key !== id && job.exitCode === undefined) void window.crab.termKill(key);
      job.wake?.();
      this.tracking.delete(key);
      this.children.delete(key);
      this.inbox.delete(key);
      const messages = this.inbox.get(job.parent);
      if (messages) this.inbox.set(job.parent, messages.filter(message => message.from !== job.name));
      this.countReports();
    }
  }
}
