import * as path from "node:path";

interface NativeLayout {
  packaged: boolean;
  appPath: string;
  resourcesPath: string;
  platform: NodeJS.Platform;
  arch: string;
}

export function nativeBinaries(layout: NativeLayout): { agent: string; crab: string } {
  const directory = layout.packaged
    ? path.join(layout.resourcesPath, "agent")
    : path.join(layout.appPath, "resources", "native", `${layout.platform === "win32" ? "win" : layout.platform === "darwin" ? "mac" : layout.platform}-${layout.arch}`);
  const extension = layout.platform === "win32" ? ".exe" : "";
  const agent = path.join(directory, `crab-desktop-agent${extension}`);
  const crab = path.join(directory, `crab${extension}`);
  return { agent, crab };
}

// These defaults live only in the local sidecar's Git children. A configured
// process filter takes precedence, including Crab Storage's own LFS transport.
export function withGitLfs(env: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
  const result = { ...env };
  let count = Number(env.GIT_CONFIG_COUNT ?? 0);
  if (!Number.isSafeInteger(count) || count < 0) throw new Error("Invalid GIT_CONFIG_COUNT");
  for (const [key, value] of [
    ["filter.lfs.clean", "git-lfs clean -- %f"],
    ["filter.lfs.smudge", "git-lfs smudge -- %f"],
    ["filter.lfs.required", "true"],
  ]) {
    result[`GIT_CONFIG_KEY_${count}`] = key;
    result[`GIT_CONFIG_VALUE_${count}`] = value;
    count++;
  }
  result.GIT_CONFIG_COUNT = String(count);
  return result;
}
