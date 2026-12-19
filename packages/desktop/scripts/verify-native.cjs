const fs = require("node:fs");
const { createHash } = require("node:crypto");
const path = require("node:path");

async function runtimeHashes(directory, platform) {
  const { gitDigest } = await import("./git.mjs");
  const hashes = { git: gitDigest(path.join(directory, "git"), platform) };
  const extension = platform === "win32" ? ".exe" : "";
  const binaries = ["crab", "crab-nfs-mount", "crab-desktop-agent", "git-lfs"].map(name => name + extension);
  if (platform === "win32") {
    binaries.push("git-remote-crab.exe");
  } else {
    fs.accessSync(path.join(directory, "git-lfs"), fs.constants.X_OK);
    if (fs.readlinkSync(path.join(directory, "git-remote-crab")) !== "crab") {
      throw new Error("Desktop Git helper must link to the bundled CLI.");
    }
  }
  for (const file of [...binaries, "git-lfs-LICENSE.md"]) {
    hashes[file] = createHash("sha256").update(fs.readFileSync(path.join(directory, file))).digest("hex");
  }
  return hashes;
}

async function verifyRuntime(directory, platform, arch, version) {
  const runtime = JSON.parse(fs.readFileSync(path.join(directory, "runtime.json"), "utf8"));
  if (runtime.version !== version || runtime.platform !== platform || runtime.arch !== arch) {
    throw new Error("Desktop runtime does not match the package version, OS and architecture. Run build:agent on the target runner.");
  }
  const hashes = await runtimeHashes(directory, platform);
  for (const [file, hash] of Object.entries(hashes)) {
    if (hash !== runtime.hashes[file]) throw new Error(`Desktop runtime checksum mismatch: ${file}`);
  }
}

async function recordMacSignatures(directory) {
  const file = path.join(directory, "runtime.json");
  const runtime = JSON.parse(fs.readFileSync(file, "utf8"));
  if (runtime.platform !== "darwin") throw new Error("Expected a macOS runtime");
  runtime.hashes = await runtimeHashes(directory, runtime.platform);
  fs.writeFileSync(file, JSON.stringify(runtime, null, 2) + "\n");
}

module.exports = { verifyRuntime, recordMacSignatures };
