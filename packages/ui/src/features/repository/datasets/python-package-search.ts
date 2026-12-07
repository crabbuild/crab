import pyodide from "pyodide/package.json";
import {
  browserDatasetsVersion,
  dependencyFrom,
  normalizePythonPackage,
  type Dependency,
} from "./python-project";
import type { PyPILookup, PyPILookupResult } from "./python-worker";

type Package = {
  name: string;
  version?: string;
  source: "Pyodide" | "PyPI" | "Project";
  imports?: string[];
  detail?: string;
};

const featured = {
  pandas: "dataframe tables csv",
  numpy: "arrays numerical",
  polars: "dataframe tables",
  matplotlib: "charts plots visualization",
  scipy: "statistics scientific",
  datasets: "hugging face huggingface hf arrow",
};

const recommendations: Package[] = Object.keys(featured).map((name) =>
  name === "datasets"
    ? { name, source: "PyPI", version: browserDatasetsVersion }
    : { name, source: "Pyodide" },
);

type PackageLock = {
  packages: Record<
    string,
    {
      name: string;
      version: string;
      package_type: string;
      install_dir: string;
      imports: string[];
    }
  >;
};

let catalogRequest: Promise<Package[]> | undefined;

export function loadPackageCatalog() {
  // The workbench already serves this lockfile for the worker to boot Pyodide.
  return (catalogRequest ??= fetch(
    `${import.meta.env.BASE_URL}assets/pyodide-${pyodide.version}/pyodide-lock.json`,
  )
    .then(async (response) => {
      if (!response.ok) throw new Error("Could not load the Pyodide catalog.");
      const lock: PackageLock = await response.json();
      return Object.values(lock.packages).flatMap(
        ({ name, version, package_type, install_dir, imports }): Package[] =>
          package_type === "package" &&
          install_dir === "site" &&
          !name.endsWith("-tests")
            ? [{ name, version, imports, source: "Pyodide" }]
            : [],
      );
    })
    .catch((error) => {
      catalogRequest = undefined;
      throw error;
    }));
}

export function packageSuggestions(
  value: string,
  catalog: Package[],
  entries: Dependency[],
  resolved: Record<string, string>,
  browse = false,
) {
  const packages = new Map<string, Package>();
  const saved = new Map(
    entries.map((entry) => [entry.name, entry.requirement]),
  );
  for (const { name } of entries)
    packages.set(name, { name, source: "Project" });
  for (const item of [...recommendations, ...catalog])
    packages.set(normalizePythonPackage(item.name), item);

  const query = normalizePythonPackage(value.trim());
  const exactVersion = /^([^\s<>=!~]+)\s*==\s*([\w.!+-]*)$/.exec(value.trim());
  if (exactVersion) {
    const [, requirement, prefix] = exactVersion;
    const name = normalizePythonPackage(requirement.split("[")[0]);
    const item = packages.get(name);
    const version = resolved[name] ?? item?.version;
    if (!item || !version?.startsWith(prefix) || version === prefix) return [];
    const pin = `${requirement}==${version}`;
    return dependencyFrom(pin)
      ? [{ name: pin, value: pin, detail: item.detail ?? item.source }]
      : [];
  }
  if (!isPackageSearch(value)) return [];

  return (
    [...packages]
      .flatMap(([name, item]) => {
        if (browse && item.source !== "Pyodide") return [];
        const terms = [
          ...(item.imports ?? []),
          featured[name as keyof typeof featured] ?? "",
        ].map(normalizePythonPackage);
        const rank = [
          name === query,
          name.startsWith(query),
          terms.some((term) => term.startsWith(query)),
          name.includes(query) || terms.some((term) => term.includes(query)),
        ].indexOf(true);
        return rank < 0 ? [] : [{ name, item, rank }];
      })
      // Keep the recommended package order when the field is empty.
      .sort((left, right) =>
        query || browse
          ? left.rank - right.rank || left.name.localeCompare(right.name)
          : 0,
      )
      .slice(0, browse ? undefined : 8)
      .map(({ name, item }) => ({
        name: item.name,
        value: saved.get(name) ?? name,
        detail:
          item.detail ??
          (saved.has(name)
            ? "In project"
            : item.version
              ? `${item.source} · ${item.version}`
              : item.source),
      }))
  );
}

export function isPackageSearch(value: string) {
  return !/[<>=!~\[\]]/.test(value);
}

export function pypiLookupName(value: string) {
  const name = value.split("==")[0].trim();
  return /^[A-Za-z0-9](?:[A-Za-z0-9._-]{0,158}[A-Za-z0-9])?$/.test(name)
    ? normalizePythonPackage(name)
    : undefined;
}

export function lookupPyPIPackage(name: string): Promise<PyPILookupResult> {
  return new Promise<PyPILookupResult>((resolve) => {
    // Reuse the package worker's origin restrictions without starting Python.
    const worker = new Worker(new URL("./python-worker.ts", import.meta.url), {
      type: "module",
    });
    function finish(result: PyPILookupResult) {
      worker.terminate();
      resolve(result);
    }
    worker.onmessage = ({ data }: MessageEvent<PyPILookupResult>) =>
      finish(data);
    worker.onerror = () => finish({ state: "unavailable" });
    worker.postMessage({ action: "lookup-pypi", name } satisfies PyPILookup);
  }).catch(() => ({ state: "unavailable" }));
}

export function pypiPackage(
  name: string,
  result: Extract<PyPILookupResult, { state: "found" }>,
): Package {
  return {
    name,
    version: result.version,
    source: "PyPI",
    detail: result.pureWheel
      ? `PyPI · ${result.version} · Pure Python wheel`
      : `PyPI · ${result.version} · Check compatibility at install`,
  };
}
