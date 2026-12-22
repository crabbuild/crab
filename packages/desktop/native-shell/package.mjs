import { execFileSync } from "node:child_process";
import { constants, chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { includeModuleFile } from "./files.mjs";
import { linkGitHelpers } from "../scripts/git.mjs";
import verification from "../scripts/verify-native.cjs";

const native = fileURLToPath(new URL("./", import.meta.url));
const desktop = path.dirname(native.slice(0, -1));
process.chdir(desktop);
const { version } = JSON.parse(readFileSync("package.json", "utf8"));
const platform = { darwin: "mac", linux: "linux", win32: "win" }[process.platform];
const target = platform + "-" + process.arch;
const extension = platform === "win" ? ".exe" : "";
const runtime = path.resolve(process.argv[2] ?? "resources/native/" + target);
await verification.verifyRuntime(runtime, process.platform, process.arch, version);

// CI builds outside the checkout. Ask the same Cargo that built the shell.
const { target_directory } = JSON.parse(execFileSync("cargo", [
  "metadata", "--format-version=1", "--no-deps", "--locked", "--manifest-path", "native-shell/Cargo.toml",
], { encoding: "utf8" }));
const output = path.resolve("release/native-shell", target);
const mac = platform === "mac";
const contents = mac ? path.join(output, "Crab.app/Contents") : output;
const resources = path.join(contents, mac ? "Resources" : "resources");
const executable = path.join(contents, mac ? "MacOS/Crab" : "Crab" + extension);
const services = path.join(resources, "dist-services");
const dist = path.join(resources, "dist");
if (runtime === output || runtime.startsWith(output + path.sep)) throw new Error("Stage the runtime outside the package output");
rmSync(output, { force: true, recursive: true });
mkdirSync(path.dirname(executable), { recursive: true });
mkdirSync(services, { recursive: true });
copyFileSync(path.join(target_directory, "release/crab-native-shell" + extension), executable);
if (mac) {
  execFileSync("strip", ["-x", executable]);
  copyFileSync("build/icon.icns", path.join(resources, "Crab.icns"));
  writeFileSync(path.join(contents, "Info.plist"), `<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.crab.desktop.native</string>
<key>CFBundleName</key><string>Crab</string>
<key>CFBundleExecutable</key><string>Crab</string>
<key>CFBundleIconFile</key><string>Crab</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>${version.split("-")[0]}</string>
<key>CFBundleVersion</key><string>${version.split("-")[0]}</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict></plist>`);
}
writeFileSync(path.join(resources, "package.json"), JSON.stringify({ version }));
copyFileSync(process.execPath, path.join(resources, "node" + extension), constants.COPYFILE_FICLONE);
const nodeHome = path.dirname(process.execPath);
const license = [path.join(nodeHome, "LICENSE"), path.join(nodeHome, "../LICENSE"), path.join(nodeHome, "../share/doc/node/LICENSE")].find(existsSync);
if (!license) throw new Error("Use an official Node distribution with its LICENSE");
copyFileSync(license, path.join(resources, "NODE-LICENSE"));
cpSync(runtime, path.join(resources, "agent"), { recursive: true, verbatimSymlinks: true, mode: constants.COPYFILE_FICLONE });
if (platform !== "win") linkGitHelpers(path.join(resources, "agent/git"));
cpSync("resources/shell-integration", path.join(resources, "shell-integration"), { recursive: true });
cpSync("dist", dist, { recursive: true, filter: file => !file.endsWith(".map") });
cpSync("dist-services", services, { recursive: true });
copyFileSync(path.join(services, "bridge.js"), path.join(dist, "bridge.js"));
rmSync(path.join(services, "bridge.js"));
// The daemon uses the same pinned libghostty-vt build as the WebView.
const ghostty = "node_modules/@aurigax-ai/ghostty-web";
mkdirSync(path.join(resources, ghostty), { recursive: true });
for (const name of ["LICENSE", "package.json", "ghostty-vt.wasm", "GHOSTTY_COMMIT"]) {
  copyFileSync(path.join(ghostty, name), path.join(resources, ghostty, name));
}

// Keep the installed production dependency tree, including nested versions.
// Verify the native modules with the same Node executable the host starts.
const npm = process.env.npm_execpath;
const listing = npm ? [process.execPath, npm] : ["npm"];
const modules = execFileSync(listing[0], [...listing.slice(1), "ls", "--omit=dev", "--all", "--parseable"], { encoding: "utf8" });
const abi = process.platform + "-" + process.arch;
for (const dir of modules.trim().split(/\r?\n/).slice(1)) {
  const relative = path.relative(desktop, dir);
  if (!relative.startsWith("node_modules" + path.sep)) throw new Error("Unexpected package path " + relative);
  cpSync(dir, path.join(resources, relative), {
    recursive: true,
    filter(file) {
      const name = path.relative(dir, file).split(path.sep).join("/");
      return includeModuleFile(path.basename(dir), name, abi);
    },
  });
}
if (mac) chmodSync(path.join(resources, "node_modules/node-pty/prebuilds", abi, "spawn-helper"), 0o755);

execFileSync(path.join(resources, "node" + extension), ["-e", `
  new (require('better-sqlite3'))(':memory:').close();
  for (const id of ['classic-level', 'node-pty', 'ssh2', 'blake3', '@napi-rs/keyring', 'ws']) require(id);
`], { cwd: services, stdio: "inherit" });
if (mac) execFileSync("codesign", ["--force", "--sign", "-", path.join(output, "Crab.app")]);
console.log(executable);
