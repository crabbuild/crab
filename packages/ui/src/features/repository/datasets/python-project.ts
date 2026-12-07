import { parse, stringify } from "smol-toml";

export type ProjectFile = { path: string; source: string };
export type Dependency = { name: string; requirement: string };
export type PythonProject = {
  files: ProjectFile[];
  active: string | null;
  tabs: string[];
  resolved: Record<string, string>;
  environment?: string;
};

export const analysisPath = "analysis.py";
export const starter = "# Show the first five rows.\nrows[:5]";
export const pythonProjectRoot = "/crab-project";
export const projectFolder = "workbench/python";
export const pyprojectPath = "pyproject.toml";
const defaultManifest =
  '[project]\nname = "dataset-workbench"\nversion = "0.1.0"\ndependencies = []\n';
export const browserDatasetsVersion = "5.0.0";
export const pythonFileUri = (path: string) =>
  "file://" + pythonProjectRoot + "/" + path;

export function openProjectFile(project: PythonProject, path: string) {
  if (
    project.active === path ||
    !project.files.some((file) => file.path === path)
  )
    return project;
  return {
    ...project,
    active: path,
    tabs: project.tabs.includes(path) ? project.tabs : [...project.tabs, path],
  };
}

export function closeProjectTab(project: PythonProject, path: string) {
  const index = project.tabs.indexOf(path);
  if (index < 0) return project;
  const tabs = project.tabs.filter((tab) => tab !== path);
  return {
    ...project,
    tabs,
    active:
      project.active === path
        ? (tabs[index] ?? tabs[index - 1] ?? null)
        : project.active,
  };
}

export function isPythonPath(path: string) {
  return (
    path.length <= 160 && /^(?:[A-Za-z_]\w*\/)*[A-Za-z_]\w*\.py$/.test(path)
  );
}

export function isProjectPath(path: string) {
  return path === pyprojectPath || isPythonPath(path);
}

export function dependencyFrom(value: string): Dependency | undefined {
  const requirement = value.trim();
  const [specifier, marker, ...extra] = requirement.split(";");
  if (extra.length || (marker !== undefined && !marker.trim())) return;
  const match =
    /^([A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?)(?:\s*\[\s*[A-Za-z0-9_.-]+(?:\s*,\s*[A-Za-z0-9_.-]+)*\s*\])?(?:\s*(?:===|==|!=|~=|<=|>=|<|>)\s*[A-Za-z0-9.*+!_-]+(?:\s*,\s*(?:===|==|!=|~=|<=|>=|<|>)\s*[A-Za-z0-9.*+!_-]+)*)?$/.exec(
      specifier.trim(),
    );
  if (requirement.length > 160 || !match) return;
  return { name: normalizePythonPackage(match[1]), requirement };
}

export function normalizePythonPackage(name: string) {
  return name.toLowerCase().replace(/[._-]+/g, "-");
}

export function projectEnvironment(source: string) {
  try {
    const manifest = parse(source, { integersAsBigInt: "asNeeded" });
    const project = manifest.project;
    if (
      project !== undefined &&
      (!project ||
        typeof project !== "object" ||
        Array.isArray(project) ||
        project instanceof Date)
    )
      throw new Error("[project] must be a TOML table.");
    const requirements = project?.dependencies ?? [];
    if (!Array.isArray(requirements))
      throw new Error(
        "[project].dependencies must be an array of requirements.",
      );
    const dependencies = requirements.map((requirement) =>
      typeof requirement === "string" ? dependencyFrom(requirement) : undefined,
    );
    if (dependencies.some((dependency) => !dependency))
      throw new Error(
        "Use package names, extras, version constraints, or environment markers in [project].dependencies.",
      );
    return {
      manifest,
      project,
      dependencies: dependencies.filter(
        (dependency): dependency is Dependency => !!dependency,
      ),
    };
  } catch (error) {
    return {
      error: error instanceof Error ? error.message : "Invalid pyproject.toml",
      dependencies: [],
    };
  }
}

export function withProjectDependencies(
  project: PythonProject,
  dependencies: Dependency[],
) {
  return {
    ...project,
    files: project.files.map((file) => {
      if (file.path !== pyprojectPath) return file;
      const environment = projectEnvironment(file.source);
      if (!environment.manifest) return file;
      if (
        JSON.stringify(environment.dependencies) ===
        JSON.stringify(dependencies)
      )
        return file;
      const table = environment.project ?? {
        name: "dataset-workbench",
        version: "0.1.0",
      };
      const source = stringify({
        ...environment.manifest,
        project: {
          ...table,
          dependencies: dependencies.map(({ requirement }) => requirement),
        },
      });
      return { ...file, source };
    }),
  };
}

export function loadProject(
  key: string,
  tracked: ProjectFile[] = [],
): PythonProject {
  const files = tracked.length
    ? tracked
    : [{ path: analysisPath, source: starter }];
  const active =
    files.find(({ path }) => path === analysisPath)?.path ??
    files.find(({ path }) => isPythonPath(path))?.path ??
    pyprojectPath;
  const initial: PythonProject = {
    files: files.some(({ path }) => path === pyprojectPath)
      ? files
      : [...files, { path: pyprojectPath, source: defaultManifest }],
    active,
    tabs: [active],
    resolved: {},
  };
  try {
    const raw = sessionStorage.getItem(key);
    if (!raw) return initial;
    const parsed: PythonProject & { dependencies?: Dependency[] } =
      JSON.parse(raw);
    const files = parsed.files.filter(
      ({ path, source }) => isProjectPath(path) && typeof source === "string",
    );
    if (!files.length) return initial;
    const legacy = !files.some(({ path }) => path === pyprojectPath);
    const restored = legacy
      ? [
          ...files,
          ...initial.files.filter(
            (existing) => !files.some(({ path }) => existing.path === path),
          ),
        ]
      : files;
    const paths = new Set(restored.map(({ path }) => path));
    const previous =
      parsed.active && paths.has(parsed.active) ? parsed.active : null;
    const tabs = Array.isArray(parsed.tabs)
      ? [...new Set(parsed.tabs.filter((path) => paths.has(path)))]
      : [previous ?? files[0].path];
    const project = {
      files: restored,
      active:
        previous && tabs.includes(previous) ? previous : (tabs[0] ?? null),
      tabs,
      environment:
        typeof parsed.environment === "string" ? parsed.environment : undefined,
      resolved: Object.fromEntries(
        Object.entries(parsed.resolved ?? {}).filter(
          ([name, version]) =>
            typeof version === "string" &&
            /^\d/.test(version) &&
            dependencyFrom(`${name}==${version}`)?.name === name,
        ),
      ),
    };
    return legacy &&
      parsed.dependencies?.length &&
      !tracked.some(({ path }) => path === pyprojectPath)
      ? withProjectDependencies(
          project,
          parsed.dependencies.flatMap(
            ({ requirement }) => dependencyFrom(requirement) ?? [],
          ),
        )
      : project;
  } catch {
    return initial;
  }
}
