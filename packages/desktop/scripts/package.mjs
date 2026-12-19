import { execFileSync } from "node:child_process";
import { createHash, createPublicKey } from "node:crypto";
import { createReadStream, cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { stringify } from "yaml";

const { version } = JSON.parse(readFileSync("package.json", "utf8"));
const platform = { darwin: "mac", linux: "linux", win32: "win" }[process.platform];
const target = platform + "-" + process.arch;
const dir = path.resolve("release/native-shell", target);
const output = path.resolve("release/Crab-" + version + "-" + target);
const signed = process.env.RELEASE_BUILD === "true";
const run = (cmd, ...args) => execFileSync(cmd, args, { stdio: "inherit" });
const artifacts = [];

if (signed) {
  const publicKey = process.env.DESKTOP_UPDATE_PUBLIC_KEY;
  if (!publicKey?.startsWith("-----BEGIN PUBLIC KEY-----") || createPublicKey(publicKey).asymmetricKeyType !== "ed25519") {
    throw new Error("An Ed25519 DESKTOP_UPDATE_PUBLIC_KEY is required for releases");
  }
  const resources = platform === "mac" ? "Crab.app/Contents/Resources" : "resources";
  const updateKey = createPublicKey(publicKey).export({ type: "spki", format: "pem" });
  writeFileSync(path.join(dir, resources, "package.json"), JSON.stringify({ version, updateKey }));
}

if (platform === "mac") {
  const app = path.join(dir, "Crab.app");
  if (signed) run("bash", "scripts/sign-mac.sh", app);
  run("ditto", "-c", "-k", "--keepParent", app, output + ".zip");
  run("hdiutil", "create", "-ov", "-format", "UDZO", "-volname", "Crab", "-srcfolder", dir, output + ".dmg");
  artifacts.push(output + ".zip", output + ".dmg");
} else if (platform === "win") {
  const sign = file => run("pwsh", "-NoProfile", "-File", "scripts/sign-win.ps1", file);
  if (signed) sign(path.join(dir, "Crab.exe"));
  run(path.join(process.env["ProgramFiles(x86)"], "Inno Setup 6/ISCC.exe"),
    "/DVersion=" + version, "/DInput=" + dir, "/O" + path.dirname(output), "/F" + path.basename(output), "scripts/windows.iss");
  if (signed) sign(output + ".exe");
  artifacts.push(output + ".exe");
} else {
  const stage = mkdtempSync(path.resolve("release/stage-"));
  const image = output.replace(/-x64$/, "-x86_64") + ".AppImage";
  const deb = output.replace(/-x64$/, "-amd64") + ".deb";
  const arch = process.arch === "x64" ? "amd64" : "arm64";
  try {
    const bundle = path.join(stage, "opt/crab");
    cpSync(dir, bundle, { recursive: true, verbatimSymlinks: true });
    const desktop = "[Desktop Entry]\nType=Application\nName=Crab\nExec=Crab\nIcon=crab\nCategories=Development;\n";
    symlinkSync("Crab", path.join(bundle, "AppRun"));
    writeFileSync(path.join(bundle, "crab.desktop"), desktop);
    cpSync("build/icon.png", path.join(bundle, "crab.png"));
    run("appimagetool", "--runtime-file", process.env.APPIMAGE_RUNTIME, bundle, image);
    mkdirSync(path.join(stage, "usr/share/applications"), { recursive: true });
    mkdirSync(path.join(stage, "usr/share/pixmaps"));
    writeFileSync(path.join(stage, "usr/share/applications/crab.desktop"), desktop.replace("Exec=Crab", "Exec=/opt/crab/Crab"));
    cpSync("build/icon.png", path.join(stage, "usr/share/pixmaps/crab.png"));
    mkdirSync(path.join(stage, "DEBIAN"));
    writeFileSync(path.join(stage, "DEBIAN/control"), [
      "Package: crab-desktop", "Version: " + version.replace("-", "~"), "Architecture: " + arch,
      "Depends: libwebkitgtk-6.0-4, libgtk-4-1", "Maintainer: Crab <support@crab.build>",
      "Description: Local source control and large files with Crab", "",
    ].join("\n"));
    run("dpkg-deb", "--root-owner-group", "--build", stage, deb);
    artifacts.push(image, deb);
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

// Release assembly verifies these hashes before combining runner outputs.
const files = [];
for (const file of artifacts) {
  const hash = createHash("sha512");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  files.push({ url: path.basename(file), size: statSync(file).size, sha512: hash.digest("base64") });
}
const channel = version.split("-")[1]?.split(".")[0] ?? "latest";
const suffix = platform === "win" ? "" : "-" + platform;
writeFileSync("release/" + channel + suffix + ".yml", stringify({
  version, files, path: files[0].url, sha512: files[0].sha512, releaseDate: new Date().toISOString(),
}));
