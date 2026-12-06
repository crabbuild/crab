export type ProjectFile = { path: string; source: string };
export type Dependency = { name: string; requirement: string };
export type PythonProject = {
  files: ProjectFile[];
  active: string;
  dependencies: Dependency[];
};

export const analysisPath = "analysis.py";
export const starter = "# Show the first five rows.\nrows[:5]";
export const pythonProjectRoot = "/crab-project";
export const pythonFileUri = (path: string) =>
  "file://" + pythonProjectRoot + "/" + path;

export function isPythonPath(path: string) {
  return (
    path.length <= 160 && /^(?:[A-Za-z_]\w*\/)*[A-Za-z_]\w*\.py$/.test(path)
  );
}

export function dependencyFrom(value: string): Dependency | undefined {
  const requirement = value.trim();
  const match =
    /^([A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?)(?:\[[A-Za-z0-9_,.-]+\])?(?:\s*(?:===|==|!=|~=|<=|>=|<|>)\s*[A-Za-z0-9.*+!_-]+(?:\s*,\s*(?:===|==|!=|~=|<=|>=|<|>)\s*[A-Za-z0-9.*+!_-]+)*)?$/.exec(
      requirement,
    );
  if (requirement.length > 160 || !match) return;
  return { name: match[1].toLowerCase().replace(/[._-]+/g, "-"), requirement };
}

export function loadProject(key: string): PythonProject {
  const initial = {
    files: [{ path: analysisPath, source: starter }],
    active: analysisPath,
    dependencies: [],
  };
  try {
    const raw = sessionStorage.getItem(key);
    if (!raw) return initial;
    const parsed: PythonProject = JSON.parse(raw);
    const files = parsed.files.filter(
      ({ path, source }) => isPythonPath(path) && typeof source === "string",
    );
    if (!files.length) return initial;
    const dependencies = parsed.dependencies.flatMap(
      ({ requirement }) => dependencyFrom(requirement) ?? [],
    );
    return {
      files,
      active: files.some(({ path }) => path === parsed.active)
        ? parsed.active
        : files[0].path,
      dependencies,
    };
  } catch {
    return initial;
  }
}
