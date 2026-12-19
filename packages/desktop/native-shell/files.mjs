// npm lists nested packages separately. Prune foreign prebuilds and native
// build inputs without removing JS modules that ship their source as runtime.
export function includeModuleFile(module, name, abi) {
  if (/^(node_modules|test|tests|docs|example|examples)$/.test(name) || /\.(map|d\.ts|o)$/.test(name)) return false;
  if (["src", "deps"].includes(name.split("/")[0]) && ["node-pty", "better-sqlite3", "zstd-napi", "classic-level"].includes(module)) return false;
  if (module === "classic-level" && abi.startsWith("darwin-") && name.startsWith("prebuilds/")) {
    return name.split("/")[1] === "darwin-x64+arm64";
  }
  if (name.startsWith("prebuilds/")) return [abi, abi + ".node"].includes(name.split("/")[1]);
  if (name === "build" && module === "node-pty" && !abi.startsWith("linux-")) return false;
  return true;
}
