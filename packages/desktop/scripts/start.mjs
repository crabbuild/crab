import { spawn } from "node:child_process";
import path from "node:path";

const platform = { darwin: "mac", linux: "linux", win32: "win" }[process.platform];
const file = platform === "mac" ? "Crab.app/Contents/MacOS/Crab" : platform === "win" ? "Crab.exe" : "Crab";
const executable = path.resolve("release/native-shell", platform + "-" + process.arch, file);
const child = spawn(executable, process.argv.slice(2), { stdio: "inherit" });
child.once("error", error => { throw error; });
child.once("exit", code => { process.exitCode = code ?? 1; });
