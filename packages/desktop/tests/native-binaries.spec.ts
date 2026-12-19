import { afterEach, expect, it } from "vitest";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { execFileSync } from "node:child_process";
import { nativeBinaries, withGitLfs } from "../services/native-binaries";

let directory: string | undefined;
afterEach(() => { if (directory) rmSync(directory, { recursive: true, force: true }); });

it.each(["darwin", "linux", "win32"] as const)("locates the bundled %s pair before native availability is checked", platform => {
  directory = mkdtempSync(path.join(tmpdir(), "crab-native-"));
  const agentDirectory = path.join(directory, "agent");
  mkdirSync(agentDirectory);
  const extension = platform === "win32" ? ".exe" : "";
  for (const name of ["crab", "crab-desktop-agent"]) writeFileSync(path.join(agentDirectory, name + extension), "");
  const layout = { packaged: true, appPath: directory, resourcesPath: directory, platform, arch: "x64" };
  expect(nativeBinaries(layout).crab).toBe(path.join(agentDirectory, "crab" + extension));
  rmSync(path.join(agentDirectory, "crab" + extension));
  expect(nativeBinaries(layout)).toEqual({ agent: path.join(agentDirectory, "crab-desktop-agent" + extension), crab: path.join(agentDirectory, "crab" + extension) });
});

it("adds clean and smudge defaults without replacing the repository's process filter", () => {
  directory = mkdtempSync(path.join(tmpdir(), "crab-lfs-config-"));
  const env = withGitLfs({
    ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: path.join(directory, "global"),
    GIT_CONFIG_COUNT: "1", GIT_CONFIG_KEY_0: "user.name", GIT_CONFIG_VALUE_0: "Fixture",
  });
  const git = (...args: string[]) => execFileSync("git", args, { cwd: directory, env, encoding: "utf8" }).trim();
  git("init", "--quiet");
  git("config", "--local", "filter.lfs.process", "crab lfs filter-process");
  const config = (name: string) => git("config", "--get", name);
  expect(["user.name", "filter.lfs.process", "filter.lfs.clean", "filter.lfs.smudge", "filter.lfs.required"].map(config))
    .toEqual(["Fixture", "crab lfs filter-process", "git-lfs clean -- %f", "git-lfs smudge -- %f", "true"]);
});
