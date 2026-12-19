const fs = require("node:fs");
const { createHash } = require("node:crypto");
const path = require("node:path");
const { Arch } = require("builder-util");

module.exports = async context => {
  const arch = Arch[context.arch];
  const platform = context.electronPlatformName;
  const os = { darwin: "mac", win32: "win", linux: "linux" }[platform];
  const directory = path.join(context.packager.projectDir, "resources", "native", `${os}-${arch}`);
  const runtime = JSON.parse(fs.readFileSync(path.join(directory, "runtime.json"), "utf8"));
  const { version } = context.packager.appInfo;
  if (runtime.version !== version || runtime.platform !== platform || runtime.arch !== arch) {
    throw new Error("Desktop runtime does not match the package version, OS and architecture. Run build:agent on the target runner.");
  }
  const { gitDigest } = await import("./git.mjs");
  if (gitDigest(path.join(directory, "git"), platform) !== runtime.hashes.git) {
    throw new Error("Desktop runtime checksum mismatch: git");
  }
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
    const expected = runtime.hashes[file];
    const actual = createHash("sha256").update(fs.readFileSync(path.join(directory, file))).digest("hex");
    if (!expected || actual !== expected) throw new Error(`Desktop runtime checksum mismatch: ${file}`);
  }
};
