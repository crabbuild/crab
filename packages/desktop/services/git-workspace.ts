import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { constants, copyFile, rm, statfs } from "node:fs/promises";
import { withGitLfs } from "./native-binaries";

const prefix = "refs/worktree/crab-recovery/";
const limit = 30;

export interface Checkpoint {
  ref: string;
  sha: string;
  time: number;
  reason: string;
  branch: string;
}

export interface GitPreview {
  base: string;
  tip: string;
  target: string;
  commits: string[];
  paths: string[];
  objects: number;
  large: number;
  bytes: number;
  hydration: number;
  available: number;
  warnings: string[];
}

export function checkpointReason(method: string, params: Record<string, unknown>) {
  switch (method) {
    case "git_checkout": return "checkout";
    case "git_branch_delete": return "delete";
    case "git_discard_hunks": case "files_restore": return "discard";
    case "git_rebase": return "rebase";
    case "git_merge": return "merge";
    case "git_reset": return "reset";
    case "git_pull": case "git_pull_mode": case "git_pull_branch": return "pull";
    case "op_start": {
      const kind = (params.op as { kind?: string })?.kind;
      return kind === "Merge" ? "merge" : kind === "Rebase" ? "rebase" : "cherry-pick";
    }
    default: return null;
  }
}

function lines(output: string) {
  return output.split("\n").filter(Boolean);
}

export class GitWorkspace {
  constructor(private readonly cwd: string) {}

  // All inspection is local, including in partial clones. Batched input keeps
  // paths and object lists out of the command line and bounds process count.
  private run(args: string[], input = "", index?: string): Promise<Buffer> {
    const env = withGitLfs({ ...process.env, GIT_NO_LAZY_FETCH: "1", GIT_TERMINAL_PROMPT: "0",
      GIT_AUTHOR_NAME: "Crab Desktop", GIT_AUTHOR_EMAIL: "desktop@crab.invalid",
      GIT_COMMITTER_NAME: "Crab Desktop", GIT_COMMITTER_EMAIL: "desktop@crab.invalid" });
    for (const name of ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"]) delete env[name];
    if (index) env.GIT_INDEX_FILE = index;
    const started = Date.now();
    console.error(`DIAG git start ${args.slice(0, 3).join(" ")}`);
    return new Promise((resolve, reject) => {
      const child = execFile("git", ["--literal-pathspecs", ...args], {
        cwd: this.cwd, env, encoding: "buffer", timeout: 60_000, maxBuffer: 16 * 1024 ** 2, windowsHide: true,
      }, (error, stdout, stderr) => {
        console.error(`DIAG git end ${args.slice(0, 3).join(" ")} ${Date.now() - started}ms ${error ? "failed " + stderr.toString().slice(0, 200) : "ok"}`);
        if (error) reject(Object.assign(new Error(stderr.toString().trim() || error.message), { code: error.code }));
        else resolve(stdout);
      });
      // Git can exit before this write lands, even an empty one. Its exit status
      // decides the result; rejecting on EPIPE would fail commands that worked.
      child.stdin?.on("error", () => {});
      child.stdin?.end(input);
    });
  }

  private async git(...args: string[]) {
    return (await this.run(args)).toString().trimEnd();
  }

  private resolve(name: string) {
    return this.git("rev-parse", "--verify", "--end-of-options", name + "^{commit}");
  }

  private async optional(...args: string[]) {
    try { return await this.git(...args); }
    catch (error) {
      if ((error as { code?: number }).code === 1) return "";
      throw error;
    }
  }

  private optionalCommit(name: string) {
    return this.optional("rev-parse", "--verify", "--quiet", "--end-of-options", name + "^{commit}");
  }

  async checkpoints(): Promise<Checkpoint[]> {
    const refs = await this.git("for-each-ref", "--sort=-refname", "--format=%(objectname) %(refname)", prefix);
    return lines(refs).flatMap(line => {
      const [sha, ref] = line.split(" ");
      const [id, reason, ...branch] = ref.slice(prefix.length).split("/");
      const time = Number(id.split("-")[0]);
      return time && reason ? [{ ref, sha, time, reason, branch: branch.join("/") }] : [];
    });
  }

  private async snapshot(head: string, reason: string) {
    // Git cannot stash unmerged entries. Capture tracked working copies,
    // including conflict markers, without resolving the user's index.
    if (reason === "agent" && await this.git("ls-files", "--unmerged", "-z")) {
      const index = await this.git("rev-parse", "--path-format=absolute", "--git-path", "index");
      const scratch = index + ".crab-" + randomUUID();
      await copyFile(index, scratch, constants.COPYFILE_EXCL);
      try {
        await this.run(["add", "--update"], "", scratch);
        const tree = (await this.run(["write-tree"], "", scratch)).toString().trim();
        return await this.git("commit-tree", tree, "-p", head, "-m", "Crab Desktop", "--no-gpg-sign");
      } finally {
        await rm(scratch);
      }
    }
    // Stash create leaves the working files and user's stash stack intact.
    try { return await this.git("stash", "create", "Crab Desktop") || head; }
    catch (error) {
      // Bundled Git can exit 1 after refreshing a file restored byte-for-byte.
      // Use HEAD only when both the index and worktree still match that commit.
      if ((error as { code?: number }).code !== 1) throw error;
      await this.git("diff", "--cached", "--quiet", "--no-ext-diff", head, "--");
      await this.git("diff", "--quiet", "--no-ext-diff", "--");
      return head;
    }
  }

  async checkpoint(reason: string, deleted?: string) {
    const branch = deleted ?? await this.git("branch", "--show-current");
    const head = deleted ? await this.resolve("refs/heads/" + deleted) : await this.optionalCommit("HEAD");
    if (!head) {
      if (reason === "manual" || !branch) throw new Error("Commit once before saving a checkpoint.");
      return;
    }
    const sha = deleted ? head : await this.snapshot(head, reason);
    const id = Date.now() + "-" + randomUUID();
    const ref = prefix + id + "/" + reason + (branch ? "/" + branch : "");
    await this.git("update-ref", ref, sha, "");
    const old = (await this.checkpoints()).slice(limit);
    if (old.length) await this.run(["update-ref", "--stdin"], old.map(c => "delete " + c.ref + " " + c.sha + "\n").join(""));
  }

  async compare(ref: string, other?: string) {
    const saved = await this.checkpoints();
    const from = saved.find(c => c.ref === ref);
    const to = saved.find(c => c.ref === other);
    if (!from || (other && !to)) throw new Error("Checkpoint expired. Reopen Recovery.");
    const result = await this.git("diff", "--name-status", "--no-renames", "--no-ext-diff", "-z", from.sha, ...(to ? [to.sha] : []), "--");
    const fields = result.split("\0");
    return fields.flatMap((status, i) => i % 2 || !status ? [] : [{ status, path: fields[i + 1] }]);
  }

  async restore(ref: string, path: string) {
    const saved = (await this.checkpoints()).find(c => c.ref === ref);
    if (!saved || !path || path.split("/").some(part => !part || part === ".." || part === ".")) throw new Error("Invalid recovery target");
    const files = await this.git("ls-tree", "--name-only", "-z", saved.sha, "--", path);
    if (files !== path + "\0" || await this.git("cat-file", "-t", saved.sha + ":" + path) !== "blob") {
      throw new Error("Only individual files present at this checkpoint can be restored.");
    }
    // Never overwrite an untracked or ignored file, which a tracked-only
    // checkpoint could not recover. A detached preview remains available.
    if (await this.git("ls-files", "--others", "-z", "--", path)) throw new Error("Move untracked files aside before restoring.");
    await this.checkpoint("restore");
    await this.git("restore", "--source=" + saved.sha, "--worktree", "--", path);
  }

  private async checkoutTip(name: string) {
    const tip = await this.optionalCommit(name);
    if (tip) return tip;
    // Git checkout can create a tracking branch from a unique remote match.
    // Resolve only local tracking refs so the preview never needs a fetch.
    await this.git("check-ref-format", "--branch", name);
    const matches = lines(await this.git("for-each-ref", "--format=%(refname)", "refs/remotes/*/" + name))
      .filter(ref => ref.endsWith("/" + name));
    const preferred = matches.length > 1 ? await this.optional("config", "--get", "checkout.defaultRemote") : "";
    const ref = preferred ? matches.find(r => r === "refs/remotes/" + preferred + "/" + name) : matches[0];
    if (!ref || (!preferred && matches.length > 1)) throw new Error("Select an unambiguous branch to check out.");
    return this.resolve(ref);
  }

  async tips(kind: "push" | "checkout" | "publish", name: string, remote: string) {
    const push = kind !== "checkout";
    if (!name || (name.startsWith("-") && name !== "-")) throw new Error("Select a revision to preview.");
    const target = name === "-" ? "@{-1}" : name;
    let branch = push && name === "HEAD" ? await this.git("branch", "--show-current") : name;
    if (!branch) throw new Error("Check out a branch before pushing.");
    // The structured Crab CLI uses branch.merge, while Git's explicit
    // single-branch refspec publishes under the local branch name.
    if (kind === "publish") branch = await this.optional("config", "--get", "branch." + branch + ".merge") || branch;
    const destination = remote + "/" + branch.replace(/^refs\/heads\//, "");
    const base = await this.optionalCommit(push ? "refs/remotes/" + destination : "HEAD");
    const tip = push ? await this.resolve(target) : await this.checkoutTip(target);
    return { tip, base, target: push ? destination : name };
  }

  async preview(kind: "push" | "checkout" | "publish", name: string, remote: string): Promise<GitPreview> {
    const push = kind !== "checkout";
    const warnings: string[] = [];
    const { base, tip, target } = await this.tips(kind, name, remote);
    if (push && !base) warnings.push("No local tracking ref. Fetch to check the destination. Estimates exclude other known branches on this remote.");
    if (push && base) {
      const behind = await this.git("rev-list", "--count", tip + ".." + base);
      if (behind !== "0") warnings.push("Not a fast-forward. Remote has " + behind + " commits missing locally.");
    }
    if (!push && base) {
      try { await this.git("read-tree", "--dry-run", "-u", "-m", base, tip); }
      catch (error) { warnings.push(String(error)); }
    }
    const range = base ? [base + ".." + tip] : push ? [tip, "--not", "--remotes=" + remote] : [tip];
    const compare = base ? [base, tip] : ["--root", tip];
    // A first push may span the full repository. Keep the review useful
    // even when a Git listing exceeds the subprocess output bound.
    const listing = async (...args: string[]) => {
      try { return await this.git(...args); }
      catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "ERR_CHILD_PROCESS_STDIO_MAXBUFFER") throw error;
        warnings.push(args[0] + " output exceeds the preview limit. Counts and estimates are incomplete.");
        return "";
      }
    };
    const [log, changed, disk] = await Promise.all([
      this.git("log", "-21", "--format=%h %s", ...range, "--"),
      listing("diff-tree", "--no-commit-id", "--no-renames", "--no-abbrev", "--raw", "-r", "-z", ...compare, "--"),
      statfs(this.cwd),
    ]);
    const fields = changed.split("\0");
    const paths: string[] = [];
    const ids = new Set<string>();
    for (let i = 0; i + 1 < fields.length; i += 2) {
      const [, mode, , id] = fields[i].split(" ");
      paths.push(fields[i + 1]);
      if (mode !== "000000" && mode !== "160000") ids.add(id);
    }
    if (push) {
      const objects = await listing("rev-list", "--objects", "--no-object-names", "--missing=print", ...range, "--");
      ids.clear();
      for (const id of lines(objects)) ids.add(id.replace(/^\?/, ""));
    }
    let large = 0, bytes = 0, hydration = 0, missing = 0;
    const small: string[] = [];
    if (ids.size) {
      if (ids.size > 50000) warnings.push("Size estimate limited to the first 50,000 Git objects.");
      const sizes = await this.run(["cat-file", "--batch-check"], [...ids].slice(0, 50000).join("\n") + "\n");
      for (const line of lines(sizes.toString())) {
        const [oid, type, size] = line.split(" ");
        if (type === "missing") { missing++; continue; }
        bytes += Number(size);
        if (type === "blob" && Number(size) >= 10 * 1024 ** 2) large++;
        if (type === "blob" && Number(size) <= 1024) small.push(oid);
      }
    }
    if (missing) warnings.push(missing + " Git objects missing locally. Size excludes missing objects.");
    if (small.length > 2048) warnings.push("Pointer estimate limited to the first 2,048 small blobs.");
    if (small.length) {
      const data = await this.run(["cat-file", "--batch"], small.slice(0, 2048).join("\n") + "\n");
      for (let i = 0; i < data.length;) {
        const start = data.indexOf(10, i) + 1;
        const end = start + Number(data.toString("ascii", i, start).split(" ")[2]);
        if (!start || !Number.isSafeInteger(end) || end >= data.length) throw new Error("Incomplete Git object");
        const pointer = data.toString("utf8", start, end);
        if (/^version https:\/\/(crab\.(?:build|dev)|git-lfs\.github\.com)\/spec\/v1\r?\n/.test(pointer)) {
          const size = /^size (\d+)\r?$/m.exec(pointer);
          if (size) { large++; hydration += Number(size[1]); }
        }
        i = end + 1;
      }
    }
    const available = disk.bavail * disk.bsize;
    if (!push && bytes + hydration > available) warnings.push("Full hydration may exceed available disk space.");
    if (!base) warnings.push("Files show the tip commit only.");
    if (paths.length > 100) warnings.push("Showing 100 of " + paths.length + " changed paths.");
    return { base, tip, target, commits: lines(log), paths: paths.slice(0, 100),
      objects: ids.size, large, bytes, hydration, available, warnings };
  }
}
