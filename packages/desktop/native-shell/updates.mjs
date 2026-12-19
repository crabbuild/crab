import { execFile, spawn } from "node:child_process";
import { createHash, createPublicKey, verify } from "node:crypto";
import { once } from "node:events";
import { createReadStream, createWriteStream } from "node:fs";
import { chmod, mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import path from "node:path";
import { pipeline } from "node:stream/promises";
import { promisify } from "node:util";

const run = promisify(execFile);
const repo = "crabbuild/crab";
const sums = "SHA256SUMS-desktop.txt";
const maxBytes = 1024 ** 3;
const channels = ["alpha", "beta", "rc", "stable"];

// Match the release assembler's restricted version grammar. A preview
// can graduate into a more stable channel but never go the other way.
function versionParts(text) {
  const match = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(alpha|beta|rc)\.(0|[1-9]\d*))?$/.exec(text);
  if (!match) return;
  const parts = [...match.slice(1, 4).map(Number), channels.indexOf(match[4] ?? "stable"), Number(match[5] ?? 0)];
  if (parts.every(Number.isSafeInteger)) return parts;
}

export function installerSuffix(platform, arch, appImage) {
  if (platform === "darwin" && ["arm64", "x64"].includes(arch)) return "mac-" + arch + ".zip";
  if (platform === "win32" && arch === "x64") return "win-x64.exe";
  if (platform === "linux" && arch === "x64") return appImage ? "linux-x86_64.AppImage" : "linux-amd64.deb";
}

export function selectRelease(releases, current, suffix) {
  const installed = versionParts(current);
  if (!installed) throw new Error("Invalid installed version");
  let best = installed;
  let selected;
  for (const release of releases) {
    if (release.draft || !release.tag_name?.startsWith("v")) continue;
    const version = release.tag_name.slice(1);
    const parts = versionParts(version);
    if (!parts || parts[3] < installed[3] || (release.prerelease && parts[3] === 3)) continue;
    const first = parts.findIndex((part, i) => part !== best[i]);
    if (first < 0 || parts[first] < best[first]) continue;
    const name = "Crab-" + version + "-" + suffix;
    const asset = release.assets.find(file => file.name === name);
    if (!asset || ![sums, sums + ".sig"].every(key => release.assets.some(file => file.name === key))) continue;
    if (!Number.isSafeInteger(asset.size) || asset.size < 1 || asset.size > maxBytes) throw new Error("Invalid installer size");
    selected = { version, name, size: asset.size };
    best = parts;
  }
  return selected;
}

async function request(url, signal, timeout = 20_000) {
  const response = await fetch(url, { signal: AbortSignal.any([signal, AbortSignal.timeout(timeout)]) });
  if (!response.ok || !response.body) throw new Error("Update request failed");
  return response.body;
}

async function read(url, limit, signal) {
  const chunks = [];
  for await (const chunk of await request(url, signal)) {
    limit -= chunk.length;
    if (limit < 0) throw new Error("Update metadata too large");
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

export async function checkRelease(current, suffix, publicKey, signal) {
  const data = await read("https://api.github.com/repos/" + repo + "/releases?per_page=20", 8 * 1024 * 1024, signal);
  const candidate = selectRelease(JSON.parse(data.toString()), current, suffix);
  if (!candidate) return;
  // Neither the renderer nor release metadata can supply a download URL.
  const base = "https://github.com/" + repo + "/releases/download/v" + candidate.version + "/";
  const [bytes, signature] = await Promise.all([read(base + sums, 65536, signal), read(base + sums + ".sig", 64, signal)]);
  const key = createPublicKey(publicKey);
  if (key.asymmetricKeyType !== "ed25519" || !verify(null, bytes, key, signature)) throw new Error("Invalid update signature");
  const entries = bytes.toString().split("\n").filter(line => line.slice(64) === "  " + candidate.name);
  if (entries.length !== 1 || !/^[a-f0-9]{64}  /.test(entries[0])) throw new Error("Missing signed installer digest");
  return { ...candidate, url: base + candidate.name, hash: entries[0].slice(0, 64) };
}

async function verifyFile(file, expected) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  if (hash.digest("hex") !== expected) throw new Error("Invalid installer checksum");
}

export async function downloadRelease(candidate, profile, signal, progress) {
  const directory = path.join(profile, "updates");
  await mkdir(directory, { recursive: true, mode: 0o700 });
  const stage = await mkdtemp(path.join(directory, "download-"));
  const file = path.join(stage, candidate.name);
  try {
    const body = await request(candidate.url, signal, 30 * 60_000);
    let received = 0;
    let last = -1;
    await pipeline(body, async function* (chunks) {
      for await (const chunk of chunks) {
        received += chunk.length;
        if (received > candidate.size) throw new Error("Oversized installer");
        const percent = Math.floor(100 * received / candidate.size);
        if (percent !== last) progress(percent);
        last = percent;
        yield chunk;
      }
    }, createWriteStream(file, { flags: "wx", mode: 0o600 }), { signal });
    if (received !== candidate.size) throw new Error("Incomplete installer");
    await verifyFile(file, candidate.hash);
    return file;
  } catch (error) {
    await rm(stage, { recursive: true, force: true });
    throw error;
  }
}

// Called only after an approved close and successful service cleanup.
// A return value of 42 tells the Rust owner to relaunch the replaced app.
export async function installRelease(file, hash, executable, appImage) {
  await verifyFile(file, hash);
  if (process.platform === "darwin") {
    const app = path.resolve(executable, "../../..");
    if (!app.endsWith(".app")) throw new Error("Invalid Crab bundle");
    const dir = await mkdtemp(path.join(path.dirname(app), ".crab-update-"));
    try {
      await run("/usr/bin/ditto", ["-x", "-k", file, dir]);
      const staged = path.join(dir, "Crab.app");
      await run("/usr/bin/codesign", ["--verify", "--deep", "--strict", staged]);
      await run(executable, ["--desktop-swap", staged]);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
    return 42;
  }
  if (process.platform === "linux" && appImage) {
    const dir = await mkdtemp(path.join(path.dirname(appImage), ".crab-update-"));
    try {
      const staged = path.join(dir, "Crab.AppImage");
      await pipeline(createReadStream(file), createWriteStream(staged, { flags: "wx" }));
      await verifyFile(staged, hash);
      await chmod(staged, 0o755);
      await rename(staged, appImage);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
    return 42;
  }
  // Inno Setup and the distribution's DEB handler own their prompts.
  const windows = process.platform === "win32";
  const child = spawn(windows ? file : "/usr/bin/xdg-open", windows ? [] : [file],
    { detached: true, stdio: "ignore", cwd: path.dirname(file) });
  await once(child, "spawn");
  child.unref();
  return 0;
}
