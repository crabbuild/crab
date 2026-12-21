import { existsSync, readFileSync, realpathSync, renameSync, writeFileSync } from "node:fs";
import { cp, mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

const preferences = [
  "crab.settings.v1", "crab.repoSidebarOpen", "crab.termScheme", "crab.termFont",
  "crab.termScrollbar", "crab.termScrollback", "crab.termPasteGuard", "crab.termBreadcrumb",
  "crab.termNotifications", "crab.termKeybindings", "crab.termPresets", "crab.termProfiles",
];

function load(file, empty) {
  return existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : empty;
}

function save(file, data) {
  writeFileSync(file + ".import", JSON.stringify(data), { mode: 0o600 });
  renameSync(file + ".import", file);
}

async function readPreferences(directory) {
  const { ClassicLevel } = await import("classic-level");
  // Opening LevelDB may replay its journal. Only open a private copy and
  // read the packaged file origin, never another WebView's storage.
  const copy = await mkdtemp(path.join(os.tmpdir(), "crab-import-"));
  try {
    await cp(directory, copy, { recursive: true, filter: file => path.basename(file) !== "LOCK" });
    const db = new ClassicLevel(copy, { createIfMissing: false, valueEncoding: "buffer" });
    try {
      const result = {};
      for (const key of preferences) {
        const value = await db.get("_file://\x00\x01" + key);
        if (!value?.length) continue;
        // Chromium prefixes serialized strings with 1 for Latin-1, 0 for UTF-16LE.
        if (value[0] === 0 || value[0] === 1) {
          result[key] = value.subarray(1).toString(value[0] ? "latin1" : "utf16le");
        }
      }
      return result;
    } finally { await db.close(); }
  } finally { await rm(copy, { recursive: true, force: true }); }
}

export async function migrateDesktop(profile) {
  const home = os.homedir();
  const parent = path.join(home, ".crab", "desktop");
  const marker = path.join(profile, "imported.json");
  // Rust canonicalizes the profile, including the Windows namespace prefix.
  // Both paths must name the default directory before reading previous data.
  const standard = path.join(parent, "native");
  if (existsSync(marker) || !existsSync(standard) || realpathSync.native(profile) !== realpathSync.native(standard)) return;
  const base = process.platform === "darwin" ? path.join(home, "Library", "Application Support")
    : process.platform === "win32" ? process.env.APPDATA : process.env.XDG_CONFIG_HOME || path.join(home, ".config");
  const ssh = path.join(profile, "ssh-profiles.json");
  const existing = load(ssh, []);
  const old = load(path.join(parent, "ssh-profiles.json"), []);
  // Preserve IDs, including jump-host references and OS keychain associations.
  const added = old.filter(item => item?.id && item.host && item.username && !existing.some(entry => entry.id === item.id));
  if (added.length) save(ssh, [...existing, ...added]);

  const settings = path.join(profile, "renderer.json");
  for (const name of ["Crab", "crab-desktop"]) {
    if (!base) break;
    const dir = path.join(base, name, "Local Storage", "leveldb");
    if (!existsSync(path.join(dir, "CURRENT"))) continue;
    const values = await readPreferences(dir);
    if (Object.keys(values).length) save(settings, { ...values, ...load(settings, {}) });
  }
  save(marker, { version: 1 });
}
