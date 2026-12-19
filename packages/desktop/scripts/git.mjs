import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { accessSync, constants, readFileSync, readdirSync } from "node:fs";
import { copyFile, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { download } from "./download.mjs";
import { verifyLinuxAbi } from "./remote-runtime.mjs";

const version = "2.56.1";
const gitSource = [`https://www.kernel.org/pub/software/scm/git/git-${version}.tar.xz`, "f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f"];
const busybox = "https://frippery.org/files/busybox";
const release = "FRP-6354-g5f09fb446";
const windowsSources = [
  ["https://zlib.net/fossils/zlib-1.4.tar.gz", "02dd159783677a749c04adbdd02b55b8a2bcc7e054f51b76b549199a916ad584"],
  ["https://curl.se/download/curl-8.24.0.tar.xz", "fc2186817a3966cc99567da5d7284bcd5ed0538d654a634f666ebeeeebe4b174"],
  [`${busybox}/busybox-w32-${release}.tgz`, "950d2c73e979e54c65c7723668406d1d6e740fc474f41516a82ddae805fbf24b"],
];
const shells = {
  x64: [`${busybox}/busybox-w64-${release}.exe`, "95343c871869cc0ab57ecec26b2f9af0370eb9c954f7e5ddd017163e4e0d09a0"],
  arm64: [`${busybox}/busybox-w64a-${release}.exe`, "ef426a4967f0a4657343242e85c290a8fb3272c6145c230439c587a0a97f9969"],
};
const sources = platform => platform === "win32" ? [gitSource, ...windowsSources] : [gitSource];
const core = "libexec/git-core";

// Require the source and licenses even when generating a fresh manifest.
// Include the rest of the tree so dropped helpers and extra files fail packaging.
export function gitDigest(directory, platform) {
  const windows = platform === "win32";
  const ext = windows ? ".exe" : "";
  const required = [
    "COPYING", "README.md", "source/build-git.sh", "source/Apache-2.0.txt",
    ...sources(platform).map(([url]) => `source/${path.basename(url)}`),
    "share/git-core/templates/info/exclude", "libexec/git-core/git-submodule",
    ...["bin/git", "bin/git-upload-pack", "bin/git-receive-pack", `${core}/git-remote-http`, `${core}/git-remote-https`].map(name => name + ext),
  ];
  if (windows) required.push("zlib-LICENSE", "curl-COPYING", "busybox-LICENSE", "bin/sh.exe", `${core}/git-credential-wincred.exe`);
  if (platform === "darwin") required.push(`${core}/git-credential-osxkeychain`);
  const hash = createHash("sha256");
  const files = new Set();
  for (const entry of readdirSync(directory, { recursive: true, withFileTypes: true })) {
    if (entry.isDirectory()) continue;
    const file = path.join(entry.parentPath, entry.name);
    const name = path.relative(directory, file).split(path.sep).join("/");
    if (!entry.isFile()) throw new Error(`Invalid Git runtime entry: ${name}`);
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

async function smokeTest(directory) {
  const bin = path.join(directory, "bin");
  const env = { ...process.env, PATH: bin, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: path.join(directory, "no-config") };
  delete env.GIT_EXEC_PATH;
  delete env.GIT_TEMPLATE_DIR;
  const cwd = await mkdtemp(path.join(directory, "test-"));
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
  } finally {
    await rm(cwd, { recursive: true, force: true });
  }
}

export async function stageGit(destination) {
  const directory = path.resolve(destination, "git");
  const source = path.join(directory, "source");
  await mkdir(source, { recursive: true });
  for (const [url, checksum] of sources(process.platform)) {
    await writeFile(path.join(source, path.basename(url)), await download(url, checksum));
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
  if (windows) await writeFile(path.join(directory, "bin/sh.exe"), await download(...shells[process.arch]));
  if (process.platform === "linux") {
    verifyLinuxAbi(path.join(directory, "bin/git"));
    verifyLinuxAbi(path.join(directory, core, "git-remote-https"));
  }
  await smokeTest(directory);
  return gitDigest(directory, process.platform);
}
