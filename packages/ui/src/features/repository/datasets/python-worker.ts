import { exactJson } from "@/lib/exact-json";
import { loadPyodide, version, type PyodideAPI } from "pyodide";
import displaySource from "./python-display.py?raw";
import typeEnvironmentSource from "./python-type-environment.py?raw";
import {
  browserDatasetsVersion,
  isProjectPath,
  isPythonPath,
  pythonProjectRoot,
  type Dependency,
  type ProjectFile,
} from "./python-project";

export type PythonSetup = {
  dependencies: Dependency[];
  resolved?: Record<string, string>;
};
export type PythonRequest =
  | {
      action: "run";
      entry: string;
      files: ProjectFile[];
      rows: Record<string, unknown>[];
      setup?: PythonSetup;
    }
  | { action: "configure"; setup: PythonSetup };
export type PyPILookup = { action: "lookup-pypi"; name: string };
export type PyPILookupResult =
  | { state: "found"; version: string; pureWheel: boolean }
  | { state: "missing" | "unavailable" };
export type PythonOutput =
  | { kind: "stdout" | "stderr"; text: string }
  | {
      kind: "table";
      columns: string[];
      rows: (string | null)[][];
      total: number;
    }
  | { kind: "mime"; mime: string; data: string };
export type PythonMessage =
  | { state: "running" }
  | { state: "installing" }
  | {
      state: "environment";
      versions: Record<string, string>;
      types: Record<string, string>;
    }
  | {
      state: "configured";
      versions: Record<string, string>;
      types: Record<string, string>;
    }
  | { state: "done"; output: PythonOutput[] }
  | {
      state: "error";
      message: string;
      output: PythonOutput[];
      restart: boolean;
    };

let python: PyodideAPI | undefined;
let sampleLoaded = false;
let versions: Record<string, string> = {};
let packageTypes: Record<string, string> = {};
const analyzerPackages = new Set<string>();
let syncedFiles = new Map<string, string>();
const outputLimit = 16000;
const projectRoot = pythonProjectRoot;
const packagesURL = "https://cdn.jsdelivr.net/pyodide/v" + version + "/full/";

function send(message: PythonMessage) {
  self.postMessage(message);
}

function packageFetch(input: string | Request, init?: RequestInit) {
  const address = new URL(typeof input === "string" ? input : input.url);
  const allowed =
    address.origin === "https://pypi.org" ||
    address.origin === "https://files.pythonhosted.org" ||
    address.href.startsWith(packagesURL);
  const method =
    init?.method ?? (typeof input === "string" ? "GET" : input.method);
  if (!allowed || !["GET", "HEAD"].includes(method.toUpperCase()))
    throw new Error("Python network access is limited to package downloads.");
  return fetch(input, { ...init, credentials: "omit", redirect: "error" });
}

async function lookupPyPI(name: string): Promise<PyPILookupResult> {
  if (!/^[a-z0-9](?:[a-z0-9-]{0,158}[a-z0-9])?$/.test(name))
    return { state: "missing" };
  try {
    const response = await packageFetch(`https://pypi.org/pypi/${name}/json`, {
      signal: AbortSignal.timeout(8000),
    });
    if (response.status === 404) return { state: "missing" };
    if (!response.ok) return { state: "unavailable" };
    const project: {
      info: { version: string };
      urls: { filename: string; yanked: boolean }[];
    } = await response.json();
    const pureWheel = project.urls.some(
      ({ filename, yanked }) =>
        !yanked && /-py(?:2\.)?3-none-any\.whl$/.test(filename),
    );
    return { state: "found", version: project.info.version, pureWheel };
  } catch {
    return { state: "unavailable" };
  }
}

function updatePackageTypes(runtime: PyodideAPI, names: string[]) {
  const previous = analyzerPackages.size;
  for (const name of names) analyzerPackages.add(name);
  if (analyzerPackages.size === previous) return false;

  runtime.globals.set(
    "_crab_direct_packages",
    JSON.stringify([...analyzerPackages]),
  );
  try {
    runtime.runPython(typeEnvironmentSource);
    packageTypes = JSON.parse(
      runtime.runPython(
        "_crab_json.dumps(_crab_package_types(_crab_json.loads(_crab_direct_packages)))",
      ) as string,
    ) as Record<string, string>;
    return true;
  } catch {
    // Runtime installation succeeds even if a distribution cannot supply editor types.
    return false;
  } finally {
    runtime.globals.delete("_crab_direct_packages");
  }
}

async function start({ dependencies, resolved }: PythonSetup) {
  // CSP path sources are unavailable for IP literals other than 127.0.0.1.
  // Keep those deployments on the same runtime version via the package host.
  const { hostname, origin } = self.location;
  const cdnRuntime =
    hostname !== "127.0.0.1" &&
    (hostname.startsWith("[") || /^\d+(?:\.\d+){3}$/.test(hostname));
  const indexURL = cdnRuntime
    ? packagesURL
    : new URL(
        import.meta.env.BASE_URL + "assets/pyodide-" + version + "/",
        origin,
      ).href;
  const runtime = await loadPyodide({
    indexURL,
    packageBaseUrl: packagesURL,
    env: { MPLBACKEND: "Agg" },
    jsglobals: Object.freeze({
      AbortController,
      AbortSignal,
      Object,
      Request,
      fetch: packageFetch,
    }),
  });
  if (dependencies.length) {
    send({ state: "installing" });
    await runtime.loadPackage("micropip");
    const requirements = dependencies.map(({ requirement }) => requirement);
    const constraints = Object.entries(resolved ?? {}).map(
      ([name, version]) => `${name}==${version}`,
    );
    // Datasets 5.1 needs Arrow 24, while this Pyodide ships Arrow 22.
    // The Pyodide Hub client also imports httpcore eagerly.
    if (!resolved?.datasets)
      constraints.push(`datasets<=${browserDatasetsVersion}`);
    if (
      dependencies.some(({ name }) => name === "datasets") &&
      !dependencies.some(({ name }) => name === "httpcore")
    ) {
      requirements.push("httpcore");
    }
    runtime.globals.set(
      "_crab_requirements",
      JSON.stringify({ requirements, constraints }),
    );
    versions = JSON.parse(
      (await runtime.runPythonAsync(
        [
          "import json as _crab_json",
          "import micropip as _crab_pip",
          'await _crab_pip.install(**_crab_json.loads(_crab_requirements), credentials="omit")',
          "del _crab_requirements",
          "_crab_json.dumps({name: package.version for name, package in _crab_pip.list().items()})",
        ].join("\n"),
      )) as string,
    ) as Record<string, string>;
    updatePackageTypes(
      runtime,
      dependencies.map(({ name }) => name),
    );
  }
  runtime.FS.mkdirTree(projectRoot);
  runtime.FS.chdir(projectRoot);
  runtime.globals.set("_crab_project", projectRoot);
  runtime.runPython(
    displaySource +
      "\n" +
      [
        "import sys as _crab_sys",
        "import importlib as _crab_importlib",
        "import os as _crab_os",
        "_crab_sys.dont_write_bytecode = True",
        "_crab_base_path = list(_crab_sys.path)",
        "def _crab_invalidate():",
        "    for name, module in list(_crab_sys.modules.items()):",
        '        if str(getattr(module, "__file__", "")).startswith(_crab_project + "/") or any(str(path).startswith(_crab_project + "/") for path in (getattr(module, "__path__", None) or ())):',
        "            del _crab_sys.modules[name]",
        "    _crab_importlib.invalidate_caches()",
      ].join("\n"),
  );
  return runtime;
}

function syncProject(runtime: PyodideAPI, files: ProjectFile[], entry: string) {
  const next = new Map(files.map(({ path, source }) => [path, source]));
  const source = next.get(entry);
  if (
    source === undefined ||
    !isPythonPath(entry) ||
    files.some(({ path }) => !isProjectPath(path))
  )
    throw new Error("Choose a valid Python file to run.");
  let changed = false;
  for (const path of syncedFiles.keys()) {
    const full = projectRoot + "/" + path;
    if (!next.has(path)) {
      if (runtime.FS.analyzePath(full).exists) runtime.FS.unlink(full);
      changed = true;
    }
  }
  for (const [path, content] of next) {
    const full = projectRoot + "/" + path;
    runtime.FS.mkdirTree(full.slice(0, full.lastIndexOf("/")));
    const stored = runtime.FS.analyzePath(full).exists
      ? runtime.FS.readFile(full, { encoding: "utf8" })
      : undefined;
    if (stored === content && syncedFiles.get(path) === content) continue;
    runtime.FS.writeFile(full, content);
    changed = true;
  }
  syncedFiles = next;
  if (changed) runtime.runPython("_crab_invalidate()");
  const filename = projectRoot + "/" + entry;
  const modulePath = entry.startsWith("src/") ? entry.slice(4) : entry;
  const parents = modulePath.split("/").slice(0, -1);
  runtime.globals.set("__file__", filename);
  runtime.globals.set("__package__", parents.join("."));
  runtime.runPython(
    "_crab_sys.path[:] = [_crab_project + '/src', _crab_os.path.dirname(__file__), _crab_project, *_crab_base_path]",
  );
  return { source, filename };
}

self.addEventListener(
  "message",
  async ({ data }: MessageEvent<PythonRequest | PyPILookup>) => {
    if (data.action === "lookup-pypi") {
      self.postMessage(await lookupPyPI(data.name));
      return;
    }
    const output: PythonOutput[] = [];
    let textSize = 0;
    let richSize = 0;
    let truncated = false;
    const append = (kind: "stdout" | "stderr", line: string) => {
      const text = (line + "\n").slice(0, Math.max(0, outputLimit - textSize));
      truncated ||= text.length < line.length + 1;
      if (!text) return;
      const previous = output.at(-1);
      if (previous?.kind === kind) previous.text += text;
      else if (output.length < 40) output.push({ kind, text });
      else truncated = true;
      textSize += text.length;
    };
    const emit = (payload: string) => {
      if (output.length >= 40 || richSize + payload.length > 6_000_000) {
        truncated = true;
        return;
      }
      const item = JSON.parse(payload) as PythonOutput;
      if (item.kind === "table" || item.kind === "mime") {
        output.push(item);
        richSize += payload.length;
      }
    };

    try {
      const starting = !python;
      if (!python) {
        if (!data.setup)
          throw new Error("Start Python again to load this project.");
        python = await start(data.setup);
      }
      if (data.action === "configure") {
        send({ state: "configured", versions, types: packageTypes });
        return;
      }
      if (!sampleLoaded) {
        python.globals.set("_crab_sample", exactJson(data.rows));
        python.runPython(
          "rows = _crab_json.loads(_crab_sample)\ndel _crab_sample",
        );
        sampleLoaded = true;
      }
      if (starting)
        send({ state: "environment", versions, types: packageTypes });
      python.setStdout({ batched: (line) => append("stdout", line) });
      python.setStderr({ batched: (line) => append("stderr", line) });
      const { source, filename } = syncProject(python, data.files, data.entry);
      // Bundled packages load on demand. PyPI dependencies use the project resolver.
      const loaded = await python.loadPackagesFromImports(source, {
        messageCallback: () => send({ state: "installing" }),
      });
      if (
        updatePackageTypes(
          python,
          loaded.map(({ name }) => name),
        )
      )
        send({ state: "environment", versions, types: packageTypes });
      send({ state: "running" });
      python.globals.set("_crab_emit", emit);
      try {
        const value: unknown = await python.runPythonAsync(source, {
          filename,
        });
        if (value !== undefined && value !== null) {
          try {
            python.globals.set("_crab_result", value);
            python.runPython("_crab_display(_crab_result)");
          } finally {
            python.globals.delete("_crab_result");
            if (value instanceof python.ffi.PyProxy) value.destroy();
          }
        }
      } finally {
        try {
          python.runPython("_crab_flush_figures()");
        } catch (error) {
          append(
            "stderr",
            "Unable to render a Python figure. " + String(error),
          );
        } finally {
          python.globals.delete("_crab_emit");
        }
      }
      if (truncated)
        output.push({
          kind: "stderr",
          text: "Some output exceeded the display limit.",
        });
      send({ state: "done", output });
    } catch (error) {
      send({
        state: "error",
        message: String(error).slice(-outputLimit),
        output,
        restart: !python,
      });
    }
  },
);
