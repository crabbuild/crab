// npm lists nested packages separately. Prune foreign prebuilds and native
// build inputs without removing JS modules that ship their source as runtime.
export function includeModuleFile(module, name, abi) {
  if (/^(node_modules|test|tests|docs|example|examples)$/.test(name) || /\.(map|d\.ts|o|pdb)$/.test(name)) return false;
  if (name === "src" && module === "cpu-features") return false;
  if (["src", "deps"].includes(name.split("/")[0]) && ["node-pty", "better-sqlite3", "classic-level"].includes(module)) return false;
  // node-pty copies ConPTY into the Windows runtime at install time.
  if (module === "node-pty" && name.split("/")[0] === "third_party") return false;
  if (["node-addon-api", "nan", "napi-macros"].includes(module) && /\.h$/.test(name)) return false;
  // Keep the vendored license alongside the compiled CPU detection binding.
  if (module === "cpu-features" && name.startsWith("deps/cpu_features/")) return name === "deps/cpu_features/LICENSE";
  if (module === "classic-level" && abi.startsWith("darwin-") && name.startsWith("prebuilds/")) {
    return name.split("/")[1] === "darwin-x64+arm64";
  }
  if (name.startsWith("prebuilds/")) return [abi, abi + ".node"].includes(name.split("/")[1]);
  if (name === "build" && module === "node-pty" && !abi.startsWith("linux-")) return false;
  return true;
}
