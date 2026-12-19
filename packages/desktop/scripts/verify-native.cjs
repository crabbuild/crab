const { accessSync, constants, readFileSync } = require("node:fs");
const { createHash } = require("node:crypto");
const path = require("node:path");
const { Arch } = require("builder-util");

module.exports = async context => {
  const arch = Arch[context.arch];
  const platform = context.electronPlatformName;
  const os = { darwin: "mac", win32: "win", linux: "linux" }[platform];
  const directory = path.join(context.packager.projectDir, "resources", "native", `${os}-${arch}`);
  const runtime = JSON.parse(readFileSync(path.join(directory, "runtime.json"), "utf8"));
  const { version } = context.packager.appInfo;
  if (runtime.version !== version || runtime.platform !== platform || runtime.arch !== arch) {
    throw new Error("Desktop runtime does not match the package version, OS and architecture. Run build:agent on the target runner.");
  }
  const { gitDigest } = await import("./git.mjs");
  if (gitDigest(path.join(directory, "git"), platform) !== runtime.hashes.git) {
    throw new Error("Desktop runtime checksum mismatch: git");
  }
  const extension = platform === "win32" ? ".exe" : "";
  const binaries = ["crab", "crab-nfs-mount", "crab-desktop-agent", "git-remote-crab", "git-lfs"].map(name => name + extension);
  if (platform !== "win32") accessSync(path.join(directory, "git-lfs"), constants.X_OK);
  for (const file of [...binaries, "git-lfs-LICENSE.md"]) {
    const expected = runtime.hashes[file === `git-remote-crab${extension}` ? `crab${extension}` : file];
    const actual = createHash("sha256").update(readFileSync(path.join(directory, file))).digest("hex");
    if (!expected || actual !== expected) throw new Error(`Desktop runtime checksum mismatch: ${file}`);
  }
};
