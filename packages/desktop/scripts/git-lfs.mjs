import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmod, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";

// Official release archives and LICENSE.md from the same tag. Never resolve
// "latest" during a build or depend on an LFS installation on the runner.
const version = "3.8.1";
const archives = {
  "darwin-amd64": "4292b3518e717e53c20a6c2c0696e2069a21e97500ad14b80b06bd52de8f3b72",
  "darwin-arm64": "0ba10e897e0496412cd86eacaed4ed554c97ddc29bc5c709d28faa5eaaa2222c",
  "linux-amd64": "e72cf723a4a660438862282e8aecf3885fc8123e88bfcad534cf6b941a354b75",
  "linux-arm64": "67895dd77b63329796bc5efdd47b57f218e1f7b98717ebaf936a8238dbcaec0f",
  "windows-amd64": "5bb771c12b3dacc535e912d0270a010c209d4da2e63819c5918e3547c2defed9",
  "windows-arm64": "7e70990e339efab3e793affb919355b548c9a41c5b6bb52d90267bcb84ba4784",
};
const licenseHash = "4fae9062ab5cdd5fb15486b728534d8aded8b4ae9d84b6d66a956f5162c366b6";
const sha256 = bytes => createHash("sha256").update(bytes).digest("hex");

async function download(url, expected) {
  const response = await fetch(url, { signal: AbortSignal.timeout(120_000) });
  if (!response.ok) throw new Error(`Git LFS download failed: ${response.status} ${url}`);
  const bytes = Buffer.from(await response.arrayBuffer());
  if (sha256(bytes) !== expected) throw new Error(`Git LFS checksum mismatch: ${url}`);
  return bytes;
}

export async function stageGitLfs(directory) {
  const windows = process.platform === "win32";
  const os = windows ? "windows" : process.platform;
  const arch = process.arch === "x64" ? "amd64" : process.arch;
  const target = `${os}-${arch}`;
  if (!archives[target]) throw new Error(`Unsupported Git LFS target: ${target}`);
  const name = windows ? "git-lfs.exe" : "git-lfs";
  const extension = os === "linux" ? "tar.gz" : "zip";
  const archive = `git-lfs-${target}-v${version}.${extension}`;
  const bytes = await download(`https://github.com/git-lfs/git-lfs/releases/download/v${version}/${archive}`, archives[target]);
  const license = await download(`https://raw.githubusercontent.com/git-lfs/git-lfs/v${version}/LICENSE.md`, licenseHash);
  const scratch = await mkdtemp(path.join(directory, "lfs-"));
  try {
    const file = path.join(scratch, archive);
    await writeFile(file, bytes);
    // macOS and Windows ship bsdtar with ZIP support. Linux uses GNU tar.
    const tar = windows ? path.join(process.env.SystemRoot, "System32", "tar.exe") : "tar";
    execFileSync(tar, ["-xf", file, "--strip-components=1", "-C", directory, `git-lfs-${version}/${name}`]);
    const binary = path.join(directory, name);
    if (!windows) await chmod(binary, 0o755);
    const actual = execFileSync(binary, ["version"], { encoding: "utf8" });
    if (!actual.startsWith(`git-lfs/${version} `)) throw new Error(`Unexpected Git LFS version: ${actual}`);
    await writeFile(path.join(directory, "git-lfs-LICENSE.md"), license);
    return { [name]: sha256(await readFile(binary)), "git-lfs-LICENSE.md": licenseHash };
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}
