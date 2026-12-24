import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { accessSync, constants, readFileSync, readdirSync, readlinkSync, symlinkSync, unlinkSync } from "node:fs";
import { copyFile, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { download } from "./download.mjs";
import { verifyLinuxAbi } from "./remote-runtime.mjs";

const version = "2.56.1";
const gitSource = [`https://www.kernel.org/pub/software/scm/git/git-${version}.tar.xz`, "f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f"];
const busybox = "5f09fb446adf81d005f0aad9dc47eca19ac3b74c";
const windowsSources = [
  ["https://github.com/madler/zlib/releases/download/v1.4/zlib-1.4.tar.gz", "02dd159783677a749c04adbdd02b55b8a2bcc7e054f51b76b549199a916ad584"],
  ["https://curl.se/download/curl-8.24.0.tar.xz", "fc2186817a3966cc99567da5d7284bcd5ed0538d654a634f666ebeeeebe4b174"],
  [`https://github.com/rmyorston/busybox-w32/archive/${busybox}.tar.gz`, "5fe1444e4a15aa6b5f96590016df1ac994803eaf2d4042a5ec856289ad924839", "busybox-w32.tar.gz"],
];
const sources = platform => platform === "win32" ? [gitSource, ...windowsSources] : [gitSource];
const core = "libexec/git-core";
const aliases = new Map([
  ["bin/git-upload-pack", "git"],
  ["bin/git-receive-pack", "git"],
  ["bin/git-upload-archive", "git"],
  [`${core}/git-remote-https`, "git-remote-http"],
]);

// CI transfers regular files. Restore Git's argv[0] aliases only in the
// package, where relative links survive signing and installation.
export function linkGitHelpers(directory) {
  for (const [name, target] of aliases) {
    const file = path.join(directory, name);
    if (!readFileSync(file).equals(readFileSync(path.join(path.dirname(file), target)))) {
      throw new Error(`Distinct Git helper: ${name}`);
    }
    unlinkSync(file);
    symlinkSync(target, file);
  }
}

// Require the source and licenses even when generating a fresh manifest.
// Include the rest of the tree so dropped helpers and extra files fail packaging.
export function gitDigest(directory, platform) {
  const windows = platform === "win32";
  const ext = windows ? ".exe" : "";
  const required = [
    "COPYING", "README.md", "source/build-git.sh", "source/Apache-2.0.txt",
    ...sources(platform).map(([url, , file = path.basename(url)]) => `source/${file}`),
    "share/git-core/templates/info/exclude", "libexec/git-core/git-submodule",
    ...["bin/git", `${core}/git-remote-http`, ...aliases.keys()].map(name => name + ext),
  ];
  if (windows) required.push("zlib-LICENSE", "curl-COPYING", "busybox-LICENSE", "bin/sh.exe", `${core}/git-credential-wincred.exe`);
  if (platform === "darwin") required.push(`${core}/git-credential-osxkeychain`);
  const hash = createHash("sha256");
  const files = new Set();
  for (const entry of readdirSync(directory, { recursive: true, withFileTypes: true })) {
    if (entry.isDirectory()) continue;
    const file = path.join(entry.parentPath, entry.name);
    const name = path.relative(directory, file).split(path.sep).join("/");
    // Both targets must themselves be regular files. Hash the same bytes
    // under every command name before and after linking.
    const alias = !windows && entry.isSymbolicLink() && aliases.get(name) === readlinkSync(file);
    if (!entry.isFile() && !alias) throw new Error(`Invalid Git runtime entry: ${name}`);
    files.add(name);
  }
  for (const name of required) {
    if (!files.has(name)) throw new Error(`Missing Git runtime file: ${name}`);
    if (!windows && (name.startsWith("bin/") || name.startsWith(core))) accessSync(path.join(directory, name), constants.X_OK);
  }
  for (const name of [...files].sort()) {
    const bytes = readFileSync(path.join(directory, name));
    hash.update(name).update("\0").update(createHash("sha256").update(bytes).digest());
  }
  return hash.digest("hex");
}

export async function smokeTestGit(directory) {
  const bin = path.join(directory, "bin");
  const env = { ...process.env, PATH: bin, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: path.join(directory, "no-config") };
  delete env.GIT_EXEC_PATH;
  delete env.GIT_TEMPLATE_DIR;
  const cwd = await mkdtemp(path.join(tmpdir(), "crab-git-"));
  try {
    const run = (...args) => execFileSync("git", args, { cwd, env, input: "capabilities\n\n", encoding: "utf8" }).trim();
    if (run("--version") !== `git version ${version}`) throw new Error("Unexpected bundled Git version");
    if (!run("remote-https", "origin", "https://example.invalid").split(/\r?\n/).includes("fetch")) throw new Error("Git HTTPS unavailable");
    run("init", "-q", "repo");
    accessSync(path.join(cwd, "repo/.git/info/exclude"));
    run("-C", "repo", "-c", "alias.check=!git --version", "check");
    run("-C", "repo", "-c", "user.name=Build", "-c", "user.email=build@example.invalid", "commit", "--allow-empty", "-qm", "smoke");
    run("clone", "-q", "--no-local", "repo", "clone");
    if (run("-C", "clone", "log", "-1", "--format=%s") !== "smoke") throw new Error("Bundled Git clone failed");
    run("-C", "clone", "push", "-q", "origin", "HEAD:refs/heads/crab-smoke");
    run("archive", "--remote=repo", "--output=smoke.tar", "refs/heads/crab-smoke");
  } finally {
    await rm(cwd, { recursive: true, force: true });
  }
}

export async function stageGit(destination) {
  const directory = path.resolve(destination, "git");
  const source = path.join(directory, "source");
  await mkdir(source, { recursive: true });
  for (const [url, checksum, file = path.basename(url)] of sources(process.platform)) {
    await writeFile(path.join(source, file), await download(url, checksum));
  }
  await copyFile(new URL("./git-runtime.md", import.meta.url), path.join(directory, "README.md"));
  await copyFile(new URL("../../../LICENSE", import.meta.url), path.join(source, "Apache-2.0.txt"));
  const script = readFileSync(new URL("./build-git.sh", import.meta.url), "utf8").replaceAll("\r\n", "\n");
  await writeFile(path.join(source, "build-git.sh"), script);
  const windows = process.platform === "win32";
  const bash = windows ? path.join(process.env.MSYS2_LOCATION || "C:\\msys64", "usr/bin/bash.exe") : "/bin/bash";
  const env = { ...process.env };
  if (windows) {
    env.MSYSTEM = "UCRT64";
    env.CHERE_INVOKING = "1";
  }
  if (process.platform === "darwin") env.PATH = "/usr/bin:/bin:/usr/sbin:/sbin";
  execFileSync(bash, [...(windows ? ["--login"] : []), "build-git.sh"], { cwd: source, env, stdio: "inherit" });
  if (process.platform === "linux") {
    verifyLinuxAbi(path.join(directory, "bin/git"));
    verifyLinuxAbi(path.join(directory, core, "git-remote-https"));
  }
  await smokeTestGit(directory);
  return gitDigest(directory, process.platform);
}
